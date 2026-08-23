//! ホームビュー（#681）。`home://` で表示するカード型のホーム画面。
//!
//! Explorer の「ホーム」/ Files の「Home」に相当する画面で、ドライブ（容量バー付き）・
//! ピン留め・最近のファイルをカードで並べ、**クリック 1 回でその場所へ移動する**。
//!
//! # なぜ一覧ビューと別の窓なのか
//!
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) は「同じ形の行／セルが
//! 均一に並ぶ」前提で選択・D&D・インライン編集・UIA・列ヘッダーが組まれている。ホームは
//! セクション見出しを挟んだ**寸法の違うカード**の集まりで、選択もドラッグもリネームもしない。
//! 既存ビューへモードを足すと、その全経路にホーム専用の分岐が入る。そこで Issue #681 の方針
//! どおり、コマンドバー（#677）／パンくず（#676）／DriveBar（#832）と同じ流儀の**自前描画の
//! 子ウィンドウ**として独立させ、ペインの中で一覧ビューと入れ替えて見せる。
//!
//! # 中身の供給
//!
//! 表示内容（[`HomeContent`]）は**呼び出し側が背景スレッドで作って渡す**。ドライブ列挙・
//! ピンの表示名解決・Recent の `.lnk` 解決・アイコン解決・容量取得はいずれも切断ドライブや
//! ネットワーク共有でブロックしうる（`Path::exists()` が SMB で最大 47 秒待った実測がある,
//! #1198）。このビューは受け取った内容を描くだけで、自分からファイルシステムへは触らない。
//!
//! # 親への通知
//!
//! カードが活性化されたら [`HVN_ITEM_ACTIVATED`] を `WM_NOTIFY` で送る。親は
//! [`HomeView::take_activated`] で行き先を引き取り、通常のナビゲーション経路へ流す。

use crate::application::home_model::HomeCardKind;
use crate::presentation::theme::{HomeColors, TextStyle, Theme};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{NMHDR, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE,
    GWLP_USERDATA, GetDlgCtrlID, GetParent, GetWindowLongPtrW, GetWindowLongW, HMENU, IDC_ARROW,
    LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOW, SendMessageW, SetWindowLongPtrW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROY, WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NOTIFY, WM_PAINT,
    WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

mod event_handler;
pub mod layout;
mod renderer;
mod state;

use event_handler::KeyOutcome;
pub use state::HomeContent;
use state::HomeViewState;

/// ウィンドウクラス名。
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerHomeView");

/// hover のフェード（#682）を進める `SetTimer` の ID。このビューが張る唯一のタイマー。
const HOVER_FADE_TIMER_ID: usize = 1;

/// カードが活性化された（クリック / Enter / Space）。親は通知元から
/// [`HomeView::take_activated`] で行き先を引き取り、ナビゲーションへ流す。
///
/// 値は [`ItemListView`](crate::presentation::itemviews::item_list_view) の `ILVN_*`
/// （`0x1B00` 台）と衝突しない帯を使う。
pub const HVN_ITEM_ACTIVATED: u32 = 0x1C00;
/// このビューがキーボードフォーカスを得た。親はアクティブペインを切り替える
/// （`ILVN_GOT_FOCUS` と同じ役割）。
pub const HVN_GOT_FOCUS: u32 = 0x1C01;

/// 活性化されたカード 1 枚（[`HomeView::take_activated`] の戻り）。
///
/// `is_file` を運ぶのは、開き方が**フォルダーとファイルで別の入口**だから（前者はペイン内の
/// ナビゲーション、後者はシェル／クラウドの実行経路）。呼び出し側にパスから種別を推測させると、
/// クラウドのピン（`gdrive://<id>`）のように拡張子を持たないパスで必ず外す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivatedCard {
    /// 行き先（ローカルは実体の絶対パス、クラウドは正規 URL 文字列）。
    pub target: PathBuf,
    /// 表示名。ファイルの実行経路が拡張子判定へ使う。
    pub name: String,
    /// 最近のファイル（＝ファイル）か。
    pub is_file: bool,
}

/// ホーム画面の子ウィンドウ。
pub struct HomeView {
    handle: HWND,
    state: Box<HomeViewState>,
}

impl HomeView {
    pub fn new(parent: HWND, id: i32, theme: &Theme) -> Result<Self, windows::core::Error> {
        let handle = unsafe { Self::create_window(parent, id)? };

        let mut state = Box::new(HomeViewState::new());
        unsafe {
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut HomeViewState as isize,
            );
        }

        Self::apply_accessible_name_to(handle);

        let view = Self { handle, state };
        view.apply_theme(theme);
        Ok(view)
    }

    /// 支援技術向けの名前（#802）を載せる。カード単位の公開は後続（#1222 の自前描画バーと同様）。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(handle, &crate::fl!("tree-home"));
    }

    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    unsafe fn create_window(parent: HWND, id: i32) -> Result<HWND, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // 全面を WM_PAINT で塗るため背景ブラシは持たない（`WM_ERASEBKGND` も潰す）。
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // 生成時は非表示。`home://` を表示するときだけ一覧ビューと入れ替える。
                WINDOW_STYLE(WS_CHILD.0 | WS_CLIPSIBLINGS.0 | WS_VSCROLL.0),
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const HomeViewState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &*state_ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                WM_SIZE => event_handler::handle_size(state, window),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(state, window, lparam),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(state, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(state, window)
                }
                WM_LBUTTONDOWN => event_handler::handle_lbutton_down(state, window, lparam),
                WM_LBUTTONUP => {
                    if let Some(card) = event_handler::handle_lbutton_up(state, lparam) {
                        Self::notify_activation(window, state, card);
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => event_handler::handle_mouse_wheel(state, window, wparam),
                WM_VSCROLL => event_handler::handle_vscroll(state, window, wparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => match event_handler::handle_key_down(state, window, wparam) {
                    KeyOutcome::Activate(card) => {
                        Self::notify_activation(window, state, card);
                        LRESULT(0)
                    }
                    KeyOutcome::Handled => LRESULT(0),
                    KeyOutcome::Ignored => DefWindowProcW(window, message, wparam, lparam),
                },
                WM_SETFOCUS => {
                    state.focused.set(true);
                    // フォーカスカードが未設定なら先頭を指す（キーボードだけで触り始められる）。
                    if state.focused_card.get().is_none() && state.card_count() > 0 {
                        state.focused_card.set(Some(0));
                    }
                    Self::notify_parent(window, HVN_GOT_FOCUS);
                    event_handler::invalidate(window);
                    LRESULT(0)
                }
                WM_KILLFOCUS => {
                    state.focused.set(false);
                    event_handler::invalidate(window);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    state.release_fonts();
                    DefWindowProcW(window, message, wparam, lparam)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// 活性化されたカードを状態へ記録してから親へ通知する。
    ///
    /// ウィンドウプロシージャは `GWLP_USERDATA` の `&HomeViewState` しか触れず、`HomeView`
    /// 本体（`&self`）には届かない。そこで `ItemListView` の `take_pending_*` と同じ形で
    /// 状態へ置き、通知を受けた親が [`Self::take_activated_target`] で引き取る。
    unsafe fn notify_activation(window: HWND, state: &HomeViewState, card_index: usize) {
        state.pending_activation.set(Some(card_index));
        unsafe { Self::notify_parent(window, HVN_ITEM_ACTIVATED) };
    }

    /// 親へ `WM_NOTIFY` を送る。
    unsafe fn notify_parent(window: HWND, code: u32) {
        unsafe {
            let Ok(parent) = GetParent(window) else {
                return;
            };
            let id = GetDlgCtrlID(window);
            let mut nmhdr = NMHDR {
                hwndFrom: window,
                idFrom: id as usize,
                code,
            };
            SendMessageW(
                parent,
                WM_NOTIFY,
                Some(WPARAM(id as usize)),
                Some(LPARAM(&mut nmhdr as *mut NMHDR as isize)),
            );
        }
    }

    /// ウィンドウハンドル。
    pub fn handle(&self) -> HWND {
        self.handle
    }

    /// 表示内容を差し替える。配置を作り直す。
    ///
    /// **並んでいるカードが同じなら、スクロール位置とフォーカスは保つ。** 中身の収集は
    /// 2 段階で届く（先にカード、あとから容量, #681）ため、2 通目で毎回先頭へ戻すと、
    /// 読み始めた画面が数秒後に勝手に巻き戻る。カードの並びが変わったとき（別の読み込み・
    /// ドライブのホットプラグ）は px 位置に意味が無いので先頭へ戻す。
    pub fn set_content(&self, content: HomeContent) {
        let same_cards = targets_of(&self.state.content.borrow()) == targets_of(&content);
        *self.state.content.borrow_mut() = content;
        if !same_cards {
            self.state.scroll_offset.set(0);
            self.state.focused_card.set(None);
        }
        self.state.relayout();
        event_handler::update_scrollbar(self.handle, &self.state);
        self.invalidate();
    }

    /// 直近に活性化されたカードを取り出す（1 回だけ取れる）。
    /// `HVN_ITEM_ACTIVATED` を受けた親が呼ぶ。
    pub fn take_activated(&self) -> Option<ActivatedCard> {
        let card_index = self.state.pending_activation.take()?;
        let content = self.state.content.borrow();
        let mut seen = 0usize;
        for section in &content.model.sections {
            if card_index < seen + section.cards.len() {
                let card = &section.cards[card_index - seen];
                return Some(ActivatedCard {
                    target: card.target.clone(),
                    name: card.title.clone(),
                    is_file: matches!(card.kind, HomeCardKind::File { .. }),
                });
            }
            seen += section.cards.len();
        }
        None
    }

    /// 配色・DPI・フォントを反映する（テーマ切替・DPI 変更で呼ぶ）。
    pub fn apply_theme(&self, theme: &Theme) {
        self.state
            .colors
            .set(HomeColors::from_tokens(theme.colors()));
        self.state.dpi.set(theme.dpi());
        self.state
            .metrics
            .set(layout::HomeMetrics::scaled(|v| theme.scale(v)));
        self.state.set_fonts(
            theme.create_text_font(TextStyle::BodyStrong),
            theme.create_text_font(TextStyle::Caption),
        );
        // 寸法が変わったので折り返しから計算し直す。
        self.state.relayout();
        event_handler::update_scrollbar(self.handle, &self.state);
        self.invalidate();
    }

    /// 非アクティブペインの減光量を設定する（#1429）。`alpha` は中身の上へ被せる地色ベールの
    /// 不透明度で、0 は減光しない。値が変わったときだけ再描画する。
    ///
    /// 一覧（[`ItemListView::set_inactive_dim`]）と対で要る。ホームを表示しているペインだけ
    /// 明るいままだと、「非アクティブ側が暗くなる」という規則が中身によって崩れる。
    ///
    /// [`ItemListView::set_inactive_dim`]: crate::presentation::itemviews::item_list_view::ItemListView::set_inactive_dim
    pub fn set_inactive_dim(&self, alpha: u8) {
        if self.state.inactive_dim.get() == alpha {
            return;
        }
        self.state.inactive_dim.set(alpha);
        self.invalidate();
    }

    /// キーボードフォーカスをこのビューへ移す。
    ///
    /// 非表示のうちは何もしない。`SetFocus` は隠れたウィンドウにも通るため、ホームを
    /// 表示していないのに呼ぶと**見えないビューが矢印キーを食う**。
    ///
    /// 見るのは**このビュー自身の** `WS_VISIBLE` で、`IsWindowVisible`（祖先まで辿る）では
    /// ない。祖先を含めると、メインウィンドウが `ShowWindow` される前＝`WM_CREATE` 内の
    /// 初期フォーカス設定でも「非表示」と答えてしまい、ホームで起動したときにフォーカスが
    /// 隠れた一覧に残る（#1472）。ここで防ぎたいのは
    /// [`set_visible(false)`](Self::set_visible) で自分が引っ込んでいる場合だけである。
    pub fn set_focus(&self) {
        unsafe {
            let style = GetWindowLongW(self.handle, GWL_STYLE) as u32;
            if style & WS_VISIBLE.0 != 0 {
                let _ = SetFocus(Some(self.handle));
            }
        }
    }

    /// 表示/非表示を切り替える（一覧ビューとの入れ替え）。
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// 現在の配色（テストと親からの問い合わせ用）。
    pub fn colors(&self) -> HomeColors {
        self.state.colors.get()
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }
}

/// 並んでいるカードの同一性を表す鍵（セクション順・カード順の行き先の列）。
///
/// 容量だけが違う 2 通目の内容を「同じ並び」と判定するために、行き先だけを見る
/// （[`HomeView::set_content`] がスクロール位置を保つかの判断に使う）。
fn targets_of(content: &HomeContent) -> Vec<&std::path::Path> {
    content
        .model
        .sections
        .iter()
        .flat_map(|s| s.cards.iter())
        .map(|c| c.target.as_path())
        .collect()
}

impl Drop for HomeView {
    fn drop(&mut self) {
        // 進行中の hover フェード（#682）のタイマーを落とす。
        self.state.stop_hover(self.handle);
        unsafe {
            // 状態は `Box` で自分が持っているので、参照が残らないよう先に切り離す。
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
        // **フォントはここで捨てる。** 上で `GWLP_USERDATA` を外しているため、`DestroyWindow`
        // が送る `WM_DESTROY` は状態を引けず素通りする（＝`release_fonts` が呼ばれない）。
        // 2 ペインの切り替えのたびに `HomeView` が作り直されるので、捨てないと `HFONT` が
        // 積み上がる。二重解放にはならない — `release_fonts` は捨てたスロットを無効化する。
        self.state.release_fonts();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{WS_CLIPCHILDREN, WS_POPUP};

    /// 親を `ShowWindow` していない検証用ウィンドウ。**起動時（`WM_CREATE` 内）と同じ状態**で、
    /// ここが `set_focus` の可視判定の分かれ目になる。
    fn hidden_parent() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                windows::core::PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                500,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない")
    }

    /// #1472: 親がまだ表示されていなくても、ホームビュー自身が表示中ならフォーカスを取る。
    ///
    /// 起動時の初期フォーカスは `WM_CREATE` の中で決まり、その時点でメインウィンドウは
    /// まだ `ShowWindow` されていない。`IsWindowVisible`（祖先まで辿る）で判定していると
    /// ここが必ず偽になり、ホームで起動したときにフォーカスが隠れた一覧に残る。
    #[test]
    fn takes_focus_while_visible_even_before_the_parent_is_shown() {
        let parent = hidden_parent();
        let view = HomeView::new(parent, 1, &Theme::new(&None)).expect("ホームビューを作れない");
        view.set_visible(true);

        view.set_focus();

        assert_eq!(unsafe { GetFocus() }, view.handle());
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// #681: 引っ込んでいるあいだはフォーカスを取らない。`SetFocus` は隠れたウィンドウにも
    /// 通るので、ここが抜けると**見えないビューが矢印キーを食う**。
    #[test]
    fn refuses_focus_while_hidden() {
        let parent = hidden_parent();
        let view = HomeView::new(parent, 1, &Theme::new(&None)).expect("ホームビューを作れない");
        view.set_visible(false);

        let before = unsafe { GetFocus() };
        view.set_focus();

        assert_eq!(unsafe { GetFocus() }, before);
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
