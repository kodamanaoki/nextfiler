//! The command bar (#677). The equivalent of the Windows 11 Explorer command bar.
//!
//! Instead of lining up plain `BS_PUSHBUTTON`s, the bar itself is made a single owner-drawn
//! window. In the normal state, flat icons blended into the background; on hover / pressed, a
//! rounded backplate; commands that cannot run are grayed out; low-frequency commands go to the
//! "…" overflow menu.
//!
//! **Having no child windows** is not only for looks. Extending Mica into the header band (#822)
//! presupposes that no GDI child control covers the bar. Only the drive combo (`DriveBar`) is
//! kept as a child, to preserve its function and position.
//!
//! The substance of a command is the [`menu`](crate::presentation::components::menu) `IDM_*`, and
//! a click only sends `WM_COMMAND(IDM_*)` to the parent. It is the same route as the menu and the
//! command palette (#42), so the command bar has neither a dispatch of its own nor an ID space of
//! its own.

use crate::presentation::components::drive_bar::DriveBar;
use crate::presentation::components::specs::DriveBarOperation;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::constants::layout::{
    COMMAND_BAR_BUTTON_GAP, COMMAND_BAR_BUTTON_SIZE, COMMAND_BAR_DRIVE_WIDTH,
    COMMAND_BAR_ICON_SIZE, COMMAND_BAR_SEPARATOR_HEIGHT, COMMAND_BAR_SEPARATOR_MARGIN,
};
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::{CommandBarColors, DriveBarColors};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    GWLP_USERDATA, GetWindowLongPtrW, HICON, IDC_ARROW, LoadCursorW, RegisterClassExW,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

mod accessible;
pub mod commands;
mod event_handler;
mod renderer;
mod state;

pub use commands::CommandContext;
use commands::{CommandBarEntry, CommandBarLayout, OverflowItem};
use state::{ButtonItem, ButtonLayout, CommandBarState};

/// The window class name. The single definition source for registration, creation and the class
/// check of [`accessible`].
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerCommandBar");

/// The ID of the `SetTimer` that advances the hover fade (#682). The only timer this bar sets.
const HOVER_FADE_TIMER_ID: usize = 1;

/// In the bar's client coordinates, makes a `size`-square rectangle at the center of `rect`.
fn centered(rect: RECT, size: i32) -> RECT {
    let left = rect.left + (rect.right - rect.left - size) / 2;
    let top = rect.top + (rect.bottom - rect.top - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

pub struct Toolbar {
    handle: HWND,
    /// The main window. Used to recreate the tooltip when the configuration changes
    /// ([`Self::set_layout`]).
    parent: HWND,
    state: Box<CommandBarState>,
    /// The current effective configuration (#2604). The primary buttons have already been
    /// expanded into `state.buttons` / `state.group_breaks`, and the contents of the "…"
    /// (`overflow`) are built from here each time the menu is opened.
    layout: CommandBarLayout,
    /// The position and size last received by [`Self::resize`]. Used to lay out again when the
    /// configuration is swapped.
    bounds: Option<(i32, i32, i32, i32)>,
    drive_bar: Option<DriveBar>,
    tooltip: Option<Tooltip>,
}

/// Builds the bar's buttons and separator positions from the primary button list of the effective
/// configuration.
///
/// Availability is taken from `context`. Right after creation it is the default context (nothing
/// selected), and on swapping the configuration ([`Toolbar::set_layout`]) it is decided by the
/// context received last — so that at the moment of the swap every button does not flip into an
/// enabled / disabled state.
fn buttons_for(
    layout: &CommandBarLayout,
    context: &CommandContext,
) -> (Vec<ButtonItem>, Vec<usize>) {
    let (ids, breaks) = commands::split_primary(&layout.primary);
    let buttons = ids
        .into_iter()
        .map(|id| ButtonItem {
            id,
            enabled: commands::is_enabled(id, context),
            icon: None,
            icon_disabled: None,
        })
        .collect();
    (buttons, breaks)
}

/// Whether the "…" can be pressed. In a configuration with no command to put on it
/// (`[command_bar] overflow = []`, #2604), pressing it would only make an empty menu close
/// immediately, so it is disabled (grayed out, and unavailable in speech too). Its place itself
/// is kept — the bar's layout is built on the premise "the primary buttons + the '…'"
/// (`overflow_index`).
fn overflow_enabled(layout: &CommandBarLayout) -> bool {
    layout
        .overflow
        .iter()
        .any(|e| matches!(e, CommandBarEntry::Command(_)))
}

impl Toolbar {
    pub fn new(parent: HWND, drive_bar_id: i32) -> Result<Self, windows::core::Error> {
        let handle = unsafe { Self::create_window(parent)? };
        Self::apply_accessible_name_to(handle);

        // At startup `main` creates the window after finishing `binding::init_from_config`, so what
        // is obtained here is the effective configuration reflecting `[command_bar]`.
        let layout = crate::presentation::keyboard::binding::command_bar();
        let (mut buttons, group_breaks) = buttons_for(&layout, &CommandContext::default());
        // Disabled until availability arrives. It does less harm for them to be unpressable than
        // pressable.
        for b in &mut buttons {
            b.enabled = false;
        }
        let colors = CommandBarColors::default();
        let mut state = Box::new(CommandBarState {
            buttons,
            group_breaks,
            overflow: ButtonItem {
                id: 0,
                enabled: overflow_enabled(&layout),
                icon: None,
                icon_disabled: None,
            },
            layouts: Vec::new(),
            primary_shown: 0,
            separators: Vec::new(),
            hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
            pressed: None,
            focused: None,
            tracking_mouse: false,
            context: CommandContext::default(),
            colors,
            dpi: 96,
            mica_active: false,
            last_a11y: Default::default(),
        });

        unsafe {
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut CommandBarState as isize,
            );
        }

        let drive_bar = DriveBar::new(parent, drive_bar_id).ok();
        // The tools are the primary buttons + one for the "…".
        let tooltip = Tooltip::new(parent, handle, state.buttons.len() + 1);

        let mut slf = Self {
            handle,
            parent,
            state,
            layout,
            bounds: None,
            drive_bar,
            tooltip,
        };
        // A provisional drawing before the theme is settled. After it is settled, apply_theme
        // replaces it with the correct color and DPI.
        slf.rebuild_icons();
        slf.refresh_tooltips();
        Ok(slf)
    }

    unsafe fn create_window(parent: HWND) -> Result<HWND, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // The whole surface is painted in WM_PAINT, so there is no background brush.
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // an already-registered error is ignored

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPSIBLINGS: the drive combo is a **sibling** window (a child of the parent)
                // that covers the bar, so without this the bar's WM_PAINT paints over the combo
                // and flickers.
                WINDOW_STYLE(
                    WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_CLIPCHILDREN.0
                        | WS_CLIPSIBLINGS.0
                        | WS_TABSTOP.0,
                ),
                0,
                0,
                100,
                40,
                Some(parent),
                None,
                Some(h_instance.into()),
                None,
            )
        }
    }

    /// The window procedure itself.
    ///
    /// The message handling itself is done by [`Self::dispatch`], and here, after it, the WinEvent
    /// to assistive technology is emitted (#1222). Rather than making the side that changes things
    /// remember to notify, the current value is derived after every message and compared with the
    /// previous one (the same shape as the list view of #802).
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // A query from assistive technology (#1222). Only `OBJID_CLIENT` exposes the buttons;
            // the window frame is left to the default standard object. It is placed before the
            // `state_ptr` check so that it can answer even when there is no state yet.
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut CommandBarState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, &*state_ptr),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(
                    &mut *state_ptr,
                    window,
                    message,
                    wparam,
                    lparam,
                ),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(&mut *state_ptr, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::handle_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => {
                    event_handler::handle_key_down(&mut *state_ptr, window, message, wparam, lparam)
                }
                WM_SETFOCUS => event_handler::handle_set_focus(&mut *state_ptr, window),
                WM_KILLFOCUS => event_handler::handle_kill_focus(&mut *state_ptr, window),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn get_drive_bar(&self) -> Option<&DriveBar> {
        self.drive_bar.as_ref()
    }

    /// Sets the name for assistive technology (#802) on the bar. The buttons are owner-drawn and
    /// have no child windows, so exposing the individual buttons is for a follow-up Issue. For now
    /// the bar itself is given a name.
    ///
    /// **Both creation and the locale switch (#1667) go through here.** It is also called midway
    /// through creation (before `Self` is assembled), so it is an associated function that takes
    /// an HWND rather than `&self`.
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-command-bar"),
        );
    }

    fn scale(&self, px: i32) -> i32 {
        px * self.state.dpi as i32 / 96
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// Redraws the glyphs of all buttons in the current theme color and DPI. Two colors are kept,
    /// for the enabled and disabled states.
    fn rebuild_icons(&mut self) {
        let icon_px = self.scale(COMMAND_BAR_ICON_SIZE);
        let (normal, disabled) = (self.state.colors.icon, self.state.colors.icon_disabled);

        for item in self.state.buttons.iter_mut() {
            // The glyph is looked up from the registry. `[command_bar]` (#2604) can also place a
            // command that has no glyph, so if there is none, a stand-in glyph (the terminal for a
            // user-defined command). Falling back to the "…" would make that button
            // indistinguishable from the "…".
            let g = commands::glyph_for(item.id);
            replace_icon(&mut item.icon, g, icon_px, normal);
            replace_icon(&mut item.icon_disabled, g, icon_px, disabled);
        }
        replace_icon(&mut self.state.overflow.icon, glyph::MORE, icon_px, normal);
        replace_icon(
            &mut self.state.overflow.icon_disabled,
            glyph::MORE,
            icon_px,
            disabled,
        );
    }

    /// Reflects the colors, DPI and font. Called from both a DPI change and a theme switch.
    ///
    /// `drive_colors` is a separate color set for DriveBar (#832). DriveBar is drawn as an opaque
    /// island on the Mica band, so its colors are derived differently from the command bar itself
    /// (blended into the background). `menu_style` is the look of DriveBar's dropdown (an
    /// own-drawn popup, #853), passed to DriveBar as it is.
    pub fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: crate::presentation::components::popup_menu::MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.state.colors = colors;
        self.state.dpi = dpi;
        self.rebuild_icons();
        if let Some(db) = &self.drive_bar {
            db.apply_theme(drive_colors, menu_style, dpi, font);
        }
        // A language switch also changes the tooltip text, so they are re-set together here. A
        // change of key bindings (#2372) also reaches the notation through this re-set — it
        // depends on the order in which `SettingsChanged` rebuilds the effective binding table and
        // only then comes here via `apply_theme_all`.
        self.refresh_tooltips();
        self.invalidate();
    }

    /// Updates whether the commands can run. Does not repaint if nothing changed.
    pub fn set_command_context(&mut self, context: CommandContext) {
        if self.state.context == context {
            return;
        }
        self.state.context = context;
        for item in &mut self.state.buttons {
            item.enabled = commands::is_enabled(item.id, &context);
        }
        // Do not leave hover / pressed / focus on a button that became disabled (a button where
        // pressing does nothing would keep a focus frame).
        if self
            .state
            .hover
            .target()
            .is_some_and(|i| !self.state.enabled_at(i))
        {
            self.state
                .hover
                .set_target(self.handle, None, self.state.colors.high_contrast);
        }
        self.state.pressed = self.state.pressed.filter(|&i| self.state.enabled_at(i));
        self.state.focused = self.state.focused.filter(|&i| self.state.enabled_at(i));

        self.invalidate();
    }

    /// Returns, in order, the rows to put on the "…" with availability in the current context
    /// (including separators, #2604). Building the menu (the i18n text) is done by the parent, so
    /// only the id and availability are handed over.
    pub fn overflow_items(&self) -> Vec<OverflowItem> {
        self.layout
            .overflow
            .iter()
            .map(|e| match *e {
                CommandBarEntry::Command(id) => OverflowItem::Command {
                    id,
                    enabled: commands::is_enabled(id, &self.state.context),
                },
                CommandBarEntry::Separator => OverflowItem::Separator,
            })
            .collect()
    }

    /// Swaps the effective configuration (#2604). Does nothing for the same configuration.
    ///
    /// Call it **after** `binding::reload_from_config` on a settings change (`SettingsChanged`).
    /// The id of a user-defined command is a slot per version of the effective table, so unless
    /// the configuration is of the same version as the table, a pressed button would resolve to a
    /// different command.
    ///
    /// Every index of the primary buttons points at something else in the new order, so hover,
    /// pressed and focus are dropped. The tooltip is built so that the number of tools is decided
    /// at creation ([`Tooltip::new`]), so it is recreated.
    pub fn set_layout(&mut self, layout: CommandBarLayout) {
        if self.layout == layout {
            return;
        }
        let (buttons, group_breaks) = buttons_for(&layout, &self.state.context);
        self.state.overflow.enabled = overflow_enabled(&layout);
        self.layout = layout;
        self.state
            .hover
            .set_target(self.handle, None, self.state.colors.high_contrast);
        for mut old in self.state.replace_buttons(buttons, group_breaks) {
            replace_icon_none(&mut old.icon);
            replace_icon_none(&mut old.icon_disabled);
        }

        self.tooltip = None;
        self.tooltip = Tooltip::new(self.parent, self.handle, self.state.buttons.len() + 1);
        self.rebuild_icons();
        match self.bounds {
            // If the position is already decided, lay out again (`resize` re-sets the tooltip
            // rectangles too).
            Some((x, y, width, height)) => self.resize(x, y, width, height),
            None => {
                self.refresh_tooltips();
                self.invalidate();
            }
        }
    }

    pub fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.bounds = Some((x, y, width, height));
        let btn = self.scale(COMMAND_BAR_BUTTON_SIZE).min(height);
        let gap = self.scale(COMMAND_BAR_BUTTON_GAP);
        let icon_px = self.scale(COMMAND_BAR_ICON_SIZE);
        let drive_width = self.scale(COMMAND_BAR_DRIVE_WIDTH);

        // The bar itself occupies the whole band (it is painted in the same color as the parent's
        // background, so it may own the margins too).
        unsafe {
            let _ = SetWindowPos(self.handle, None, x, y, width, height, SWP_NOZORDER);
        }

        // Only DriveBar (#832) stays a child window. It is placed outside the bar (in the parent's
        // coordinate system). The island's height matches the buttons, and it is vertically
        // centered in the band. The dropdown is a separate window (an own-drawn popup, #853), so
        // the window itself needs only the field height.
        if let Some(db) = &self.drive_bar {
            db.resize(x, y + (height - btn) / 2, drive_width, btn);
        }

        self.recompute_layout(drive_width + gap, width, height, btn, gap, icon_px);
        self.refresh_tooltips();
        self.invalidate();
    }

    /// Computes the placement of the buttons and separators. Built in the bar's client coordinates.
    ///
    /// By default the order is `[right of the drive combo] navigation group | file-operation
    /// group… | "…"`. The group boundaries are the separators of the effective configuration
    /// (`state.group_breaks`, #1038 / #2604). If there is no width to place the separator and the
    /// "…", only as many buttons as fit are laid out (dropping them is preferred to drawing them
    /// overflowing).
    fn recompute_layout(
        &mut self,
        start_x: i32,
        width: i32,
        height: i32,
        btn: i32,
        gap: i32,
        icon_px: i32,
    ) {
        self.state.layouts.clear();
        self.state.separators.clear();
        self.state.primary_shown = 0;

        let top = (height - btn) / 2;
        let sep_margin = self.scale(COMMAND_BAR_SEPARATOR_MARGIN);
        let sep_height = self.scale(COMMAND_BAR_SEPARATOR_HEIGHT);
        // Reserve the width first so that "separator + '…'" can always be placed to the right of
        // the primary buttons.
        let reserved = sep_margin * 2 + 1 + btn;

        // A 1px separator starting at `left`. Its height is shorter than the buttons so that it
        // blends into the bar.
        let sep_rect = |left: i32| RECT {
            left,
            top: top + (btn - sep_height) / 2,
            right: left + 1,
            bottom: top + (btn - sep_height) / 2 + sep_height,
        };

        let mut cursor = start_x;
        let push = |state: &mut CommandBarState, left: i32| {
            let rect = RECT {
                left,
                top,
                right: left + btn,
                bottom: top + btn,
            };
            state.layouts.push(ButtonLayout {
                rect,
                icon_rect: centered(rect, icon_px),
            });
        };

        for i in 0..self.state.buttons.len() {
            // At a group boundary (#1038), the spacing between buttons is replaced by "margin +
            // separator + margin".
            let group_break = i > 0 && self.state.group_breaks.contains(&i);
            let (sep_x, left) = if group_break {
                let x = cursor - gap + sep_margin;
                (Some(x), x + 1 + sep_margin)
            } else {
                (None, cursor)
            };
            // If the width is short, drop it together with its separator (to prevent a separator
            // with no button from dangling).
            if left + btn + reserved > width {
                break;
            }
            if let Some(x) = sep_x {
                self.state.separators.push(sep_rect(x));
            }
            push(&mut self.state, left);
            cursor = left + btn + gap;
        }
        self.state.primary_shown = self.state.layouts.len();

        // In a configuration that places no primary button at all (`[command_bar] primary = []`,
        // #2604), no separator is drawn and only the "…" is placed at the start. There is no group
        // on its left, so a separator would dangle.
        if self.state.buttons.is_empty() {
            if start_x + btn <= width {
                push(&mut self.state, start_x);
            }
            return;
        }

        // If it is so narrow that not even one primary button fits, the "…" is not placed either
        // (the separators are empty at this point, too).
        if self.state.layouts.is_empty() {
            return;
        }

        let sep_x = cursor - gap + sep_margin;
        self.state.separators.push(sep_rect(sep_x));

        push(&mut self.state, sep_x + 1 + sep_margin);
    }

    /// Matches the tooltips' hit rectangles and text to the current layout.
    ///
    /// The tools are bound to the bar itself (the `hwnd` of `TTF_SUBCLASS`), so the rectangles are
    /// passed in the **bar's client coordinates**. They must not be converted to the parent's
    /// coordinates.
    ///
    /// The tool of a button dropped for lack of width gets an empty rectangle so that it cannot be
    /// hit (if the previous rectangle remained, the tooltip of a button that is not there would
    /// appear).
    fn refresh_tooltips(&mut self) {
        let Some(tooltip) = &mut self.tooltip else {
            return;
        };
        let shown = self.state.primary_shown;
        let primary_count = self.state.buttons.len();
        // Tools are registered for "all primary buttons + the '…'". Assign them in order to the
        // ones being shown.
        for i in 0..primary_count + 1 {
            // The "…" tool is fixed at the end of the registration order, and its placement is
            // taken from the current end.
            let (layout_index, is_overflow) = if i == primary_count {
                (shown, true)
            } else {
                (i, false)
            };
            let rect = self
                .state
                .layouts
                .get(layout_index)
                .filter(|_| is_overflow || i < shown)
                .map(|l| l.rect)
                .unwrap_or_default();
            let text = tooltip_text(&self.state.buttons, i);
            tooltip.set_tool(i, rect, &text);
        }
    }
}

/// The tooltip text of the button `index` (the "…" if `buttons.len()`). A command that has a
/// shortcut gets it appended.
///
/// The display name is [`commands::label`] (built-in ones from the registry, user-defined
/// commands by alias).
fn tooltip_text(buttons: &[ButtonItem], index: usize) -> String {
    if index == buttons.len() {
        return crate::fl!("cmd-overflow");
    }
    let Some(id) = buttons.get(index).map(|b| b.id) else {
        return String::new();
    };
    let name = commands::label(id);
    if name.is_empty() {
        return name;
    }
    match crate::presentation::command_registry::shortcut_label(id) {
        Some(keys) => format!("{name} ({keys})"),
        None => name,
    }
}

/// Destroys the icon in `slot` and empties it.
fn replace_icon_none(slot: &mut Option<HICON>) {
    if let Some(old) = slot.take() {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
}

/// Redraws the icon in `slot`. The old icon is destroyed.
fn replace_icon(
    slot: &mut Option<HICON>,
    codepoint: u16,
    size: i32,
    color: windows::Win32::Foundation::COLORREF,
) {
    replace_icon_none(slot);
    *slot = glyph_icon::render_hicon(codepoint, size, color);
}

impl super::specs::ToolbarOperation for Toolbar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn get_drive_bar(&self) -> Option<&dyn super::specs::DriveBarOperation> {
        self.drive_bar
            .as_ref()
            .map(|db| db as &dyn super::specs::DriveBarOperation)
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.resize(x, y, width, height);
    }

    fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: crate::presentation::components::popup_menu::MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.apply_theme(colors, drive_colors, menu_style, dpi, font);
    }

    fn set_command_context(&mut self, context: CommandContext) {
        self.set_command_context(context);
    }

    fn overflow_items(&self) -> Vec<OverflowItem> {
        self.overflow_items()
    }

    fn set_layout(&mut self, layout: CommandBarLayout) {
        self.set_layout(layout);
    }

    fn set_mica_active(&mut self, active: bool) {
        if self.state.mica_active != active {
            self.state.mica_active = active;
            self.invalidate();
        }
        // DriveBar (#832) is on the same band too and changes how it draws its island depending on
        // Mica availability. Change detection belongs to DriveBar, so this is passed on
        // unconditionally.
        if let Some(db) = &self.drive_bar {
            db.set_mica_active(active);
        }
    }
}

impl Drop for Toolbar {
    fn drop(&mut self) {
        // Detach first so that a dangling pointer is not read after the window is destroyed.
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
        }
        // Stop the timer of the in-progress hover fade (#682). Even if a `WM_TIMER` arrives after
        // `GWLP_USERDATA` is detached, the state cannot be looked up and it merely slips through,
        // but we do not leave the timer running.
        self.state.hover.stop(self.handle);
        for item in self
            .state
            .buttons
            .iter_mut()
            .chain(std::iter::once(&mut self.state.overflow))
        {
            for slot in [&mut item.icon, &mut item.icon_disabled] {
                if let Some(icon) = slot.take() {
                    unsafe {
                        let _ = DestroyIcon(icon);
                    }
                }
            }
        }
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number of primary buttons in the default configuration.
    fn primary_len() -> usize {
        commands::split_primary(&commands::default_layout().primary)
            .0
            .len()
    }

    /// The separator positions of the default configuration (the group boundaries of #1038).
    fn default_breaks() -> Vec<usize> {
        commands::split_primary(&commands::default_layout().primary).1
    }

    /// Builds a dummy Toolbar that needs no HWND. It verifies only the layout computation.
    fn make_toolbar(dpi: u32) -> Toolbar {
        make_toolbar_with(dpi, commands::default_layout())
    }

    /// A dummy Toolbar whose configuration is `layout`. All buttons enabled.
    fn make_toolbar_with(dpi: u32, layout: CommandBarLayout) -> Toolbar {
        let (mut buttons, group_breaks) = buttons_for(&layout, &CommandContext::default());
        for b in &mut buttons {
            b.enabled = true;
        }
        Toolbar {
            handle: HWND(std::ptr::null_mut()),
            parent: HWND(std::ptr::null_mut()),
            layout,
            bounds: None,
            drive_bar: None,
            tooltip: None,
            state: Box::new(CommandBarState {
                buttons,
                group_breaks,
                overflow: ButtonItem {
                    id: 0,
                    enabled: true,
                    icon: None,
                    icon_disabled: None,
                },
                layouts: Vec::new(),
                primary_shown: 0,
                separators: Vec::new(),
                hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
                pressed: None,
                focused: None,
                tracking_mouse: false,
                context: CommandContext::default(),
                colors: CommandBarColors::default(),
                dpi,
                mica_active: false,
                last_a11y: Default::default(),
            }),
        }
    }

    /// Calls recompute_layout with the same arguments as the real layout (resize cannot be used
    /// because it touches an HWND).
    fn layout(tb: &mut Toolbar, width: i32, height: i32) {
        let btn = tb.scale(COMMAND_BAR_BUTTON_SIZE).min(height);
        let gap = tb.scale(COMMAND_BAR_BUTTON_GAP);
        let icon = tb.scale(COMMAND_BAR_ICON_SIZE);
        let start = tb.scale(COMMAND_BAR_DRIVE_WIDTH) + gap;
        tb.recompute_layout(start, width, height, btn, gap, icon);
    }

    #[test]
    fn lays_out_every_button_plus_overflow_when_wide() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);

        // All the primary buttons + the "…"
        assert_eq!(tb.state.layouts.len(), primary_len() + 1);
        // As many as the group boundaries (#1038) + the one before the "…".
        assert_eq!(tb.state.separators.len(), default_breaks().len() + 1);
        assert_eq!(tb.state.overflow_index(), primary_len());
    }

    #[test]
    fn buttons_start_right_of_the_drive_combo() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        assert_eq!(
            tb.state.layouts[0].rect.left,
            COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP
        );
    }

    #[test]
    fn buttons_are_evenly_spaced_and_square() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        for (i, w) in tb
            .state
            .layouts
            .windows(2)
            .take(primary_len() - 1)
            .enumerate()
        {
            // Only at a group boundary (#1038) does the spacing widen to "margin + separator +
            // margin".
            let expected = if default_breaks().contains(&(i + 1)) {
                COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_SEPARATOR_MARGIN * 2 + 1
            } else {
                COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_BUTTON_GAP
            };
            assert_eq!(w[1].rect.left - w[0].rect.left, expected);
        }
        for l in &tb.state.layouts {
            assert_eq!(l.rect.right - l.rect.left, COMMAND_BAR_BUTTON_SIZE);
            assert_eq!(l.rect.bottom - l.rect.top, COMMAND_BAR_BUTTON_SIZE);
        }
    }

    #[test]
    fn separator_sits_between_last_button_and_overflow() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        // The one before the "…" is always the last (right of the group boundaries).
        let sep = *tb.state.separators.last().expect("separator");
        let last_primary = tb.state.layouts[primary_len() - 1].rect;
        let overflow = tb.state.layouts[tb.state.overflow_index()].rect;

        assert!(
            sep.left >= last_primary.right,
            "separator must follow the buttons"
        );
        assert!(
            sep.right <= overflow.left,
            "separator must precede the overflow button"
        );
        assert_eq!(sep.right - sep.left, 1, "separator is a hairline");
        assert_eq!(sep.bottom - sep.top, COMMAND_BAR_SEPARATOR_HEIGHT);
    }

    /// The separator at a group boundary must sit between the button to its left and the button to
    /// its right (#1038).
    #[test]
    fn group_separator_sits_between_the_two_groups() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);

        for (n, &brk) in default_breaks().iter().enumerate() {
            let sep = tb.state.separators[n];
            let left_of = tb.state.layouts[brk - 1].rect;
            let right_of = tb.state.layouts[brk].rect;
            assert!(
                sep.left >= left_of.right,
                "separator is right of the left group"
            );
            assert!(
                sep.right <= right_of.left,
                "separator is left of the right group"
            );
            assert_eq!(sep.right - sep.left, 1, "separator is 1px");
            assert_eq!(sep.bottom - sep.top, COMMAND_BAR_SEPARATOR_HEIGHT);
        }
    }

    /// When the button at a group boundary is dropped for lack of width, its separator must not be
    /// drawn either (#1038). A separator left dangling alone would be misread as "there should be
    /// a button here".
    #[test]
    fn dropped_group_break_does_not_leave_a_dangling_separator() {
        let brk = default_breaks()[0];
        // A width where exactly up to just before the boundary (`brk` buttons) fits, and the
        // button at the boundary does not.
        let start = COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP;
        let stride = COMMAND_BAR_BUTTON_SIZE + COMMAND_BAR_BUTTON_GAP;
        let reserved = COMMAND_BAR_SEPARATOR_MARGIN * 2 + 1 + COMMAND_BAR_BUTTON_SIZE;
        // The left edge of the boundary button = the right edge of the previous button + margin +
        // separator + margin.
        let break_left = start + stride * brk as i32 - COMMAND_BAR_BUTTON_GAP
            + COMMAND_BAR_SEPARATOR_MARGIN * 2
            + 1;
        let width = break_left + COMMAND_BAR_BUTTON_SIZE + reserved - 1;

        let mut tb = make_toolbar(96);
        layout(&mut tb, width, 36);

        assert_eq!(
            tb.state.primary_shown, brk,
            "the button at the boundary is dropped"
        );
        assert_eq!(
            tb.state.separators.len(),
            1,
            "only the one before the \"…\" remains"
        );

        // With 1px more width, the boundary button and its separator appear together.
        let mut tb = make_toolbar(96);
        layout(&mut tb, width + 1, 36);
        assert_eq!(tb.state.primary_shown, brk + 1);
        assert_eq!(tb.state.separators.len(), 2);
    }

    #[test]
    fn icon_is_centered_in_the_button() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        let l = tb.state.layouts[0];
        assert_eq!(l.icon_rect.right - l.icon_rect.left, COMMAND_BAR_ICON_SIZE);
        assert_eq!(
            l.icon_rect.left - l.rect.left,
            l.rect.right - l.icon_rect.right,
            "left and right margins must match"
        );
        assert_eq!(
            l.icon_rect.top - l.rect.top,
            l.rect.bottom - l.icon_rect.bottom,
            "top and bottom margins must match"
        );
    }

    #[test]
    fn buttons_are_vertically_centered_in_the_bar() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        let l = tb.state.layouts[0];
        assert_eq!(l.rect.top, (36 - COMMAND_BAR_BUTTON_SIZE) / 2);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let mut tb96 = make_toolbar(96);
        layout(&mut tb96, 1600, 36);
        let mut tb192 = make_toolbar(192);
        layout(&mut tb192, 1600, 72);

        assert_eq!(tb192.state.layouts.len(), tb96.state.layouts.len());
        assert_eq!(
            tb192.state.layouts[0].rect.left,
            tb96.state.layouts[0].rect.left * 2,
            "200% DPI doubles the offsets"
        );
        assert_eq!(
            tb192.state.layouts[0].rect.right - tb192.state.layouts[0].rect.left,
            (tb96.state.layouts[0].rect.right - tb96.state.layouts[0].rect.left) * 2
        );
    }

    #[test]
    fn narrow_bar_drops_buttons_but_keeps_the_overflow() {
        let mut tb = make_toolbar(96);
        // A width where the drive combo + 2 buttons + a separator + the "…" just barely fit.
        layout(&mut tb, COMMAND_BAR_DRIVE_WIDTH + 130, 36);

        let count = tb.state.layouts.len();
        assert!(count >= 2, "at least one button and the overflow fit");
        assert!(count < primary_len() + 1, "not everything fits");
        // The "…" always remains last and does not overflow outside the bar.
        assert!(!tb.state.separators.is_empty());
        assert!(tb.state.layouts[count - 1].rect.right <= COMMAND_BAR_DRIVE_WIDTH + 130);
    }

    #[test]
    fn overflow_index_follows_the_buttons_actually_shown() {
        // Even at a width where buttons were dropped, the position of the "…" must match the
        // placement laid out last. Using `buttons.len()` would shift a click on the "…" by the
        // number dropped, to a different command ("Rename").
        let mut tb = make_toolbar(96);
        layout(&mut tb, COMMAND_BAR_DRIVE_WIDTH + 130, 36);

        let overflow_index = tb.state.overflow_index();
        assert_eq!(
            overflow_index,
            tb.state.layouts.len() - 1,
            "the overflow is the last laid-out slot"
        );
        assert!(
            overflow_index < primary_len(),
            "this width must actually drop a button, or the test proves nothing"
        );
        // The item corresponding to the "…" placement must be the overflow (not a primary button).
        let button = tb.state.button_at(overflow_index).expect("overflow item");
        assert!(!tb.state.buttons.iter().any(|b| std::ptr::eq(b, button)));
    }

    #[test]
    fn overflow_index_matches_the_last_slot_when_everything_fits() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        assert_eq!(tb.state.overflow_index(), primary_len());
        assert_eq!(tb.state.overflow_index(), tb.state.layouts.len() - 1);
    }

    #[test]
    fn zero_width_lays_out_nothing() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 0, 36);
        assert!(tb.state.layouts.is_empty());
        assert!(tb.state.separators.is_empty());
    }

    #[test]
    fn button_shrinks_to_fit_a_short_bar() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 20);
        let l = tb.state.layouts[0];
        assert_eq!(
            l.rect.bottom - l.rect.top,
            20,
            "button is capped by the bar height"
        );
        assert_eq!(l.rect.top, 0);
    }

    /// The separators of `[command_bar]` (#2604) must become the bar's group boundaries as they
    /// are. If the separator positions were taken from the default constants, the separator would
    /// stay before the 3rd button even when the configuration changes.
    #[test]
    fn configured_separators_become_group_breaks() {
        use CommandBarEntry::{Command, Separator};
        let cfg = CommandBarLayout {
            primary: vec![
                Command(crate::presentation::components::menu::IDM_EDIT_COPY),
                Separator,
                Command(crate::presentation::components::menu::IDM_EDIT_MOVE),
                Command(crate::presentation::components::menu::IDM_EDIT_RENAME),
                Separator,
                Command(crate::presentation::components::menu::IDM_EDIT_DELETE),
            ],
            overflow: vec![],
        };
        let mut tb = make_toolbar_with(96, cfg);
        layout(&mut tb, 800, 36);

        assert_eq!(tb.state.buttons.len(), 4);
        assert_eq!(tb.state.layouts.len(), 4 + 1);
        // 2 group boundaries + the one before the "…".
        assert_eq!(tb.state.separators.len(), 3);
        for (n, brk) in [1usize, 3].into_iter().enumerate() {
            let sep = tb.state.separators[n];
            assert!(sep.left >= tb.state.layouts[brk - 1].rect.right);
            assert!(sep.right <= tb.state.layouts[brk].rect.left);
        }
    }

    /// Even in a configuration that places no primary button at all, the "…" alone must be laid
    /// out.
    #[test]
    fn empty_primary_still_lays_out_the_overflow() {
        let cfg = CommandBarLayout {
            primary: vec![],
            overflow: commands::default_layout().overflow,
        };
        let mut tb = make_toolbar_with(96, cfg);
        layout(&mut tb, 800, 36);
        // The rule "if not even one primary button fits, the '…' is not placed either" is not
        // applied to an empty configuration.
        assert_eq!(tb.state.layouts.len(), 1, "only the \"…\"");
        assert_eq!(tb.state.overflow_index(), 0);
        assert!(
            tb.state.separators.is_empty(),
            "no separator is drawn since there is no group on the left"
        );
        assert_eq!(
            tb.state.layouts[0].rect.left,
            COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP
        );
    }

    /// Swapping the configuration must not carry over the pressed / focus / layout attached to
    /// indices of the old order. If carried over, a button swapped while held down would fire as a
    /// different command the moment it is released.
    #[test]
    fn replacing_buttons_drops_index_based_state() {
        let mut tb = make_toolbar(96);
        layout(&mut tb, 800, 36);
        tb.state.pressed = Some(2);
        tb.state.focused = Some(4);

        let (buttons, breaks) = buttons_for(
            &CommandBarLayout {
                primary: vec![CommandBarEntry::Command(
                    crate::presentation::components::menu::IDM_EDIT_COPY,
                )],
                overflow: vec![],
            },
            &CommandContext::default(),
        );
        let old = tb.state.replace_buttons(buttons, breaks);

        assert_eq!(
            old.len(),
            primary_len(),
            "the old buttons that were removed are returned"
        );
        assert_eq!(tb.state.pressed, None);
        assert_eq!(tb.state.focused, None);
        assert!(tb.state.layouts.is_empty());
        assert!(tb.state.group_breaks.is_empty());
        assert_eq!(tb.state.buttons.len(), 1);
    }

    /// In a configuration with no command to put on the "…", the "…" must not be pressable (the
    /// same with separators alone). If it stayed pressable, an empty menu would close immediately
    /// and nothing would happen.
    #[test]
    fn overflow_is_disabled_when_nothing_would_be_listed() {
        let with = |overflow| CommandBarLayout {
            primary: vec![],
            overflow,
        };
        assert!(!overflow_enabled(&with(vec![])));
        assert!(!overflow_enabled(&with(vec![CommandBarEntry::Separator])));
        assert!(overflow_enabled(&commands::default_layout()));
    }

    /// The tooltip text must be looked up from the actual button list (not from constants in
    /// declaration order).
    #[test]
    fn tooltip_text_follows_the_configured_buttons() {
        crate::tests::i18n::init_i18n();
        let tb = make_toolbar_with(
            96,
            CommandBarLayout {
                primary: vec![CommandBarEntry::Command(
                    crate::presentation::components::menu::IDM_EDIT_DELETE,
                )],
                overflow: vec![],
            },
        );
        let name = commands::label(crate::presentation::components::menu::IDM_EDIT_DELETE);
        assert!(!name.is_empty());
        assert!(tooltip_text(&tb.state.buttons, 0).starts_with(&name));
        assert_eq!(
            tooltip_text(&tb.state.buttons, 1),
            crate::fl!("cmd-overflow")
        );
        assert_eq!(tooltip_text(&tb.state.buttons, 2), "");
    }
}
