//! キーボードイベントハンドラー
//!
//! アプリケーション全体のキーボードイベントを処理する

use super::binding;
use super::constants;
use crate::presentation::command_handler::CommandHandler;
use crate::presentation::windows::window_state::{
    KeyPrefixController, PendingPrefix, StatusUiController,
};
use crate::presentation::windows::window_state::{SearchController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};

/// キーイベント処理に必要なコンテキスト情報をまとめた構造体
pub struct KeyEventContext {
    pub vkey: u16,
    pub ctrl_pressed: bool,
    pub shift_pressed: bool,
    /// `Alt` 押下（#1037）。`Alt` 併用キーは `WM_SYSKEYDOWN` で届き、
    /// [`KeyEventFilter`](crate::presentation::key_event_filter) が同期 `SendMessage` で
    /// ここへ転送するため、転送先で読む [`GetKeyState`] はその打鍵時の状態のまま。
    pub alt_pressed: bool,
    pub is_tree_focused: bool,
    /// 一覧（アクティブペインのアクティブタブ）またはツリーに `GetFocus` があるか（#2293）。
    /// 検索中だけ効く操作（`Ctrl+Space` 等、`keyboard/search.rs`）の受け付け可否に使う。
    pub in_view_focus: bool,
}

impl KeyEventContext {
    fn new(state: &WindowState, vkey: u16) -> Self {
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift_pressed = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let alt_pressed = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let focus_hwnd = unsafe { GetFocus() };
        let is_tree_focused = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| focus_hwnd == tv.get_handle())
            .unwrap_or(false);
        let is_list_focused = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| focus_hwnd == lv.get_handle())
            .unwrap_or(false);
        Self {
            vkey,
            ctrl_pressed,
            shift_pressed,
            alt_pressed,
            is_tree_focused,
            in_view_focus: is_tree_focused || is_list_focused,
        }
    }

    /// フォーカス文脈 → 束縛テーブルの [`Scope`](binding::Scope)。
    /// ツリーにフォーカスが無ければリスト扱いにする（アドレスバー / Omnibar 上のキーは
    /// そもそも [`KeyEventFilter`](crate::presentation::key_event_filter) が別ハンドラーへ
    /// 振り分けるため、ここへは届かない）。
    fn scope(&self) -> binding::Scope {
        if self.is_tree_focused {
            binding::Scope::Tree
        } else {
            binding::Scope::List
        }
    }

    /// 押下中の修飾 + 仮想キー → chord。
    fn chord(&self) -> binding::Chord {
        binding::Chord {
            key: self.vkey,
            ctrl: self.ctrl_pressed,
            shift: self.shift_pressed,
            alt: self.alt_pressed,
        }
    }

    /// この文脈で解決される Command ID（`IDM_*`）。未束縛なら `None`。
    fn command(&self) -> Option<usize> {
        binding::command_for(self.chord(), self.scope())
    }
}

/// インクリメンタルサーチを終えたキーを、そこで消費するか（#2276）。
///
/// `Esc` だけが `true`——検索の取消しそのものなので、後段（終了確認）へ渡さない。
/// それ以外（`Enter` / `Tab` / コマンドキー等）は検索を終えてから本来の処理へ進む。
/// ただし内部 D&D・矩形選択の進行中（`pointer_capture_active`）は `Esc` も後段へ渡す——
/// 検索はマウス操作では終わらないので両者は同居しうる。キャプチャを握ったままのドラッグを
/// 残すより、従来どおり同じ打鍵で中止する方を優先する。
fn consumed_by_search_end(vkey: u16, pointer_capture_active: bool) -> bool {
    vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 && !pointer_capture_active
}

/// 二段ストロークの 2 打目をどう扱うか（#1351）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PendingOutcome {
    /// `Esc`: 待ちを取り消すだけ（後段の終了確認などへ渡さない）。
    Cancel,
    /// 割り当てられたコマンドを実行する。
    Run(usize),
    /// 何も割り当てられていない。待ちを解いて知らせる（2 打目自身の単打としては扱わない）。
    Undefined,
}

/// 待っていた 1 打目と 2 打目から、することを決める純関数（#1351）。
///
/// **未定義の 2 打目を単打として流し直さない。** 流し直すと、打ち間違えた 2 打目が別の
/// コマンド（`K` なら新しいフォルダー）として走る。利用者は「二段の途中」のつもりで打っている
/// ので、知らせて止まる方が安全。
fn pending_outcome(
    table: &[binding::Binding],
    pending: PendingPrefix,
    second: binding::Chord,
) -> PendingOutcome {
    if second.key == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 {
        return PendingOutcome::Cancel;
    }
    match binding::sequence_command_in(table, pending.chord, second, pending.scope) {
        Some(id) => PendingOutcome::Run(id),
        None => PendingOutcome::Undefined,
    }
}

/// キーボードイベントハンドラー構造体
pub struct KeyboardHandler;

impl KeyboardHandler {
    /// アプリケーションキーイベントを処理する
    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to handle key events.
    pub unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
    ) -> LRESULT {
        let ctx = KeyEventContext::new(state, vkey);
        Self::dispatch(state, window, &ctx)
    }

    fn dispatch(state: &mut WindowState, window: HWND, ctx: &KeyEventContext) -> LRESULT {
        // 00. 二段ストロークの 2 打目（#1351）。どの特殊段より先に取る——2 打目には `/`・`:`・
        //     `S`・`Enter`・`Tab`・インクリメンタルサーチの起動キーも使えるので、下へ流すと
        //     それぞれの段が奪う。ここへ届くこと自体は `KeyEventFilter` がグローバル段より手前で
        //     転送して保証している。
        //
        //     例外は内部 D&D・矩形選択の進行中の `Esc`（#2276 の `consumed_by_search_end` と同じ
        //     判断）。待ちを解いたうえで後段へ流し、同じ打鍵でドラッグも中止する——待ちの取消で
        //     消費すると、キャプチャを握ったままのドラッグが残る。
        if let Some(pending) = KeyPrefixController::take(state) {
            use crate::presentation::itemviews::item_list_view::{
                is_drag_in_progress, is_rubber_band_in_progress,
            };
            let outcome = pending_outcome(&binding::effective(), pending, ctx.chord());
            let esc_aborts_pointer = outcome == PendingOutcome::Cancel
                && (is_drag_in_progress() || is_rubber_band_in_progress());
            if !esc_aborts_pointer {
                return Self::finish_pending_prefix(state, window, pending, ctx.chord(), outcome);
            }
        }

        // 0. 即時フィルター起動（'/'）。list/tree フォーカス時のみここへ届く（#642 / Omnibar #644）。
        //    検索より前に処理し、'/' を検索入力へ流さない。ツリーにフォーカスがあるときはツリーの
        //    絞り込み（#1447）、それ以外は一覧の絞り込み。振り分けは `activate_for_focus` が持つ。
        if ctx.vkey == constants::KEY_SLASH && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate_for_focus(state, window);
            return LRESULT(0);
        }

        // 0b. コマンドパレット起動（':'）。list/tree フォーカス時のみここへ届く（#42 / Omnibar #644）。
        if ctx.vkey == constants::KEY_COLON && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate_command(state, window);
            return LRESULT(0);
        }

        // 1. 検索ハンドラー: マッチしなければ検索をキャンセル。非英字のコマンドキーで検索中の
        //    場合もここで検索終了する（旧・タブ後の is_command_key 終了処理を包含）。
        if let Some(res) = Self::handle_search(state, window, ctx.chord(), ctx.in_view_focus) {
            return res;
        } else if state.ui.search_state.is_searching {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
            // Esc は検索の取消しだけで消費する（#2276）。段 2 へ落とすと同じ打鍵で終了確認まで
            // 開く。Enter / Tab / コマンドキーは「検索を終えてからそのキーを処理」が意図。
            use crate::presentation::itemviews::item_list_view::{
                is_drag_in_progress, is_rubber_band_in_progress,
            };
            if consumed_by_search_end(
                ctx.vkey,
                is_drag_in_progress() || is_rubber_band_in_progress(),
            ) {
                return LRESULT(0);
            }
        }

        // 1b. 検索モード起動（'S'）。list/tree フォーカス時のみここへ届く（#649 / Omnibar #644）。
        //     S は英字なのでインクリメンタルサーチ（正方向の起動修飾+英字/検索中の文字追加）より
        //     後に判定し、検索中の 's' 入力（照合語追加）を壊さない。'/'・':' と同様に Shift は
        //     見ない。既定では `Shift+S` は段 1 がサーチの起動として先に消費する（#2585）ので、
        //     ここで `Shift+S` を受けるのは起動修飾を `Shift` 以外へ変えた設定のときだけ。
        if ctx.vkey == constants::KEY_S && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
            return LRESULT(0);
        }

        // 2. Enter / Backspace / Tab / Esc。Omnibar 各モード連携・終了確認・D&D 中止といった
        //    フォーカス文脈カスケードのため、固定 chord→command の束縛テーブルには載せず特殊段で扱う。
        if let Some(res) = Self::handle_navigation(state, window, ctx.vkey, ctx.shift_pressed) {
            return res;
        }

        // 3. chord → Command ID → WM_COMMAND（#878 束縛テーブル）。
        //    3 層（横取り判定 / 順序依存パイプライン / 用途別 match）を置き換える単一の引き当て。
        //    フォーカスで scope を決め、Command ID を引いて WM_COMMAND 経路へ合流させる。
        //    未束縛（ツリーでの E/P/U 等）は下の LRESULT(0) で消費のみ＝現状の「握り潰し」と等価。
        //
        //    **ディスパッチャーを直に呼ぶ**（#1896）。`SendMessageW(window, WM_COMMAND, …)` で
        //    自窓へ回すと、受け側の `WM_COMMAND` 腕が `GWLP_USERDATA` からもう 1 本の
        //    `&mut WindowState` を作り、ここで握っている `state` と排他参照が重なる。
        //    `WM_COMMAND` を扱うのは `main_window.rs` の最終 `match` だけなので、直呼びと
        //    送信は等価（`input.rs` の `WM_APPCOMMAND` 腕も同じ形で直に呼んでいる）。
        //    二段ストロークの 1 打目（#1351）は単打の引き当てより先に見る。マージがプレフィックスと
        //    同じ chord の単打を外しているので順序で結果は変わらないが、ここで待ちに入れば
        //    修飾フォールバック（`Shift+F2` → `F2`）で単打へ落ちる余地を考えずに済む。判定は
        //    完全一致のみ（`Shift+F2` は `F2` の二段を始めない）。
        //    一覧 / ツリーにフォーカスがあるときだけ待ちに入る。グローバル段は `Ctrl`+タブ操作を
        //    フォーカスに依らず転送してくるので、アドレスバーで押したそれを 1 打目にすると、
        //    次にアドレスバーへ打つ文字で待ちが解けるだけの空打ちになる。
        if ctx.in_view_focus && binding::is_prefix(ctx.chord(), ctx.scope()) {
            KeyPrefixController::begin(state, ctx.chord(), ctx.scope());
            return LRESULT(0);
        }
        if let Some(id) = ctx.command() {
            unsafe {
                CommandHandler::handle(window, state, WPARAM(id), LPARAM(0));
            }
            return LRESULT(0);
        }

        LRESULT(0)
    }

    /// 待っていた 1 打目と届いた 2 打目で二段ストロークを終える（#1351）。待ちは呼び出し元が
    /// 取り出し済み（Part 0 も戻してある）。
    fn finish_pending_prefix(
        state: &mut WindowState,
        window: HWND,
        pending: PendingPrefix,
        second: binding::Chord,
        outcome: PendingOutcome,
    ) -> LRESULT {
        match outcome {
            PendingOutcome::Cancel => {}
            PendingOutcome::Run(id) => unsafe {
                CommandHandler::handle(window, state, WPARAM(id), LPARAM(0));
            },
            PendingOutcome::Undefined => {
                let keys = binding::parse::display_sequence(pending.chord, Some(second));
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(
                        crate::presentation::components::toast_notification::ToastOptions::info(
                            crate::fl!("toast-key-sequence-undefined", keys = keys),
                        ),
                    );
                }
            }
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::constants::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_F2, VK_F5, VK_F7, VK_INSERT, VK_SPACE,
    };

    /// フォーカス位置 ＋ 修飾から、束縛テーブルが解決する Command ID までを一続きで引く（#895）。
    /// `dispatch` の 3 段目（`WM_COMMAND` へ載せる直前）と同じ経路。
    fn resolve(vkey: u16, ctrl: bool, shift: bool, tree_focused: bool) -> Option<usize> {
        KeyEventContext {
            vkey,
            ctrl_pressed: ctrl,
            shift_pressed: shift,
            alt_pressed: false,
            is_tree_focused: tree_focused,
            in_view_focus: false,
        }
        .command()
    }

    /// [`resolve`] の `Alt` 併用版（#1037）。`Alt` 併用キーは `WM_SYSKEYDOWN` で届き、
    /// [`KeyEventFilter`](crate::presentation::key_event_filter) の転送を経てここへ来る。
    fn resolve_with_alt(vkey: u16, tree_focused: bool) -> Option<usize> {
        KeyEventContext {
            vkey,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: true,
            is_tree_focused: tree_focused,
            in_view_focus: false,
        }
        .command()
    }

    /// 検索を終えたキーのうち、そこで消費するのは `Esc` だけ（#2276）。
    /// `Esc` が落ちると同じ打鍵で終了確認が開き、他のキーまで消費すると「検索を終えてから
    /// コマンドを実行する」（incremental_search.md）が壊れる。
    #[test]
    fn only_escape_is_consumed_by_search_end() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB,
        };
        assert!(
            consumed_by_search_end(VK_ESCAPE.0, false),
            "Esc は検索終了だけで消費"
        );
        assert!(
            !consumed_by_search_end(VK_ESCAPE.0, true),
            "D&D・矩形選択の進行中は Esc も段 2 へ渡してドラッグを中止する"
        );
        for (vk, name) in [
            (VK_RETURN.0, "Enter"),
            (VK_BACK.0, "Backspace（ツールバー「↑」の合成キー）"),
            (VK_TAB.0, "Tab"),
            (VK_DELETE.0, "Delete"),
            (VK_F5.0, "F5"),
            (VK_SPACE.0, "Space"),
            (VK_DOWN.0, "Down"),
        ] {
            assert!(
                !consumed_by_search_end(vk, false),
                "{name} は検索終了後に本来の処理へ進む"
            );
        }
    }

    /// 検索中の Esc は `dispatch` の段 1 で検索を終えて消費し、段 2（`handle_escape_key`）へ
    /// 進まない（#2276）。終了確認は投函なので戻り値では区別できない——段 2 が保持フィルター
    /// （#1347）を解除することを観測点にする。段 1 の早期 return を消すと保持が外れて落ちる。
    /// 対照として、検索していない Esc は段 2 まで届いて保持を解除することも見る。
    #[test]
    fn escape_during_search_ends_search_without_reaching_the_exit_cascade() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("a".into());
        let window = HWND::default();
        let esc = KeyEventContext {
            vkey: VK_ESCAPE.0,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: false,
            is_tree_focused: false,
            in_view_focus: false,
        };
        let held = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .clone()
        };

        state.ui.search_state.is_searching = true;
        KeyboardHandler::dispatch(&mut state, window, &esc);
        assert!(!state.ui.search_state.is_searching, "検索は終わる");
        assert_eq!(
            held(&state).as_deref(),
            Some("a"),
            "検索の取消しだけで消費し、段 2（保持解除・終了確認）へ進まない"
        );

        KeyboardHandler::dispatch(&mut state, window, &esc);
        assert_eq!(held(&state), None, "検索していない Esc は段 2 まで届く");
    }

    /// 表の 1 行: `(vkey, ctrl, shift, ツリーフォーカス, 期待する Command ID, 説明)`。
    type Case = (u16, bool, bool, bool, Option<usize>, &'static str);

    /// 「chord × フォーカス状態 → 解決される Command ID」の表（#895）。
    /// 同じキーがフォーカスで別コマンドになること・片方でのみ束縛されることを 1 つの表で押さえる。
    #[test]
    fn chord_and_focus_resolve_to_command_id_table() {
        let cases: &[Case] = &[
            // --- フォーカスで別コマンドになるキー ---
            (
                KEY_I,
                false,
                false,
                false,
                Some(menu::IDM_FILE_INFO),
                "リストの I はファイル情報",
            ),
            (
                KEY_I,
                false,
                false,
                true,
                Some(menu::IDM_TREE_INFO),
                "ツリーの I はフォルダー情報",
            ),
            (
                KEY_A,
                false,
                false,
                false,
                Some(menu::IDM_FILE_PROPERTIES),
                "リストの A はプロパティ",
            ),
            (
                KEY_A,
                false,
                false,
                true,
                Some(menu::IDM_TREE_ATTRIBUTES),
                "ツリーの A は属性",
            ),
            (
                KEY_T,
                false,
                false,
                false,
                Some(menu::IDM_FILE_TIMESTAMP),
                "リストの T はタイムスタンプ",
            ),
            (
                KEY_T,
                false,
                false,
                true,
                Some(menu::IDM_TREE_TIMESTAMP),
                "ツリーの T もタイムスタンプ（別コマンド）",
            ),
            // --- フォーカス非依存のキー ---
            (
                KEY_K,
                false,
                false,
                false,
                Some(menu::IDM_DIR_NEW),
                "K は新規フォルダー",
            ),
            (
                KEY_K,
                false,
                false,
                true,
                Some(menu::IDM_DIR_NEW),
                "ツリーでも同じ",
            ),
            (
                VK_DELETE.0,
                false,
                false,
                true,
                Some(menu::IDM_EDIT_DELETE),
                "Delete はフォーカスに依らず削除",
            ),
            (
                VK_DELETE.0,
                false,
                true,
                false,
                Some(menu::IDM_EDIT_DELETE_PERMANENT),
                "Shift+Delete は完全削除",
            ),
            (
                VK_F5.0,
                false,
                true,
                false,
                Some(menu::IDM_VIEW_REFRESH),
                "Shift 専用束縛の無いキーは Shift を無視する（Shift+英字はサーチの予約なので F5 で見る）",
            ),
            (
                KEY_K,
                true,
                false,
                false,
                Some(menu::IDM_TRANSFER_REGISTERED_COPY),
                "リストの Ctrl+K は登録フォルダーへ転送（#2585 で Shift+C から退避）",
            ),
            (
                KEY_K,
                true,
                false,
                true,
                None,
                "ツリーでは List 専用に一致せず、Ctrl+英字は K（新規フォルダー）へ落ちない",
            ),
            (
                VK_INSERT.0,
                true,
                false,
                false,
                Some(menu::IDM_TAB_NEW),
                "Ctrl+Insert はタブ追加",
            ),
            // --- 片方のフォーカスでのみ束縛（もう片方は消費のみの no-op）---
            (
                KEY_E,
                false,
                false,
                false,
                Some(menu::IDM_FILE_EDIT),
                "E はリスト専用",
            ),
            (
                KEY_E,
                false,
                false,
                true,
                None,
                "ツリーの E は未束縛（横取りはされるが何も起きない）",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                false,
                Some(menu::IDM_SELECT_TOGGLE),
                "Space はリスト専用",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                true,
                None,
                "ツリーの Space は未束縛",
            ),
            // --- リネームは入口が 2 つ（#899）---
            (
                VK_F2.0,
                false,
                false,
                false,
                Some(menu::IDM_EDIT_RENAME_INLINE),
                "F2 はその場編集（Explorer 準拠）",
            ),
            (
                KEY_R,
                false,
                false,
                false,
                Some(menu::IDM_EDIT_RENAME),
                "R は従来のダイアログ（併存）",
            ),
            (
                VK_F2.0,
                false,
                false,
                true,
                Some(menu::IDM_EDIT_RENAME_INLINE),
                "ツリーフォーカスでも同じコマンド（開始できずダイアログへ落ちるのは実行側の判断）",
            ),
            // --- 更新（#1044）---
            (
                VK_F5.0,
                false,
                false,
                false,
                Some(menu::IDM_VIEW_REFRESH),
                "F5 は最新の情報に更新（アクティブペインの再列挙）",
            ),
            (
                VK_F5.0,
                false,
                false,
                true,
                Some(menu::IDM_VIEW_REFRESH),
                "ツリーフォーカスでも同じコマンド（対象はアクティブペイン）",
            ),
            // --- 未割当 --- `F6` は #1404 で `focus-other-pane` の既定キーになったので、
            // 未束縛の代表は `F7` に移した。
            (
                VK_F7.0,
                false,
                false,
                false,
                None,
                "未割当 chord はどのフォーカスでも解決しない",
            ),
            (VK_F7.0, false, false, true, None, "ツリーでも同様"),
        ];

        for (vkey, ctrl, shift, tree_focused, expected, why) in cases {
            assert_eq!(
                resolve(*vkey, *ctrl, *shift, *tree_focused),
                *expected,
                "vkey={vkey:#x} ctrl={ctrl} shift={shift} tree={tree_focused}: {why}"
            );
        }
    }

    /// 履歴の戻る / 進む（#1037）。`Alt+←` / `Alt+→` はリスト / ツリーどちらのフォーカスでも
    /// 同じコマンドへ解決され、`Alt` の無い `←` / `→` はコントロール既定のまま未束縛。
    /// `Alt`+コマンドキーもフォールバックで素のコマンドへ化けない。
    #[test]
    fn alt_arrows_resolve_to_history_commands() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
        for tree_focused in [false, true] {
            assert_eq!(
                resolve_with_alt(VK_LEFT.0, tree_focused),
                Some(menu::IDM_NAV_BACK)
            );
            assert_eq!(
                resolve_with_alt(VK_RIGHT.0, tree_focused),
                Some(menu::IDM_NAV_FORWARD)
            );
            assert_eq!(resolve(VK_LEFT.0, false, false, tree_focused), None);
            assert_eq!(resolve(VK_RIGHT.0, false, false, tree_focused), None);
            // 履歴の一覧ポップアップ（#1389）。`Alt+↓` も同じ完全一致レーン。
            assert_eq!(
                resolve_with_alt(VK_DOWN.0, tree_focused),
                Some(menu::IDM_NAV_HISTORY_LIST)
            );
            assert_eq!(resolve(VK_DOWN.0, false, false, tree_focused), None);
            // Alt+K がメニューバーのニーモニックを奪わない（K = 新規フォルダーへ化けない）。
            assert_eq!(resolve_with_alt(KEY_K, tree_focused), None);
        }
    }

    /// タブ一覧ポップアップ（#1392）。`Ctrl+↓` はリスト / ツリーどちらのフォーカスでも同じ
    /// コマンドへ解決され、単押しの `↓` は未束縛のまま。`Ctrl+Shift+↓` は `command_for` の
    /// Shift フォールバック（他の `Ctrl` 専用束縛と同じ規則）で同じコマンドへ落ちる——実際に
    /// 消費されないのは per-control 側の完全一致レーン（素通し集合はフォールバックを許さない、
    /// `pass_through_keys_are_stolen_only_on_an_exact_default_binding`）が手前で止めるため。
    #[test]
    fn ctrl_down_resolves_to_the_tab_list() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;
        for tree_focused in [false, true] {
            assert_eq!(
                resolve(VK_DOWN.0, true, false, tree_focused),
                Some(menu::IDM_TAB_LIST)
            );
            assert_eq!(resolve(VK_DOWN.0, false, false, tree_focused), None);
            assert_eq!(
                resolve(VK_DOWN.0, true, true, tree_focused),
                Some(menu::IDM_TAB_LIST)
            );
        }
    }

    /// フォーカス文脈 → scope の対応（表の前提）。
    #[test]
    fn focus_selects_the_binding_scope() {
        let ctx = |tree| KeyEventContext {
            vkey: KEY_K,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: false,
            is_tree_focused: tree,
            in_view_focus: false,
        };
        assert_eq!(ctx(true).scope(), binding::Scope::Tree);
        assert_eq!(
            ctx(false).scope(),
            binding::Scope::List,
            "ツリー以外のフォーカスはリスト扱い"
        );
    }

    // ===== 二段ストロークの 2 打目（#1351）=====

    fn plain(key: u16) -> binding::Chord {
        binding::Chord {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    /// `"X K" = "new-folder"` を割り当てた実効表。
    fn table_with_x_k() -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "X K".to_string(),
                    KeybindingEntry::Command("new-folder".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        binding::merge::build_effective(&config).table
    }

    fn pending_x() -> PendingPrefix {
        PendingPrefix {
            chord: plain(KEY_X),
            scope: binding::Scope::List,
        }
    }

    /// 割り当てた 2 打目は実行、`Esc` は取消、それ以外は「未定義」。
    ///
    /// 未定義を `Cancel` と区別するのは知らせるため。**単打として流し直す分岐は無い**ことを、
    /// 単打なら既定束縛のあるキー（`N` = 新規ファイル）で確かめる——空きキーで確かめると、
    /// 流し直しても何も起きないので区別が付かない。
    #[test]
    fn pending_outcome_runs_cancels_or_reports() {
        let table = table_with_x_k();
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_K)),
            PendingOutcome::Run(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            pending_outcome(
                &table,
                pending_x(),
                plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0)
            ),
            PendingOutcome::Cancel
        );
        // `N`（新規ファイル）は単打なら既定で束縛がある。2 打目としては未定義。
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_N)),
            PendingOutcome::Undefined
        );
    }

    /// 修飾付きの `Esc` も取消（`Shift+Esc` 等で二段を抜けられないと、未定義のトーストを
    /// 出すことになる）。
    #[test]
    fn escape_with_modifiers_still_cancels() {
        let table = table_with_x_k();
        let shift_esc = binding::Chord {
            shift: true,
            ..plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0)
        };
        assert_eq!(
            pending_outcome(&table, pending_x(), shift_esc),
            PendingOutcome::Cancel
        );
    }

    /// 2 打目は待ちに入ったときの scope で引く（ツリーで始めた二段をリストの表で解決しない）。
    #[test]
    fn pending_outcome_uses_the_scope_of_the_first_stroke() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "tree".to_string(),
                    KeybindingEntry::Section(
                        [("X K".to_string(), "refresh".to_string())]
                            .into_iter()
                            .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = binding::merge::build_effective(&config).table;
        let tree = PendingPrefix {
            scope: binding::Scope::Tree,
            ..pending_x()
        };
        assert_eq!(
            pending_outcome(&table, tree, plain(KEY_K)),
            PendingOutcome::Run(menu::IDM_VIEW_REFRESH)
        );
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_K)),
            PendingOutcome::Undefined
        );
    }
}
