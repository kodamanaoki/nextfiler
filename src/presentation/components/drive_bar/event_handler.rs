//! DriveBar（#832）のマウス・キーボード処理とドロップダウン。
//!
//! フィールドのクリック（または下矢印 / F4 / Space / Enter）でドライブ一覧の
//! ポップアップメニューを開く。項目が選ばれたら選択を更新し、システム COMBOBOX と同じ
//! `WM_COMMAND(id, CBN_SELCHANGE)` を親へ送って既存のナビゲーション経路（`control.rs`）へ
//! 合流する。表示同期（`select_drive_from_path` 等）はこの通知を送らない。

use super::capacity;
use super::state::DriveBarState;
use crate::presentation::components::menu_builder::MenuBuilder;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_F4, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GA_ROOT, GetAncestor,
    GetClientRect, GetDlgCtrlID, GetParent, SendMessageW, WM_COMMAND,
};

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// WM_MOUSEMOVE ハンドラー。hover を立て、離脱通知を購読する。
pub(crate) unsafe fn handle_mouse_move(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if state.set_hover(window, true) {
            // hover の開始点で空き容量を取り直す（#881）。待たずに投げるだけなので、島を
            // マウスが素通りしてもカクつかない。表示にはキャッシュ（直前の問い合わせ結果）を使う。
            capacity::refresh_tooltip(state, window, true);
        }
        if !state.tracking_mouse.get() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.tracking_mouse.set(true);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// WM_MOUSELEAVE ハンドラー。hover を消す。
pub(crate) unsafe fn handle_mouse_leave(state: &DriveBarState, window: HWND) -> LRESULT {
    state.set_hover(window, false);
    state.tracking_mouse.set(false);
    LRESULT(0)
}

/// hover のフェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_hover_fade_tick(state: &DriveBarState, window: HWND) -> LRESULT {
    state.tick_hover(window);
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラー。フォーカスを取り、ドロップダウンを開く。
pub(crate) unsafe fn handle_lbutton_down(state: &DriveBarState, window: HWND) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
        open_dropdown(state, window);
        LRESULT(0)
    }
}

/// 右クリックメニューの項目（#1495 / #1414 / #1378）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DriveBarAction {
    /// `subst` のマウント解除。文字（大文字）。
    Unmount(char),
    /// ネットワークドライブの切断（#1378）。文字（大文字）。
    DisconnectNetwork(char),
    /// 安全な取り外し。ドライブルート（`E:\`）。
    Eject(String),
}

/// バーが表示している選択中のドライブに対して出す項目を、メニューの並び順で返す。
///
/// `subst` ドライブは**解除だけ**（実体側が取り外し可能でも取り外しは出さない。ツリーと同じ）。
/// ネットワークドライブは**切断だけ**（#1378）。どれでもなければ空（メニューを出さない）。
/// `drives` は供給元 `list_drives()` の形（`"E:\"`）。`is_ejectable` / `is_subst` /
/// `is_network` は呼び出し側が渡す判定（I/O を伴わない/即座に戻るもの）で、UI スレッドから
/// 呼んでよい。
pub(crate) fn context_actions(
    drives: &[String],
    selected: Option<usize>,
    is_ejectable: impl Fn(char) -> bool,
    is_subst: impl Fn(char) -> bool,
    is_network: impl Fn(char) -> bool,
) -> Vec<DriveBarAction> {
    let Some(drive) = selected.and_then(|i| drives.get(i)) else {
        return Vec::new();
    };
    let mut chars = drive.chars();
    let Some(letter) = chars.next().map(|c| c.to_ascii_uppercase()) else {
        return Vec::new();
    };
    if !letter.is_ascii_alphabetic() || chars.next() != Some(':') {
        return Vec::new();
    }
    if is_subst(letter) {
        vec![DriveBarAction::Unmount(letter)]
    } else if is_network(letter) {
        vec![DriveBarAction::DisconnectNetwork(letter)]
    } else if is_ejectable(letter) {
        vec![DriveBarAction::Eject(format!("{letter}:\\"))]
    } else {
        Vec::new()
    }
}

/// WM_CONTEXTMENU ハンドラー（#1495 / #1414）。バーが表示している選択中のドライブに対して
/// [`context_actions`] が決めた項目（`subst` なら「マウント解除」、取り外し可能なら「ドライブの
/// 安全な取り外し」）のポップアップを出し、選ばれたらトップレベル窓へ `UnmountDriveRequested` /
/// `EjectDriveRequested` を投函する（`WindowState` を持たない子窓なので `post` で渡す）。
///
/// 出す項目が無い・未選択のときは何も出さず `LRESULT(0)` で握りつぶす。`DefWindowProc` へ流すと
/// 親（メインウィンドウ）へ転送されるが、そこはバー上の右クリックに対してメニューを持たない
/// （ツリー以外のヒットは何も出さない）ので、流しても結果は同じ。
pub(crate) unsafe fn handle_context_menu(
    state: &DriveBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let actions = {
            let drives = state.drives.borrow();
            context_actions(
                &drives,
                state.selected.get(),
                crate::application::removable_drives::is_ejectable_drive,
                |letter| crate::infrastructure::dos_device::subst_target(letter).is_some(),
                |letter| {
                    crate::infrastructure::network_drive::drive_connection(letter).is_network()
                },
            )
        };
        if actions.is_empty() {
            return LRESULT(0);
        }
        let Ok(mut builder) = MenuBuilder::new_popup() else {
            return LRESULT(0);
        };
        if let Some(style) = state.menu_style.get() {
            builder = builder.with_style(style);
        }
        // 項目 id は並び順の 1 始まり（0 は「キャンセル」）。
        for (i, action) in actions.iter().enumerate() {
            let label = match action {
                DriveBarAction::Unmount(_) => crate::fl!("menu-unmount-drive"),
                DriveBarAction::DisconnectNetwork(_) => crate::fl!("menu-disconnect-network-drive"),
                DriveBarAction::Eject(_) => crate::fl!("menu-eject-drive"),
            };
            builder = builder.add_item(i + 1, &label);
        }

        // マウス由来は押した点（スクリーン座標）。キーボード由来（Shift+F10 / アプリケーション
        // キー）は (-1, -1) で押した場所が無いので、`open_dropdown` と同じバーの下端左へ出す。
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        let (px, py) = if x == -1 && y == -1 {
            let mut rc = RECT::default();
            let _ = GetClientRect(window, &mut rc);
            let mut pt = POINT {
                x: rc.left,
                y: rc.bottom,
            };
            let _ = ClientToScreen(window, &mut pt);
            (pt.x, pt.y)
        } else {
            (x, y)
        };

        let cmd =
            crate::presentation::windows::window_state::popup_host::open(builder, window, (px, py));
        let chosen = cmd.checked_sub(1).and_then(|i| actions.into_iter().nth(i));
        if let Some(action) = chosen {
            let top = GetAncestor(window, GA_ROOT);
            if !top.0.is_null() {
                use crate::presentation::windows::main_window::app_message::{
                    AppMessage, post_app_message,
                };
                let message = match action {
                    DriveBarAction::Unmount(letter) => AppMessage::UnmountDriveRequested { letter },
                    DriveBarAction::DisconnectNetwork(letter) => {
                        AppMessage::DisconnectNetworkDriveRequested {
                            letter,
                            force: false,
                            expected: None,
                        }
                    }
                    DriveBarAction::Eject(drive_root) => AppMessage::EjectDriveRequested {
                        drive: std::path::PathBuf::from(drive_root),
                    },
                };
                post_app_message(top, message);
            }
        }
        LRESULT(0)
    }
}

/// WM_GETDLGCODE ハンドラー。矢印・Space/Enter を自前処理すると宣言する。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// WM_KEYDOWN ハンドラー。下矢印 / F4 / Space / Enter でドロップダウンを開く。
pub(crate) unsafe fn handle_key_down(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let vkey = wparam.0 as u16;
    if vkey == VK_DOWN.0 || vkey == VK_F4.0 || vkey == VK_SPACE.0 || vkey == VK_RETURN.0 {
        unsafe { open_dropdown(state, window) };
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}

/// WM_SETFOCUS ハンドラー。フォーカス枠を出す。
pub(crate) unsafe fn handle_set_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(true);
    invalidate(window);
    LRESULT(0)
}

/// WM_KILLFOCUS ハンドラー。フォーカス枠を消す。
pub(crate) unsafe fn handle_kill_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(false);
    invalidate(window);
    LRESULT(0)
}

/// ドライブ一覧のポップアップメニューを島の直下へ出し、選択を反映して親へ通知する。
///
/// ポップアップ（自前の `popup_menu`、#853。作れなければ `TrackPopupMenu(TPM_RETURNCMD)` へ
/// 落ちる）はどちらの経路でも選択 ID を同期で返し `WM_COMMAND` を自動送出しない
/// （`MenuBuilder::show_popup` 参照）。ここで自前に `CBN_SELCHANGE` を組み立てて親へ送り、システム
/// COMBOBOX と同じ経路でナビゲートさせる。
unsafe fn open_dropdown(state: &DriveBarState, window: HWND) {
    unsafe {
        let drives = state.drives.borrow().clone();
        if drives.is_empty() {
            return;
        }
        let Ok(mut builder) = MenuBuilder::new_popup() else {
            return;
        };
        if let Some(style) = state.menu_style.get() {
            builder = builder.with_style(style);
        }
        let selected = state.selected.get();
        // 各ドライブの空き容量を併記する（#881）。問い合わせは背景スレッドへ出し、上限時間だけ
        // 待って間に合ったぶんを使う（`capacity` のモジュールコメント参照。実機のマップネット
        // ワークドライブはコールドで 5.8 秒かかり、同期で回すとここでアプリが固まる）。
        let caps = capacity::probe(&drives, &state.capacities, capacity::PROBE_BUDGET);
        let labels: Vec<String> = drives
            .iter()
            .map(|d| capacity::menu_item_text(d, capacity::capacity_text(&caps, d).as_deref()))
            .collect();

        // 項目 ID は 0 を「キャンセル」に使うため 1 始まり。
        for (i, label) in labels.iter().enumerate() {
            builder = builder.add_check_item(i + 1, label, selected == Some(i), true);
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(window, &mut rc);
        let mut origin = POINT::default();
        let _ = ClientToScreen(window, &mut origin);
        let (anchor, island) = dropdown_placement(rc, origin);
        builder = builder.with_exclude(island);

        // ポップアップはモーダルループなので、開くのは `popup_host` へ通す（#1725）。ここは
        // `WindowState` を一切持たない経路（バー自身の状態しか触らない）。
        let cmd =
            crate::presentation::windows::window_state::popup_host::open(builder, window, anchor);

        if cmd == 0 {
            return; // キャンセル
        }
        choose_drive(state, window, cmd - 1);
    }
}

/// ドロップダウンの anchor（島の下端左）と除外矩形（島そのもの）を画面座標で返す。
///
/// `client` はバーのクライアント矩形、`origin` はクライアント原点の画面座標。島を除外矩形に
/// するのは #2558——下に収まらず上へ反転したとき、anchor（島の下端）基準だとポップアップが
/// 島に重なり、開いた押下の離しが最下段の項目を実行する。anchor は除外矩形から作るので、
/// 2 つが別々の座標で食い違うことは無い。
fn dropdown_placement(client: RECT, origin: POINT) -> ((i32, i32), RECT) {
    let island = RECT {
        left: origin.x + client.left,
        top: origin.y + client.top,
        right: origin.x + client.right,
        bottom: origin.y + client.bottom,
    };
    ((island.left, island.bottom), island)
}

/// `index` のドライブを選び、親へ通知してそのドライブルートへ移動させる。
///
/// ドロップダウンからの選択と、支援技術からの実行（[`accessible`](super::accessible)）の
/// 共通の出口。
///
/// 明示的に項目が選ばれた以上、選択が同じでも必ず親へ通知する。選択は現在パスのドライブへ
/// 追随する（#972）ため、`C:\Windows` から `C:` を選ぶ操作は「同じ選択」になるが、ユーザーの
/// 意図はドライブ直下へ戻ること。ここで早期 return するとその導線が無反応になる。再描画だけは
/// 選択が変わったときに限る。
pub(crate) unsafe fn choose_drive(state: &DriveBarState, window: HWND, index: usize) {
    if state.selected.get() != Some(index) {
        state.selected.set(Some(index));
        invalidate(window);
    }
    unsafe { notify_parent(window) };
}

/// システム COMBOBOX と同じ `WM_COMMAND(id, CBN_SELCHANGE)` を親へ送る。
unsafe fn notify_parent(window: HWND) {
    unsafe {
        let Ok(parent) = GetParent(window) else {
            return;
        };
        let id = GetDlgCtrlID(window) as u32 & 0xFFFF;
        let wparam = ((CBN_SELCHANGE as usize) << 16) | id as usize;
        SendMessageW(
            parent,
            WM_COMMAND,
            Some(WPARAM(wparam)),
            Some(LPARAM(window.0 as isize)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{DriveBarAction, context_actions, dropdown_placement};
    use windows::Win32::Foundation::{POINT, RECT};

    fn drives() -> Vec<String> {
        vec!["C:\\".to_string(), "E:\\".to_string()]
    }

    #[test]
    fn context_actions_follow_selected_drive_kind() {
        let only_e = |c: char| c == 'E';
        let none = |_: char| false;
        let only_e_subst = |c: char| c == 'E';
        // 選択なし
        assert!(context_actions(&drives(), None, only_e, none, none).is_empty());
        // どちらでもない（C）
        assert!(context_actions(&drives(), Some(0), only_e, none, none).is_empty());
        // 取り外し可で subst でない → Eject のみ
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, none, none),
            vec![DriveBarAction::Eject("E:\\".to_string())]
        );
        // subst かつ取り外し可 → Unmount のみ（Eject は出さない）
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, only_e_subst, none),
            vec![DriveBarAction::Unmount('E')]
        );
        // subst で取り外し不可 → Unmount のみ
        assert_eq!(
            context_actions(&drives(), Some(1), none, only_e_subst, none),
            vec![DriveBarAction::Unmount('E')]
        );
        // ネットワークドライブ → 切断のみ（#1378）。ネットワークドライブは取り外し対象に
        // ならないが、判定が両方立っても切断を優先する
        let only_e_network = |c: char| c == 'E';
        assert_eq!(
            context_actions(&drives(), Some(1), none, none, only_e_network),
            vec![DriveBarAction::DisconnectNetwork('E')]
        );
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, none, only_e_network),
            vec![DriveBarAction::DisconnectNetwork('E')]
        );
        // subst が先（subst の実体がネットワーク上でも、文字そのものは subst）
        assert_eq!(
            context_actions(&drives(), Some(1), none, only_e_subst, only_e_network),
            vec![DriveBarAction::Unmount('E')]
        );
        // 範囲外
        assert!(context_actions(&drives(), Some(2), only_e, only_e_subst, none).is_empty());
    }

    /// ドロップダウンは島を除外矩形にして開く（#2558）。
    ///
    /// 下に収まらず上へ反転したとき、除外矩形が無いとポップアップの下端が島の下端に揃って
    /// 島を覆い、開いた押下の離しが最下段のドライブを実行する（実機の main で、押して離す
    /// だけで `C:\` から最下段の `P:\` へ移動したのを測った）。配置の計算そのものは
    /// `popup_menu::layout` のテストが縛るので、ここでは**この入口が島そのものを除外矩形に
    /// して、同じ組から anchor を取ること**を見る。矩形の値は `dropdown_placement` の表明で、
    /// 入口がそれを通していることは書き方の側で見る（ポップアップは HWND 無しでは開けない。
    /// コメントは落とす）。
    #[test]
    fn the_dropdown_excludes_its_island() {
        // クライアント (0,0)-(200,32) が画面 (100,1000) にあるバー。
        let client = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 32,
        };
        let (anchor, island) = dropdown_placement(client, POINT { x: 100, y: 1000 });
        // 除外矩形は島の全体（高さ 0 や原点の換算漏れでは上への反転の基準が anchor と同じになる）。
        assert_eq!(
            (island.left, island.top, island.right, island.bottom),
            (100, 1000, 300, 1032)
        );
        // anchor は島の下端左。
        assert_eq!(anchor, (100, 1032));

        let src = crate::source_of!("event_handler.rs");
        let body = src
            .split("unsafe fn open_dropdown(")
            .nth(1)
            .expect("`open_dropdown` が見つからない。走査が壊れている");
        let end = body
            .find("\n}\n")
            .expect("`open_dropdown` の終わりが見つからない。走査が壊れている");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("let (anchor, island) = dropdown_placement(")
                && code.contains(".with_exclude(island)")
                && code.contains("popup_host::open(builder, window, anchor)"),
            "`open_dropdown` が島を除外矩形として渡していない（#2558）:\n{code}"
        );
    }
}
