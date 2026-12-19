//! The home view (#681). A card-style home screen shown at `home://`.
//!
//! A screen corresponding to Explorer's "Home" / Files' "Home". It lines up the drives (with
//! capacity bars), pinned items and recent files as cards, and **a single click navigates to
//! that place**.
//!
//! # Why a window separate from the list view
//!
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) is built on the premise that
//! "rows / cells of the same shape line up uniformly", and its selection, drag and drop, inline
//! editing, UIA and column headers are all organized around that. The home is a collection of
//! **cards of differing dimensions** with section headings between them, and it supports no
//! selection, dragging or renaming. Adding a mode to the existing view would put home-specific
//! branches into all of its routes. So, following the policy of Issue #681, it is made
//! independent as a **self-drawn child window** in the same style as the command bar (#677), the
//! breadcrumb (#676) and the DriveBar (#832), and is shown by swapping it with the list view
//! inside the pane.
//!
//! # Supplying the contents
//!
//! The display contents ([`HomeContent`]) are **built on a background thread by the caller and
//! handed over**. Drive enumeration, resolving the display names of pins, resolving the `.lnk`
//! files of Recent, resolving icons and obtaining capacities can all block on a disconnected
//! drive or a network share (`Path::exists()` was measured waiting up to 47 seconds on SMB,
//! #1198). This view only draws what it receives and never touches the file system itself.
//!
//! # Notification to the parent
//!
//! When a card is activated, it sends [`HVN_ITEM_ACTIVATED`] with `WM_NOTIFY`. The parent takes
//! over the destination with [`HomeView::take_activated`] and passes it to the normal navigation
//! route.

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

/// The window class name.
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerHomeView");

/// The `SetTimer` ID that advances the hover fade (#682). The only timer this view sets.
const HOVER_FADE_TIMER_ID: usize = 1;

/// A card was activated (click / Enter / Space). The parent takes over the destination from the
/// notification source with [`HomeView::take_activated`] and passes it to navigation.
///
/// The value uses a band that does not collide with the `ILVN_*` (in the `0x1B00` range) of
/// [`ItemListView`](crate::presentation::itemviews::item_list_view).
pub const HVN_ITEM_ACTIVATED: u32 = 0x1C00;
/// This view gained keyboard focus. The parent switches the active pane (the same role as
/// `ILVN_GOT_FOCUS`).
pub const HVN_GOT_FOCUS: u32 = 0x1C01;

/// One activated card (the return of [`HomeView::take_activated`]).
///
/// `is_file` is carried because the way to open is **a separate entry point for folders and
/// files** (the former is navigation inside the pane, the latter is the shell / cloud execution
/// route). If the caller were made to infer the kind from the path, it would always miss for a
/// path without an extension, such as a cloud pin (`gdrive://<id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivatedCard {
    /// The destination (the absolute path of the real entity for local, the canonical URL string
    /// for cloud).
    pub target: PathBuf,
    /// The display name. The file execution route uses it for extension detection.
    pub name: String,
    /// Whether it is a recent file (= a file).
    pub is_file: bool,
}

/// The child window of the home screen.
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

    /// Puts the name for assistive technology (#802). Exposing per card is left for later (as
    /// with the self-drawn bars of #1222).
    ///
    /// **Both creation and the locale switch (#1667) go through here.**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(handle, &crate::fl!("tree-home"));
    }

    /// Puts the name for assistive technology (#802) again with the current locale (#1667).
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
                // The whole surface is painted in WM_PAINT, so there is no background brush (and
                // `WM_ERASEBKGND` is swallowed too).
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // Ignore the already-registered error

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // Hidden at creation. Swapped in for the list view only when `home://` is shown.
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
                    // If no focus card is set, point at the first one (so it can be started with
                    // the keyboard alone).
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

    /// Records the activated card in the state and then notifies the parent.
    ///
    /// The window procedure can touch only the `&HomeViewState` in `GWLP_USERDATA`, and cannot
    /// reach the `HomeView` itself (`&self`). So, in the same form as `take_pending_*` of
    /// `ItemListView`, it is placed in the state, and the parent that received the notification
    /// takes it over with [`Self::take_activated_target`].
    unsafe fn notify_activation(window: HWND, state: &HomeViewState, card_index: usize) {
        state.pending_activation.set(Some(card_index));
        unsafe { Self::notify_parent(window, HVN_ITEM_ACTIVATED) };
    }

    /// Sends `WM_NOTIFY` to the parent.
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

    /// The window handle.
    pub fn handle(&self) -> HWND {
        self.handle
    }

    /// Replaces the display contents. Rebuilds the layout.
    ///
    /// **If the cards laid out are the same, the scroll position and the focus are kept.** The
    /// contents are collected in two stages (the cards first, the capacities afterward, #681),
    /// so if it returned to the top on every second delivery, the screen the user had started
    /// reading would be rewound by itself a few seconds later. When the arrangement of the cards
    /// changes (a different load, a drive hot plug), a px position has no meaning, so it returns
    /// to the top.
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

    /// Takes out the most recently activated card (it can be taken only once).
    /// Called by the parent that received `HVN_ITEM_ACTIVATED`.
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

    /// Applies the colors, DPI and fonts (called on a theme switch or DPI change).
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
        // The dimensions changed, so recompute starting from the wrapping.
        self.state.relayout();
        event_handler::update_scrollbar(self.handle, &self.state);
        self.invalidate();
    }

    /// Sets the dimming amount of the inactive pane (#1429). `alpha` is the opacity of the
    /// background-color veil laid over the contents, and 0 means no dimming. Redraws only when
    /// the value changes.
    ///
    /// It is needed as a pair with the list ([`ItemListView::set_inactive_dim`]). If only the
    /// pane showing the home stayed bright, the rule "the inactive side gets darker" would break
    /// depending on the contents.
    ///
    /// [`ItemListView::set_inactive_dim`]: crate::presentation::itemviews::item_list_view::ItemListView::set_inactive_dim
    pub fn set_inactive_dim(&self, alpha: u8) {
        if self.state.inactive_dim.get() == alpha {
            return;
        }
        self.state.inactive_dim.set(alpha);
        self.invalidate();
    }

    /// Moves keyboard focus to this view.
    ///
    /// Does nothing while hidden. `SetFocus` also goes through to hidden windows, so calling it
    /// when the home is not displayed makes **an invisible view eat the arrow keys**.
    ///
    /// What is checked is **this view's own** `WS_VISIBLE`, not `IsWindowVisible` (which walks up
    /// the ancestors). If the ancestors were included, even the initial focus setting inside
    /// `WM_CREATE`, before the main window is `ShowWindow`ed, would answer "hidden", and when
    /// starting on the home the focus would stay on the hidden list (#1472). All that we want to
    /// prevent here is the case where it has retracted itself with
    /// [`set_visible(false)`](Self::set_visible).
    pub fn set_focus(&self) {
        unsafe {
            let style = GetWindowLongW(self.handle, GWL_STYLE) as u32;
            if style & WS_VISIBLE.0 != 0 {
                let _ = SetFocus(Some(self.handle));
            }
        }
    }

    /// Switches between shown and hidden (swapping with the list view).
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// The current colors (for tests and queries from the parent).
    pub fn colors(&self) -> HomeColors {
        self.state.colors.get()
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }
}

/// A key representing the identity of the cards laid out (the sequence of destinations in
/// section order and card order).
///
/// To judge the second delivery, which differs only in capacities, as "the same arrangement", it
/// looks only at the destinations (used by [`HomeView::set_content`] to decide whether to keep
/// the scroll position).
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
        // Kill the timer of the hover fade in progress (#682).
        self.state.stop_hover(self.handle);
        unsafe {
            // The state is owned by itself as a `Box`, so detach first so that no reference
            // remains.
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
        // **The fonts are discarded here.** Since `GWLP_USERDATA` was detached above, the
        // `WM_DESTROY` that `DestroyWindow` sends cannot look up the state and slips through
        // (= `release_fonts` is not called). `HomeView` is rebuilt every time the two panes are
        // switched, so unless they are discarded, `HFONT`s pile up. It is not a double free —
        // `release_fonts` invalidates the slots it discarded.
        self.state.release_fonts();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{MoveWindow, WS_CLIPCHILDREN, WS_POPUP};

    /// A verification window whose parent has not been `ShowWindow`ed. It is **the same state as
    /// at startup (inside `WM_CREATE`)**, and this is the dividing line of the visibility check
    /// of `set_focus`.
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
        .expect("cannot create the verification window")
    }

    /// #1472: Even if the parent is not yet shown, the home view takes focus if it itself is
    /// shown.
    ///
    /// The initial focus at startup is decided inside `WM_CREATE`, and at that point the main
    /// window has not been `ShowWindow`ed yet. If the check used `IsWindowVisible` (which walks
    /// up the ancestors), this would always be false, and when starting on the home the focus
    /// would stay on the hidden list.
    #[test]
    fn takes_focus_while_visible_even_before_the_parent_is_shown() {
        let parent = hidden_parent();
        let view =
            HomeView::new(parent, 1, &Theme::new(&None)).expect("cannot create the home view");
        view.set_visible(true);

        view.set_focus();

        assert_eq!(unsafe { GetFocus() }, view.handle());
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// A notch sent in small parts scrolls as far as a whole one (#3385).
    #[test]
    fn small_wheel_rotations_add_up_to_a_notch() {
        use crate::application::home_model::{HomeCard, HomeModel, HomeSection, HomeSectionId};

        let parent = hidden_parent();
        let view =
            HomeView::new(parent, 1, &Theme::new(&None)).expect("cannot create the home view");
        unsafe {
            MoveWindow(view.handle(), 0, 0, 400, 300, false).expect("resize");
        }
        let cards = (0..100)
            .map(|i| HomeCard {
                title: i.to_string(),
                target: PathBuf::from(format!(r"C:\{i}")),
                kind: HomeCardKind::Folder,
            })
            .collect();
        view.set_content(HomeContent {
            loaded: true,
            model: HomeModel {
                sections: vec![HomeSection {
                    id: HomeSectionId::Pinned,
                    cards,
                }],
            },
            icons: vec![],
        });
        assert!(view.state.max_scroll() > 1000);
        let notch = 60 * view.state.dpi.get() as i32 / 96;
        crate::presentation::wheel::test_support::assert_small_rotations_add_up(
            view.handle(),
            notch,
            || view.state.scroll_offset.get(),
        );
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// A notch follows the Windows setting (20 px per line) up to the height of the view (#3417).
    #[test]
    fn the_wheel_follows_the_setting() {
        use crate::application::home_model::{HomeCard, HomeModel, HomeSection, HomeSectionId};
        use crate::presentation::wheel::{WHEEL_PAGESCROLL, test_support};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEWHEEL};

        let parent = hidden_parent();
        let view =
            HomeView::new(parent, 1, &Theme::new(&None)).expect("cannot create the home view");
        // A page of 150 px: more than three lines (60), less than ten (200).
        unsafe {
            MoveWindow(view.handle(), 0, 0, 400, 150, false).expect("resize");
        }
        let cards = (0..100)
            .map(|i| HomeCard {
                title: i.to_string(),
                target: PathBuf::from(format!(r"C:\{i}")),
                kind: HomeCardKind::Folder,
            })
            .collect();
        view.set_content(HomeContent {
            loaded: true,
            model: HomeModel {
                sections: vec![HomeSection {
                    id: HomeSectionId::Pinned,
                    cards,
                }],
            },
            icons: vec![],
        });
        assert!(view.state.max_scroll() > 1000);
        let dpi = view.state.dpi.get() as i32;
        let line = 20 * dpi / 96;
        let page = view.state.client_height.get();
        assert!(
            3 * line < page && page < 10 * line,
            "page {page}, line {line}"
        );
        // 3 lines are the 60 px a notch always was.
        assert_eq!(3 * line, 60 * dpi / 96);
        let send = |delta: i32| unsafe {
            SendMessageW(
                view.handle(),
                WM_MOUSEWHEEL,
                Some(WPARAM((delta as i16 as u16 as usize) << 16)),
                Some(LPARAM(0)),
            );
        };
        for lines in [0, 1, 3, 10, WHEEL_PAGESCROLL] {
            test_support::set_wheel_lines(lines);
            let expected = match lines {
                WHEEL_PAGESCROLL => page,
                _ => (lines as i32 * line).min(page),
            };
            for sign in [-1, 1] {
                view.state.scroll_offset.set(500);
                view.state.wheel_rest.set(0);
                send(sign * 120);
                assert_eq!(
                    view.state.scroll_offset.get(),
                    500 - sign * expected,
                    "{lines} lines, direction {sign}"
                );
            }
        }
        // Ctrl+wheel is outside the setting (#3417): it keeps the 60 px (at 96 DPI) of old.
        let send_ctrl = |delta: i32| unsafe {
            SendMessageW(
                view.handle(),
                WM_MOUSEWHEEL,
                Some(WPARAM(((delta as i16 as u16 as usize) << 16) | 0x0008)),
                Some(LPARAM(0)),
            );
        };
        for lines in [0, 1, 10, WHEEL_PAGESCROLL] {
            test_support::set_wheel_lines(lines);
            for sign in [-1, 1] {
                view.state.scroll_offset.set(500);
                view.state.wheel_rest.set(0);
                send_ctrl(sign * 120);
                assert_eq!(
                    view.state.scroll_offset.get(),
                    500 - sign * (60 * dpi / 96),
                    "Ctrl, {lines} lines, direction {sign}"
                );
            }
        }
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// #681: It does not take focus while retracted. `SetFocus` also goes through to hidden
    /// windows, so if this is missing, **an invisible view eats the arrow keys**.
    #[test]
    fn refuses_focus_while_hidden() {
        let parent = hidden_parent();
        let view =
            HomeView::new(parent, 1, &Theme::new(&None)).expect("cannot create the home view");
        view.set_visible(false);

        let before = unsafe { GetFocus() };
        view.set_focus();

        assert_eq!(unsafe { GetFocus() }, before);
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
