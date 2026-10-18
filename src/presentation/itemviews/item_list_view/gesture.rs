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
use crate::presentation::command_registry::{self, Scope};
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

#[cfg(test)]
impl Pending {
    /// これまでに確定した方向列（テスト用）。
    pub(super) fn gesture_for_test(&self) -> &Gesture {
        self.tracker.gesture()
    }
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

/// 右ボタンの押下をどこへ回すか。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Press {
    /// ジェスチャの追跡を始める。
    Gesture,
    /// 右ドラッグ（#590）の保留へ入る。
    RightDrag,
    /// どちらも始めない（従来どおり `DefWindowProc` が右クリックメニューを出す）。
    Plain,
}

/// 押下の振り分け。`candidate` は押下位置がドラッグ候補の行か、`enabled` はジェスチャに
/// 割り当てが 1 件でもあるか、`on_items` は `on_items = "gesture"` か。
///
/// **行の上は既定で右ドラッグ**。ジェスチャを優先するのは `on_items = "gesture"` のときだけで、
/// ここが崩れると既定設定のまま行の上の右ドラッグ（コピー/移動）が使えなくなる。
pub(super) fn route_press(candidate: bool, enabled: bool, on_items: bool) -> Press {
    match (candidate, enabled) {
        (true, true) if on_items => Press::Gesture,
        (true, _) => Press::RightDrag,
        (false, true) => Press::Gesture,
        (false, false) => Press::Plain,
    }
}

/// 設定から振り分けを決める（[`route_press`] の実引数を束縛表から引く）。
pub(super) fn route_press_from_config(candidate: bool) -> Press {
    route_press(
        candidate,
        binding::gestures_enabled(),
        binding::gesture_on_items() == crate::domain::config::GestureOnItems::Gesture,
    )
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
        // 行の上のインフォチップ（#896）は軌跡チップと同じ窓なので、表示待ちも含めて畳んでおく。
        cancel_info_tip(hwnd, state);
        let stroke = DEFAULT_STROKE_PX_96DPI * state.dpi as i32 / 96;
        state.gesture = Some(Pending {
            tracker: GestureTracker::new((start.x, start.y), stroke),
            start,
            grabbed,
        });
    }
}

/// 追跡中の移動。`(x, y)` は `WM_MOUSEMOVE` のクライアント座標。方向が 1 つ増えたら軌跡チップを
/// 更新する。
///
/// 座標は `GetCursorPos` でなくメッセージから取る。押下点（`arm` の `start`）も同じくメッセージ
/// 由来なので座標系が揃い、テストから `WM_MOUSEMOVE` を送って駆動できる。
pub(super) fn on_move(hwnd: HWND, x: i32, y: i32) {
    let mut cur = POINT { x, y };
    let _ = unsafe { ClientToScreen(hwnd, &mut cur) };
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(pending) = state.gesture.as_mut() else {
        return;
    };
    if !pending.tracker.feed((cur.x, cur.y)) {
        return;
    }
    let content = tip_content(pending.tracker.gesture(), state.mode == ViewMode::Tree);
    // ポップアップのオーナーはトップレベルウィンドウでなければならない（このビューは子窓）。
    let owner = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let (palette, dpi) = (state.tip_palette, state.dpi);
    state
        .info_tip
        .show(owner, &content, None, palette, dpi, cur);
}

/// 軌跡チップの内容。1 行目に方向列（矢印）、2 行目に割り当てられたコマンド名。
fn tip_content(gesture: &Gesture, tree: bool) -> InfoTipContent {
    let command = gesture_command_for(gesture, tree)
        .and_then(command_label)
        .unwrap_or_else(|| crate::fl!("gesture-tip-unassigned"));
    InfoTipContent {
        name: gesture.to_string(),
        details: vec![(crate::fl!("gesture-tip-command"), command)],
    }
}

/// `gesture` に割り当てられたコマンドのうち、このビュー（ツリーか一覧か）で効くもの。
///
/// `[keybindings]` と同じく、一覧専用（[`Scope::List`]）のコマンドはツリーでは、ツリー専用は
/// 一覧では引かない（キー操作で「一覧専用の操作はツリーでは何も起きない」のと揃える）。
fn gesture_command_for(gesture: &Gesture, tree: bool) -> Option<usize> {
    binding::gesture_command(gesture).filter(|&id| applies_in(id, tree))
}

/// コマンド `id` がこのビューで効くか。登録に無い id（ユーザー定義コマンドの名指し帯）は常に効く。
fn applies_in(id: usize, tree: bool) -> bool {
    match command_registry::by_id(id).map(|c| c.scope) {
        Some(Scope::List) => !tree,
        Some(Scope::Tree) => tree,
        _ => true,
    }
}

/// コマンド id の表示名。ユーザー定義コマンドの名指し帯（#1344）はエイリアスをそのまま出す。
fn command_label(id: usize) -> Option<String> {
    if let Some(alias) = binding::user_command_alias(id) {
        return Some(alias);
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
    let tree = match unsafe { state_mut(hwnd) } {
        Some(state) => {
            state.info_tip.hide();
            state.mode == ViewMode::Tree
        }
        None => false,
    };
    Some(classify(&pending, |g| gesture_command_for(g, tree)))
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
///
/// **名指し帯の id（ユーザー定義コマンド、#1344）は投函する前にエイリアスへ解決する。** 帯の id は
/// 実効表の版ごとの slot 番号で、投函から受信までの間に設定の OK で表が作り直されると、同じ番号が
/// 別のエイリアスを指しうる（#1409。PR#2370 レビュー P2）。キー押下は同期で解決するので id のままで
/// よく、後回しにするのはここだけ。
pub(super) fn run_command(hwnd: HWND, id: usize) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    match posted_form(id, binding::user_command_alias) {
        Posted::Alias(alias) => {
            post_app_message(root, AppMessage::RunUserCommandAlias { alias });
        }
        Posted::Command(id) => unsafe {
            let _ = PostMessageW(Some(root), WM_COMMAND, WPARAM(id), LPARAM(0));
        },
    }
}

/// 投函する形（[`run_command`] の判定部）。
#[derive(Debug, PartialEq, Eq)]
enum Posted {
    /// 名指し帯の id を、投函の時点の表で解決したエイリアス。
    Alias(String),
    Command(usize),
}

/// 名指し帯の id ならいまの表でエイリアスへ解決し、それ以外は id のまま運ぶ。
fn posted_form(id: usize, alias_of: impl Fn(usize) -> Option<String>) -> Posted {
    match alias_of(id) {
        Some(alias) => Posted::Alias(alias),
        None => Posted::Command(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 名指し帯の id は投函前にエイリアスへ解決される（#1409 / PR#2370 レビュー P2）。
    ///
    /// 落ちるのは、帯の id をそのまま投函に載せたとき——受け取るまでに表が作り直されると、同じ
    /// slot が別のエイリアスを指して別の外部プロセスが起動する。
    #[test]
    fn alias_band_ids_travel_as_aliases() {
        use crate::presentation::components::menu;

        let lookup =
            |id: usize| (id == menu::USER_ALIAS_CMD_FIRST + 1).then(|| "tool-b".to_string());
        assert_eq!(
            posted_form(menu::USER_ALIAS_CMD_FIRST + 1, lookup),
            Posted::Alias("tool-b".into())
        );
        assert_eq!(
            posted_form(menu::IDM_NAV_BACK, lookup),
            Posted::Command(menu::IDM_NAV_BACK)
        );
    }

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
    fn press_on_row_defaults_to_right_drag() {
        // 既定（on_items = "drag"）では行の上は右ドラッグ。ジェスチャが有効でも奪わない。
        assert_eq!(route_press(true, true, false), Press::RightDrag);
        assert_eq!(route_press(true, false, false), Press::RightDrag);
        // 割り当てが 1 件も無ければ on_items = "gesture" でも右ドラッグのまま。
        assert_eq!(route_press(true, false, true), Press::RightDrag);
        assert_eq!(route_press(true, true, true), Press::Gesture);
    }

    #[test]
    fn press_on_blank_follows_enabled() {
        assert_eq!(route_press(false, true, false), Press::Gesture);
        assert_eq!(route_press(false, true, true), Press::Gesture);
        assert_eq!(route_press(false, false, false), Press::Plain);
    }

    #[test]
    fn list_only_command_does_not_apply_in_tree() {
        let list_only = command_registry::COMMANDS
            .iter()
            .find(|c| c.scope == Scope::List)
            .expect("一覧専用コマンドが 1 つも無い");
        assert!(applies_in(list_only.id, false));
        assert!(!applies_in(list_only.id, true));
        // 名指し帯（登録に無い id）はどちらでも効く。
        let alias = crate::presentation::components::menu::USER_ALIAS_CMD_FIRST;
        assert!(applies_in(alias, true));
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
