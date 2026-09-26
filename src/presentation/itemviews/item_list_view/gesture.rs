//! `ItemListView` のマウスジェスチャ（#1436）。
//!
//! 右ボタンを押したまま動かした方向列（[`GestureTracker`]）を追い、離した時点の列に割り当てられた
//! コマンドを実行する。方向列の認識とコマンドの解決は Win32 に依らない側（`domain::mouse_gesture` と
//! `keyboard::binding`）が持ち、ここはキャプチャ・軌跡チップ・実行の投函だけを担う。
//!
//! ## 右ドラッグ（#590）との住み分け
//!
//! 押下位置がドラッグ候補の行なら、既定（`on_items = "drag"`）は従来どおり右ドラッグの保留
//! （`DndState::rdrag`）へ入り、ジェスチャは始めない。余白・チェックボックス・展開 glyph・`..` で
//! 押したときと、`on_items = "gesture"` で行の上を押したときだけここへ来る。
//!
//! ## 1 画も成立しないまま離したとき
//!
//! 通常の右クリックとしてコンテキストメニューを出す。載せる座標は**押下点**（#1742 と同じ理由。
//! 選択は押下時点の行に揃えてあるので、解放位置を載せると受け手の再ヒットテストが別の行を指しうる）。

use super::*;
use crate::domain::mouse_gesture::{DEFAULT_STROKE_PX_96DPI, Gesture, GestureTracker};
use crate::presentation::command_registry;
use crate::presentation::components::info_tip::InfoTipContent;
use crate::presentation::keyboard::binding;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_COMMAND};

/// ジェスチャの追跡中の状態。`WM_RBUTTONDOWN` で立て、`WM_RBUTTONUP` / `WM_CAPTURECHANGED` で捨てる。
pub(super) struct Pending {
    tracker: GestureTracker,
    /// 押下点（スクリーン座標）。1 画も成立しなかったときのコンテキストメニューに載せる。
    start: POINT,
    /// 押下位置のドラッグ候補行（`on_items = "gesture"` で行の上を押したときだけ `Some`）。
    /// 1 画も成立しなかったときは、右ドラッグ保留の解放と同じくこの行を単独選択する。
    grabbed: Option<usize>,
}

/// 離したときに何をするか。
#[derive(Debug, PartialEq)]
pub(super) enum Release {
    /// 割り当てられたコマンドを実行する。
    Command(usize),
    /// 方向列はあるが割り当てが無い。何もしない（メニューも出さない）。
    Unassigned,
    /// 1 画も成立していない。通常の右クリックとして扱う。
    Click {
        start: POINT,
        grabbed: Option<usize>,
    },
}

/// 離した時点の方向列から、することを決める。`lookup` は方向列 → コマンド id。
fn classify(pending: &Pending, lookup: impl Fn(&Gesture) -> Option<usize>) -> Release {
    if !pending.tracker.has_stroke() {
        return Release::Click {
            start: pending.start,
            grabbed: pending.grabbed,
        };
    }
    match lookup(pending.tracker.gesture()) {
        Some(id) => Release::Command(id),
        None => Release::Unassigned,
    }
}

/// ジェスチャを有効にして押下を追えるか（割り当てが 1 件でもあるか）。
pub(super) fn enabled() -> bool {
    binding::gestures_enabled()
}

/// 行の上での押下をジェスチャに回すか（`on_items = "gesture"`）。
pub(super) fn on_items() -> bool {
    binding::gesture_on_items() == crate::domain::config::GestureOnItems::Gesture
}

/// 押下を受けて追跡を始める。`start` はスクリーン座標。
///
/// **キャプチャを先に取る**（タブバーと同じ作法）。状態を先に立てると、取得に伴う
/// `WM_CAPTURECHANGED` がいま立てた状態を消しうる。
pub(super) fn arm(hwnd: HWND, start: POINT, grabbed: Option<usize>) {
    unsafe {
        SetCapture(hwnd);
    }
    if let Some(state) = unsafe { state_mut(hwnd) } {
        let stroke = DEFAULT_STROKE_PX_96DPI * state.dpi as i32 / 96;
        state.gesture = Some(Pending {
            tracker: GestureTracker::new((start.x, start.y), stroke),
            start,
            grabbed,
        });
    }
}

/// 追跡中の移動。方向が 1 つ増えたら軌跡チップを更新する。
pub(super) fn on_move(hwnd: HWND) {
    let mut cur = POINT::default();
    if unsafe { GetCursorPos(&mut cur) }.is_err() {
        return;
    }
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(pending) = state.gesture.as_mut() else {
        return;
    };
    if !pending.tracker.feed((cur.x, cur.y)) {
        return;
    }
    let content = tip_content(pending.tracker.gesture());
    // ポップアップのオーナーはトップレベルウィンドウでなければならない（このビューは子窓）。
    let owner = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let (palette, dpi) = (state.tip_palette, state.dpi);
    state.info_tip.show(owner, &content, palette, dpi, cur);
}

/// 軌跡チップの内容。1 行目に方向列（矢印）、2 行目に割り当てられたコマンド名。
fn tip_content(gesture: &Gesture) -> InfoTipContent {
    let command = binding::gesture_command(gesture)
        .and_then(command_label)
        .unwrap_or_else(|| crate::fl!("gesture-tip-unassigned"));
    InfoTipContent {
        name: gesture.to_string(),
        details: vec![(crate::fl!("gesture-tip-command"), command)],
    }
}

/// コマンド id の表示名。ユーザー定義コマンドの名指し帯（#1344）はエイリアスをそのまま出す。
fn command_label(id: usize) -> Option<String> {
    if let Some(alias) = binding::user_command_alias(id) {
        return Some(alias.to_string());
    }
    command_registry::by_id(id).map(|c| crate::infrastructure::i18n::tr(c.name_key))
}

/// `WM_RBUTTONUP` で追跡中なら終わらせ、することを返す。追跡していなければ `None`。
///
/// 状態を**取り出してから**キャプチャを放す。`ReleaseCapture` は `WM_CAPTURECHANGED` を同期で
/// 呼ぶので、先に放すとそちらの破棄が先に走り、ここで読む状態が消えている。
pub(super) fn finish(hwnd: HWND) -> Option<Release> {
    let pending = unsafe { state_mut(hwnd) }.and_then(|s| s.gesture.take())?;
    unsafe {
        let _ = ReleaseCapture();
    }
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.info_tip.hide();
    }
    Some(classify(&pending, binding::gesture_command))
}

/// キャプチャを失った等で追跡を捨てる。追跡していたときだけ軌跡チップを隠す。
pub(super) fn cancel(state: &mut ViewState) {
    if state.gesture.take().is_some() {
        state.info_tip.hide();
    }
}

/// 割り当てられたコマンドを実行する。
///
/// **投函する**（`PostMessageW`）。いまはビューの `wnd_proc` の中で、メイン窓の `WindowState` を
/// 握っていないが、コマンドは一覧の差し替え（戻る・上へ）でこのビュー自身のモデルを置き換える。
/// 同期で送ると、この `WM_RBUTTONUP` 処理の途中でビュー状態が書き換わる。
pub(super) fn run_command(hwnd: HWND, id: usize) {
    unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        let _ = PostMessageW(Some(root), WM_COMMAND, WPARAM(id), LPARAM(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(moves: &[(i32, i32)], grabbed: Option<usize>) -> Pending {
        let mut tracker = GestureTracker::new((0, 0), 24);
        for &pt in moves {
            tracker.feed(pt);
        }
        Pending {
            tracker,
            start: POINT { x: 0, y: 0 },
            grabbed,
        }
    }

    #[test]
    fn release_without_stroke_is_a_click_at_press_point() {
        // 閾値未満の移動だけで離した: コマンドの有無に関わらず右クリック扱い。
        let p = pending(&[(10, 5)], Some(3));
        assert_eq!(
            classify(&p, |_| Some(42)),
            Release::Click {
                start: POINT { x: 0, y: 0 },
                grabbed: Some(3),
            }
        );
    }

    #[test]
    fn release_with_assigned_gesture_runs_command() {
        let p = pending(&[(-30, 0)], None);
        let left = Gesture::parse("L").unwrap();
        assert_eq!(
            classify(&p, |g| (*g == left).then_some(7)),
            Release::Command(7)
        );
    }

    #[test]
    fn release_with_unassigned_gesture_does_nothing() {
        // 1 画でも成立していればメニューには落ちない（ジェスチャを諦めたつもりでメニューが出ない）。
        let p = pending(&[(0, 30)], None);
        assert_eq!(classify(&p, |_| None), Release::Unassigned);
    }
}
