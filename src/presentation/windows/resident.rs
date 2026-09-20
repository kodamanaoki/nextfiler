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
//! - **終了**（メニューバーの「終了」/ トレイの「終了」）は [`quit_all`] 1 か所——先に終了の
//!   印を立ててから全窓へ `WM_CLOSE` を投函する。印が無いと格納が効いている間は全窓が隠れる
//!   だけでプロセスが終わらない。
//!
//! ## 閉じる入口の合流点
//!
//! × / `Alt+F4`（`DefWindowProc` → `WM_CLOSE`）、`IDM_FILE_EXIT`（`WM_CLOSE` の投函）、
//! `Esc` の終了確認（`WM_CLOSE` の送信）、最小化（`WM_SYSCOMMAND` / `SC_MINIMIZE`）はすべて
//! `lifecycle.rs` で [`CloseDisposition::decide`] を引く。ここ以外で `DestroyWindow` を
//! 主窓に直接呼ぶ経路を作ると、その経路だけ格納をすり抜ける。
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

    /// ホスト窓が無い（headless）状態でも、config の写しと検証は行われ、不正なホットキーは
    /// 理由つきで返る。OS への反映は無い。
    #[test]
    fn apply_reports_an_invalid_hotkey_without_a_host() {
        use crate::domain::config::ResidentConfig;
        let config = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some("Ctrl+E".to_string()),
            }),
            ..Default::default()
        };
        let failures = apply(&config);
        assert_eq!(
            failures,
            vec![ApplyFailure::HotkeyInvalid {
                value: "Ctrl+E".to_string(),
                reason: HotkeyRejection::Reserved,
            }]
        );
        assert_eq!(applied().hotkey, None, "不正な chord は登録しない");
    }
}
