//! 常駐運用（#1441）: タスクトレイ格納・グローバルホットキー・トレイメニュー。
//!
//! 3 つはどれも**プロセスに 1 つ**の物で、窓の物ではない（多窓 #798 のどの窓が閉じても
//! 残る）。だから [`window_registry`](super::window_registry) と同じく静的な台帳で持ち、
//! Win32 の受け口は主窓とは別の**隠しトップレベル窓**（[`host`]、クラス
//! `NextFilerResidentHost`）1 枚に集める——トレイアイコンの callback・`WM_HOTKEY`・
//! `TaskbarCreated` はどれも「登録した HWND」へ届くので、主窓に持たせるとその窓を閉じた瞬間に
//! アイコンもホットキーも消える。
//!
//! ## 多窓との整合
//!
//! - **格納**は「窓を `SW_HIDE` する」。台帳には残るので IPC の宛先（`most_recent`）にも
//!   なりうるが、前面化の合流点 [`bring_to_front`] が非表示を戻すので、隠れた窓へ届いた
//!   `ShowFolders` もそのまま画面に出る。
//! - **復帰**（ホットキー / トレイのクリック / 「開く」）は「隠れている窓を全部表示して、
//!   最後にアクティブだった窓を前面化」（[`activate`]）。
//! - **ホットキーだけはトグル**（#2192）: 主窓が前面にあるときに押すと、格納が効いていれば
//!   逆に全窓を格納する（[`on_hotkey`]）。トレイのクリック・「開く」は往復させない——クリックは
//!   前面がタスクバーへ移った後に届き、「開く」は隠れているときに選ぶ物なので、切り替える
//!   意味が無い。
//! - **終了**（メニューバーの「終了」/ トレイの「終了」）は [`quit_all`] 1 か所——先に終了の
//!   印を立ててから全窓へ `WM_CLOSE` を投函する。印が無いと格納が効いている間は全窓が隠れる
//!   だけでプロセスが終わらない。
//!
//! ## 閉じる入口の合流点
//!
//! × / `Alt+F4`（`DefWindowProc` → `WM_CLOSE`）、`IDM_FILE_EXIT`（`WM_CLOSE` の投函）、
//! `Esc` の終了確認（`WM_CLOSE` の送信）、最小化（`WM_SYSCOMMAND` / `SC_MINIMIZE`）はすべて
//! `lifecycle.rs` で [`CloseDisposition::decide`] を引く。ホットキーの往復（#2192）だけは
//! `app_messages.rs` の `HideToTrayRequested` の腕で同じ判定を引き直して `hide_to_tray` に入る
//! （壊す側は無い）。ここ以外で `DestroyWindow` を主窓に直接呼ぶ経路を作ると、その経路だけ
//! 格納をすり抜ける。
//!
//! ## 設定の反映
//!
//! [`apply`] は起動時（`main`）と設定変更時（`on_settings_changed`、全窓へ配られるので
//! 窓の数だけ呼ばれる）の両方から呼ばれ、**冪等**——前回適用した状態と比べて差分だけを
//! OS に反映する。

pub mod host;
pub mod tray_menu;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::HWND;

use crate::domain::config::AppConfig;
use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::global_hotkey::{HotkeyRejection, parse_global_hotkey};
use crate::presentation::windows::shared_services::SharedServices;

/// 「トレイアイコンが**実際に出ている**」。`lifecycle.rs` が `WM_CLOSE` / `SC_MINIMIZE` のたびに
/// 読む。config の `tray = true` ではなくアイコンの実在に結ぶ——サインイン直後など
/// `Shell_NotifyIconW(NIM_ADD)` が失敗した状態で隠すと、戻す手段の無い窓を作る。
static TRAY_ENABLED: AtomicBool = AtomicBool::new(false);
/// [`quit_all`] が立てる。立った後の `WM_CLOSE` は格納せず壊す。
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 前回 [`apply`] で OS に反映した状態。差分判定の基準。
static APPLIED: Mutex<Applied> = Mutex::new(Applied {
    tray: false,
    hotkey: None,
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Applied {
    tray: bool,
    hotkey: Option<Chord>,
}

fn applied() -> std::sync::MutexGuard<'static, Applied> {
    // 中身は Copy の 2 欄で、途中で panic しうる処理を挟まない。毒化していても健全。
    APPLIED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `WM_CLOSE` / 最小化が届いた主窓をどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDisposition {
    /// 隠す（トレイへ格納）。窓は台帳に残り、プロセスは続く。
    Hide,
    /// 壊す（従来どおり）。
    Destroy,
}

impl CloseDisposition {
    /// 格納が有効で、終了が要求されていないときだけ隠す。
    pub fn decide(tray_enabled: bool, quit_pending: bool) -> Self {
        if tray_enabled && !quit_pending {
            Self::Hide
        } else {
            Self::Destroy
        }
    }

    /// 今の設定と終了要求から決める（`lifecycle.rs` の入口）。
    pub fn current() -> Self {
        Self::decide(
            TRAY_ENABLED.load(Ordering::Relaxed),
            QUIT_REQUESTED.load(Ordering::Relaxed),
        )
    }
}

/// [`apply`] が OS に反映できなかった項目。呼び出し側がログ / トーストにする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyFailure {
    /// config の `hotkey` が検証を通らない（登録しない）。
    HotkeyInvalid {
        value: String,
        reason: HotkeyRejection,
    },
    /// `RegisterHotKey` が失敗した（他のアプリが同じ chord を握っている等）。
    HotkeyRegisterFailed { chord: String },
    /// トレイアイコンを出せなかった（`Shell_NotifyIconW` 失敗）。
    TrayIconFailed,
}

/// ホスト窓の所有権。`Drop` でアイコン・ホットキー・窓を片付ける。`main` は
/// `ui_thread::init` のガードより**後**に宣言する（先に壊れる）。
pub struct ResidentGuard {
    _private: (),
}

impl Drop for ResidentGuard {
    fn drop(&mut self) {
        host::teardown();
        *applied() = Applied {
            tray: false,
            hotkey: None,
        };
    }
}

/// ホスト窓を建てる。**UI スレッドで、窓を建てる前に 1 回**呼ぶ。トレイメニューの材料
/// （履歴・ピン留め・設定）は `shared` から引く。
pub fn init(shared: Arc<SharedServices>) -> ResidentGuard {
    host::create(shared);
    ResidentGuard { _private: () }
}

/// config の `[resident]` を OS へ反映する（冪等）。返り値は反映できなかった項目。
///
/// トレイを **off** に倒したときは、格納されていた窓を全部表示する——隠れたままだと
/// 復帰する手段（アイコン）が消えて二度と出せない。
pub fn apply(config: &AppConfig) -> Vec<ApplyFailure> {
    let mut failures = Vec::new();
    let want_tray = config.tray_enabled();
    let want_hotkey = match config.global_hotkey() {
        None => None,
        Some(value) => match parse_global_hotkey(value) {
            Ok(chord) => Some(chord),
            Err(reason) => {
                failures.push(ApplyFailure::HotkeyInvalid {
                    value: value.to_string(),
                    reason,
                });
                None
            }
        },
    };

    let before = *applied();
    let mut after = before;
    // 「望み」と「出ている」の差分で動く。前回出せなかった（`after.tray` が false のまま）なら
    // 次の `apply` で出し直す。エクスプローラー再起動後の出し直しは host（`TaskbarCreated`）が
    // 行い、結果を [`note_tray_icon_shown`] で返す。
    if want_tray {
        if !before.tray {
            if host::add_tray_icon() {
                after.tray = true;
            } else {
                failures.push(ApplyFailure::TrayIconFailed);
            }
        }
    } else {
        // 出ていなくても「望み」は下ろす（出せずに終わった後で off にしたとき、
        // `TaskbarCreated` が望みだけを見て出し直さないように）。
        host::remove_tray_icon();
        after.tray = false;
        if before.tray {
            show_hidden_windows();
        }
    }
    if before.hotkey != want_hotkey {
        if before.hotkey.is_some() {
            host::unregister_hotkey();
            after.hotkey = None;
        }
        if let Some(chord) = want_hotkey {
            if host::register_hotkey(chord) {
                after.hotkey = Some(chord);
            } else {
                // `after.hotkey` は `None` のまま——他のアプリが離せば次の `apply`
                // （設定変更のたび）で通る。意図した再試行。
                failures.push(ApplyFailure::HotkeyRegisterFailed {
                    chord: crate::presentation::keyboard::binding::parse::format_chord(chord),
                });
            }
        }
    }
    // 隠してよいのはアイコンが出ているときだけ。
    TRAY_ENABLED.store(after.tray, Ordering::Relaxed);
    *applied() = after;
    failures
}

/// host が `TaskbarCreated` でアイコンを出し直せた（あるいは出せなくなった）ことを反映する。
/// 「隠してよいか」はアイコンの実在に結んであるので、ここを通さないと再起動後の × が
/// 壊す側（あるいは戻せない側）へ倒れたままになる。
///
/// 出し直せなかったときは、**再起動前から格納されていた窓を表示する**（トレイを off にした
/// 経路と同じ）。アイコンが無いのに隠れたままだと、ホットキー未設定なら UI から戻せない
/// （PR #2185 レビュー）。
pub(crate) fn note_tray_icon_shown(shown: bool) {
    TRAY_ENABLED.store(shown, Ordering::Relaxed);
    applied().tray = shown;
    if !shown {
        show_hidden_windows();
    }
}

/// トレイアイコンが出ているか（＝格納が効いているか）。
pub fn tray_enabled() -> bool {
    TRAY_ENABLED.load(Ordering::Relaxed)
}

/// 終了の印を立てる。以後の `WM_CLOSE` は格納せず壊す。
pub fn request_quit() {
    QUIT_REQUESTED.store(true, Ordering::Relaxed);
}

/// プロセスを終える＝**全窓**を閉じる。メニューバーの「終了」とトレイの「終了」の合流点。
///
/// 台帳に載っている窓へ `WM_CLOSE` を**投函**する（`&mut WindowState` を握っている最中に
/// `DestroyWindow` を同期で呼ぶと `WM_DESTROY` がその状態を `Box::from_raw` で落とす）。
/// `extra` は台帳に載っていなくても閉じたい窓（呼び出し元自身）。
pub fn quit_all(extra: Option<HWND>) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    request_quit();
    let mut targets = super::window_registry::all();
    if let Some(window) = extra
        && !window.0.is_null()
        && !targets.contains(&window)
    {
        targets.push(window);
    }
    for hwnd in targets {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 隠れている窓を全部表示して、最後にアクティブだった窓を前面化する。ホットキー・トレイの
/// クリック・「開く」の合流点。
pub fn activate() {
    show_hidden_windows();
    if let Some(hwnd) = super::window_registry::most_recent() {
        unsafe { bring_to_front(hwnd) };
    }
}

/// グローバルホットキーが押されたときの動き（#2192）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// 隠れている窓を表示して前面化（[`activate`]）。
    Activate,
    /// 全窓をトレイへ格納（[`hide_all`]）。
    Hide,
}

impl HotkeyAction {
    /// 主窓が前面にあって、かつ格納が効いている（アイコンが出ている）ときだけ隠す。
    ///
    /// 格納が効いていないのに隠すと、戻す手段がホットキーしか無い窓を作る（トレイを off に
    /// 倒したときに `apply` が全窓を表示するのと同じ理由）。前面でないのに隠すと、他のアプリから
    /// 呼び出したつもりが消える。
    pub fn decide(main_window_in_front: bool, tray_enabled: bool) -> Self {
        if main_window_in_front && tray_enabled {
            Self::Hide
        } else {
            Self::Activate
        }
    }
}

/// `WM_HOTKEY` の入口。主窓が前面なら格納、そうでなければ前面化（往復、#2192）。
///
/// 「前面にある」は `GetForegroundWindow()` が**台帳の主窓そのもの**であること。モーダルダイアログや
/// ジョブ一覧が前面なら前面化側へ倒す——主窓だけ隠れてダイアログが画面に残る形（`SW_HIDE` は
/// owned popup へ連鎖しない、#2200）を作らない。前面でない窓がモーダルを出している（多窓）
/// 場合は、その窓だけ受け側（`HideToTrayRequested` の腕）が `IsWindowEnabled` で除く。
pub fn on_hotkey() {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let foreground = unsafe { GetForegroundWindow() };
    let in_front = super::window_registry::contains(foreground);
    match HotkeyAction::decide(in_front, tray_enabled()) {
        HotkeyAction::Activate => {
            log::info!("[resident] hotkey pressed; activating");
            activate();
        }
        HotkeyAction::Hide => {
            log::info!("[resident] hotkey pressed while in front; hiding to tray");
            hide_all();
        }
    }
}

/// 表示中の主窓を全部トレイへ格納する。
///
/// 隠すのは主窓自身（`lifecycle.rs` の `hide_to_tray`、config 保存つき）で、ここからは
/// `AppMessage::HideToTrayRequested` を**投函**する——ホスト窓の wnd_proc は `WindowState` を
/// 持たず、ポップアップメニューのモーダルループ中に届くこともあるので、同期に主窓の状態を
/// 触れない（[`quit_all`] と同じ）。受け側が `CloseDisposition` を引き直すので、投函から配達の
/// 間にアイコンが消えていても（`TaskbarCreated` で出し直せなかった等）隠さない。モーダルに
/// 押さえられている窓（`IsWindowEnabled` が偽）も受け側が除く——× / 最小化と違って投函は無効化
/// された窓にも届くので、そのまま隠すとダイアログだけが画面に浮く。
///
/// 順は [`window_registry::end_session_save_order`](super::window_registry::end_session_save_order)
/// （最後にアクティブだった窓が末尾）——`save_config` は後に書いた窓が `[window]` を決めるので、
/// 「最後に閉じた窓が次回起動の既定」（#798）に合わせる。
fn hide_all() {
    use super::main_window::app_message::{AppMessage, post_app_message};
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    for hwnd in super::window_registry::end_session_save_order() {
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            post_app_message(hwnd, AppMessage::HideToTrayRequested);
        }
    }
}

/// 格納されていた窓を表示する（前面化はしない）。
fn show_hidden_windows() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_SHOW, ShowWindow};
    for hwnd in super::window_registry::all() {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
        }
    }
}

/// 主窓を前面化する。格納（非表示）なら表示し、最小化されていれば復元してから最前面へ。
///
/// IPC の 4 腕（`ShowFolders` / `ShowItems` / `ShowItemProperties` / `Activate`）と
/// [`activate`] の合流点。**非表示を戻すのはここだけ**——`SetForegroundWindow` は隠れた窓には
/// 効かないので、ここを通らない前面化はトレイ格納中に無言で空振りする。
///
/// # Safety
/// Win32 のウィンドウ操作を行うため unsafe。UI スレッドから呼ぶこと。
pub unsafe fn bring_to_front(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 隠すのは「格納が有効」かつ「終了が要求されていない」ときだけ。終了要求の後に隠すと
    /// 全窓が隠れるだけでプロセスが終わらず、格納が無効なら従来どおり壊す。
    #[test]
    fn close_hides_only_while_tray_is_on_and_no_quit_is_pending() {
        assert_eq!(
            CloseDisposition::decide(true, false),
            CloseDisposition::Hide
        );
        assert_eq!(
            CloseDisposition::decide(true, true),
            CloseDisposition::Destroy
        );
        assert_eq!(
            CloseDisposition::decide(false, false),
            CloseDisposition::Destroy
        );
        assert_eq!(
            CloseDisposition::decide(false, true),
            CloseDisposition::Destroy
        );
    }

    /// ホットキーで隠すのは「主窓が前面」かつ「格納が効いている」ときだけ（#2192）。格納が
    /// 効いていないのに隠すと戻す手段がホットキーしか無い窓を作り、前面でないのに隠すと
    /// 他のアプリから呼び出したつもりが消える。
    #[test]
    fn hotkey_hides_only_when_a_main_window_is_in_front_and_tray_is_on() {
        assert_eq!(HotkeyAction::decide(true, true), HotkeyAction::Hide);
        assert_eq!(HotkeyAction::decide(true, false), HotkeyAction::Activate);
        assert_eq!(HotkeyAction::decide(false, true), HotkeyAction::Activate);
        assert_eq!(HotkeyAction::decide(false, false), HotkeyAction::Activate);
    }

    /// **`WM_HOTKEY` の腕は往復する入口（`on_hotkey`）を呼び、格納の要求を受ける腕は
    /// `CloseDisposition` を引き直してから隠す**（#2192 の配線）。
    ///
    /// 前者が `activate()` へ戻ると往復が消えるだけで単体テストは全部通る。後者が引き直しを
    /// 落とすと、投函から配達の間にアイコンが消えた（`TaskbarCreated` で出し直せなかった）
    /// 要求が、戻す手段の無い窓を作る——実機でその隙を作らないと見えないので、ここで固定する。
    #[test]
    fn the_hotkey_arm_toggles_and_the_hide_request_rechecks_the_disposition() {
        let host = crate::source_of!("resident/host.rs");
        let arm = host
            .find("            WM_HOTKEY => {")
            .expect("ホスト窓に `WM_HOTKEY` の腕が無い");
        let arm_body = &host[arm..];
        let end = arm_body.find("\n            }\n").expect("腕の終わり");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("super::on_hotkey()"),
            "`WM_HOTKEY` の腕が `on_hotkey` を呼んでいない（往復しない）"
        );
        assert!(
            !arm_body.contains("activate()"),
            "`WM_HOTKEY` の腕が `activate` を直に呼んでいる（前面でも隠れない）"
        );

        let handler = crate::source_of!("main_window/app_messages.rs");
        let arm = handler
            .find("AppMessage::HideToTrayRequested =>")
            .expect("`HideToTrayRequested` の腕が無い");
        let arm_body = &handler[arm..];
        let end = arm_body.find("\n            }\n").expect("腕の終わり");
        let arm_body = &arm_body[..end];
        let recheck = arm_body.find("CloseDisposition::current()").expect(
            "`HideToTrayRequested` の腕が `CloseDisposition::current()` を引き直していない",
        );
        let hide = arm_body
            .find("hide_to_tray(")
            .expect("`HideToTrayRequested` の腕が `hide_to_tray` を呼んでいない");
        assert!(
            recheck < hide,
            "引き直しが `hide_to_tray` より後にある（隠してから見ても遅い）"
        );
        // 無効化された窓（モーダルが押さえている）は隠さない。× / 最小化は利用者入力なので
        // 無効化された窓に届かないが、投函は届く——落とすと多窓でダイアログだけが画面に浮く。
        let enabled = arm_body
            .find("IsWindowEnabled(hwnd)")
            .expect("`HideToTrayRequested` の腕が `IsWindowEnabled` を見ていない");
        assert!(
            enabled < hide,
            "`IsWindowEnabled` の判定が `hide_to_tray` より後にある"
        );
    }

    /// ホスト窓が無い（headless）状態でも、config の写しと検証は行われ、不正なホットキーは
    /// 理由つきで返る。OS への反映は無い。
    #[test]
    fn apply_reports_an_invalid_hotkey_without_a_host() {
        use crate::domain::config::ResidentConfig;
        let config = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some("Ctrl+Shift+E".to_string()),
            }),
            ..Default::default()
        };
        let failures = apply(&config);
        assert_eq!(
            failures,
            vec![ApplyFailure::HotkeyInvalid {
                value: "Ctrl+Shift+E".to_string(),
                reason: HotkeyRejection::Reserved,
            }]
        );
        assert_eq!(applied().hotkey, None, "不正な chord は登録しない");
    }
}
