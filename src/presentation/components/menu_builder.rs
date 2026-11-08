use windows::Win32::Foundation::COLORREF;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, HMENU, IDC_ARROW, LoadCursorW, MENU_ITEM_FLAGS,
    MENUITEMINFOW, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MIIM_BITMAP, SetCursor, SetMenuItemInfoW, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
    TrackPopupMenuEx,
};
use windows::core::PCWSTR;

use crate::presentation::components::popup_menu::{
    self, LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind,
};
use crate::presentation::glyph_icon;
use crate::presentation::theme::ColorTokens;

/// The label of one dynamically listed item (#1410 / #1919). The first 9 get a digit-key
/// accelerator.
///
/// The custom popup draws with `DT_HIDEPREFIX`, so the `&` does not appear on the screen and only
/// the number is visible, as in "`1 作業中`". **Numbers are not assigned from the 10th item
/// on** because the first keystroke of `10` cannot be told apart from `1` and would contend with
/// the first 9 (only the range decided immediately by one keystroke gets numbers).
///
/// **Escape the `&` inside the name to `&&`.** Without escaping, part of the name disappears from
/// the screen (`A&B` → `AB`), and the vanished character is intercepted as an accelerator as it
/// is. What is passed here is **a string the user wrote**, such as a tag name or the command-line
/// prefix of an external app, so an `&` can well be included.
///
/// Items on the side without numbers have no `&`, so the accelerator is the first character of the
/// name, as the default of
/// [`mnemonic`](crate::presentation::components::popup_menu::layout) says (the same as the
/// conventional submenu).
pub fn numbered_label(index: usize, name: &str) -> String {
    let escaped = name.replace('&', "&&");
    match index {
        0..=8 => format!("&{} {escaped}", index + 1),
        _ => escaped,
    }
}

/// How the icon of a menu item (#678) is drawn. The color is baked in, so it is **one color
/// regardless of the selection state of the item**.
///
/// [`from_tokens`](Self::from_tokens) is the only way to build it, and in high contrast it returns
/// `None` (= no icon is attached, #1110). With the standard `TrackPopupMenu`, the drawing state
/// of an item cannot be obtained and the OS lays the background of the selected item, so the
/// color cannot be switched here.
///
/// - Light/dark: the selected background is a light gray a few steps off the plain background
///   (measured: light `#F9F9F9`→`#F0F0F0`, dark `#2C2C2C`→`#353535`). With `text_primary` as it is
///   the ratio stays at 12–15:1, so one color suffices.
/// - High contrast: the unselected background is `COLOR_MENU` and the selected background is
///   `COLOR_HIGHLIGHT`, and the two are as far apart as they can be (measured with the Desert
///   theme: `text_primary` = `#3D3D3D` on `COLOR_HIGHLIGHT` = `#903909`). **A static single color
///   cannot satisfy either state**, so the option of showing no icon is taken (better than an
///   invisible icon). The full switching is the domain of #853 (making the popup custom).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuIconStyle {
    /// The color of the glyph.
    pub color: COLORREF,
    /// The color of the glyph on a disabled item (`MenuBuilder::add_disabled_icon_item`, #3001).
    /// The standard menu does not dim a 32bpp bitmap of a grayed item, so the dimming is baked in
    /// here, matching the gray text.
    pub disabled_color: COLORREF,
    /// The canvas dimension after DPI scaling (a standard menu icon is 16px at 96dpi).
    pub size_px: i32,
}

impl MenuIconStyle {
    /// Derives the icon style from the color tokens. `None` in high contrast.
    pub fn from_tokens(tokens: &ColorTokens, size_px: i32) -> Option<Self> {
        if tokens.high_contrast {
            return None;
        }
        Some(Self {
            color: tokens.text_primary,
            disabled_color: tokens.text_disabled,
            size_px,
        })
    }
}

/// Builds a menu.
///
/// # Double bookkeeping of the `HMENU` and the item model (#853)
///
/// Each `add_*` does `AppendMenuW` to the `HMENU` as before, and at the same time pushes the same
/// content into [`items`](Self::items) as a [`PopupItem`]. The popup display
/// ([`show_popup`](Self::show_popup)) shows the model with custom drawing if
/// [`with_style`](Self::with_style) was given, and otherwise passes the `HMENU` to
/// `TrackPopupMenu`.
///
/// The `HMENU` is kept because **the shell's `IContextMenu` fills items directly into the `HMENU`**
/// (#797) and because the menu bar ([`new_menubar`](Self::new_menubar)) passes the `HMENU` itself
/// to the OS. Neither can be replaced by the model.
pub struct MenuBuilder {
    pub h_menu: HMENU,
    /// The HBITMAPs for icons attached to items (#678). The OS references them only while the menu
    /// is displayed, so they are released by [`Drop`] after `TrackPopupMenu` returns (= after the
    /// menu has closed). Only for synchronously displayed popups. Do not use it for a persistent
    /// menu (the menu bar).
    icons: Vec<HBITMAP>,
    /// The common style of icon items. Set once with [`with_icon_style`](Self::with_icon_style).
    /// If `None` (unset, or high contrast), [`add_icon_item`](Self::add_icon_item) falls back to a
    /// plain item.
    icon_style: Option<MenuIconStyle>,
    /// The item model for the custom popup (#853). It has the same order and the same ids as the
    /// `HMENU`.
    items: Vec<PopupItem>,
    /// The colors and DPI of the custom popup. With `None`, the standard menu is displayed.
    style: Option<MenuPopupStyle>,
    /// Whether the OS filled the content into the `HMENU`
    /// ([`mark_os_populated`](Self::mark_os_populated)).
    os_populated: bool,
    /// The supplier of the content of lazy submenus (#1359)
    /// ([`with_lazy_source`](Self::with_lazy_source)).
    lazy_source: Option<std::rc::Rc<dyn LazySubmenuSource>>,
    /// The screen rectangle that the popup must not cover ([`with_exclude`](Self::with_exclude),
    /// #2558).
    exclude: Option<RECT>,
}

impl MenuBuilder {
    pub fn new_popup() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreatePopupMenu()? };
        Ok(Self::wrap(h_menu))
    }

    pub fn new_menubar() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreateMenu()? };
        Ok(Self::wrap(h_menu))
    }

    fn wrap(h_menu: HMENU) -> Self {
        Self {
            h_menu,
            icons: Vec::new(),
            icon_style: None,
            items: Vec::new(),
            style: None,
            os_populated: false,
            lazy_source: None,
            exclude: None,
        }
    }

    /// Gives the theme for displaying with the custom popup (#853).
    ///
    /// If it is not set, the menu is displayed with `TrackPopupMenu` as before (the look stays the
    /// OS standard). The parent's style is used for submenus via
    /// [`add_submenu`](Self::add_submenu), so it need only be given to the parent.
    pub fn with_style(mut self, style: MenuPopupStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Gives the supplier of the content of lazy submenus
    /// ([`add_lazy_submenu`](Self::add_lazy_submenu), #1359). Give it **only to the root builder**
    /// ([`show_popup`](Self::show_popup) uses the root's; that of a child inserted with
    /// [`add_submenu`](Self::add_submenu) is not carried over).
    pub fn with_lazy_source(mut self, source: std::rc::Rc<dyn LazySubmenuSource>) -> Self {
        self.lazy_source = Some(source);
        self
    }

    /// Gives the screen rectangle that the popup must not cover (#2558; equivalent to
    /// `TPMPARAMS.rcExclude`).
    ///
    /// A dropdown that opens at the bottom edge of the pressed control passes the screen rectangle
    /// of that control. When it does not fit below and flips upward, it appears above the top edge
    /// of this rectangle instead of the anchor. If it is not passed, the popup overlaps the
    /// control, and on a route that opens on a press, the release of the opening press executes an
    /// item. A menu that opens at the cursor position does not give it.
    pub fn with_exclude(mut self, rect: RECT) -> Self {
        self.exclude = Some(rect);
        self
    }

    /// Marks that the content of this menu was **filled directly into the `HMENU` by the OS** (the
    /// shell menu of #797).
    ///
    /// It has no item model, so it cannot be shown with custom drawing. When inserted into a
    /// parent with [`add_submenu`](Self::add_submenu), only that submenu is opened through
    /// `TrackPopupMenu`.
    pub fn mark_os_populated(mut self) -> Self {
        self.os_populated = true;
        self
    }

    /// Pushes one item into the model. Always call it paired with the addition to the `HMENU`.
    fn push(&mut self, label: &str, glyph: Option<u16>, enabled: bool, checked: bool, id: usize) {
        self.items.push(PopupItem {
            label: label.to_string(),
            glyph,
            enabled,
            checked,
            kind: PopupItemKind::Command { id },
        });
    }

    /// Sets the common style of icon items (#678). From then on,
    /// [`add_icon_item`](Self::add_icon_item) turns the glyph into a bitmap with this color and
    /// dimension.
    ///
    /// Passing `None` (high contrast, #1110) attaches no icon, and the item becomes a plain item
    /// with none of its text, ID or behavior changed.
    pub fn with_icon_style(mut self, style: Option<MenuIconStyle>) -> Self {
        self.icon_style = style;
        self
    }

    pub fn add_item(mut self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.push(text, None, true, false, id);
        self
    }

    /// Adds a menu item that shows an icon of a Fluent glyph (#672) at the left edge (#678).
    /// When [`with_icon_style`](Self::with_icon_style) is `None` (unset, high contrast), or when
    /// bitmap creation fails, it falls back to the same look as a plain
    /// [`add_item`](Self::add_item) (the behavior is unchanged).
    pub fn add_icon_item(self, id: usize, text: &str, glyph: u16) -> Self {
        self.append_icon_item(id, text, glyph, true)
    }

    /// The disabled counterpart of [`add_icon_item`](Self::add_icon_item) (#3001): shown gray and
    /// not selectable, with the glyph in the disabled color. For a list whose rows keep their
    /// picture whether or not they can run right now (the command bar's "…", which mirrors the
    /// bar's buttons). High contrast falls back exactly as `add_icon_item` does.
    pub fn add_disabled_icon_item(self, id: usize, text: &str, glyph: u16) -> Self {
        self.append_icon_item(id, text, glyph, false)
    }

    fn append_icon_item(mut self, id: usize, text: &str, glyph: u16, enabled: bool) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        let mut flags = MF_STRING.0;
        if !enabled {
            flags |= MF_GRAYED.0 | MF_DISABLED.0;
        }
        // Adding the item itself does not depend on whether there is an icon (if this were put
        // into the branch below, the item would vanish in high contrast, #1110).
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(flags),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        if let Some(style) = self.icon_style
            && let Some(hbmp) = glyph_icon::render_menu_bitmap(
                glyph,
                style.size_px,
                if enabled {
                    style.color
                } else {
                    style.disabled_color
                },
            )
        {
            unsafe {
                let mii = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_BITMAP,
                    hbmpItem: hbmp,
                    ..Default::default()
                };
                // fByPosition = FALSE, so the item is specified by command ID.
                let _ = SetMenuItemInfoW(self.h_menu, id as u32, false, &mii);
            }
            self.icons.push(hbmp);
        }
        // The glyph is pushed into the model regardless of `icon_style`. The custom popup (#853)
        // can switch the color per item state, so there is no need to drop the icon even in high
        // contrast (what dropped it was the constraint of the standard menu, which can place only
        // one color, #1110).
        self.push(text, Some(glyph), enabled, false, id);
        self
    }

    /// The item model as built so far, for tests of callers that assemble a menu (#3001).
    #[cfg(test)]
    pub(crate) fn items(&self) -> &[PopupItem] {
        &self.items
    }

    /// Adds a checkable item (such as the column visibility toggle of #836). If `checked` is
    /// true, a check mark is put at the front. If `enabled` is false, it is shown gray and cannot
    /// be selected (for showing a required item in the state "checked but cannot be removed").
    pub fn add_check_item(mut self, id: usize, text: &str, checked: bool, enabled: bool) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        let mut flags = MF_STRING.0;
        if checked {
            flags |= MF_CHECKED.0;
        }
        if !enabled {
            flags |= MF_GRAYED.0 | MF_DISABLED.0;
        }
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(flags),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.push(text, None, enabled, checked, id);
        self
    }

    pub fn add_disabled_item(mut self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0 | MF_GRAYED.0 | MF_DISABLED.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.push(text, None, false, false, id);
        self
    }

    pub fn add_submenu(mut self, mut submenu: MenuBuilder, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_POPUP.0),
                submenu.h_menu.0 as usize,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        // Transfer the ownership of the submenu's icons to the parent (extending their lifetime to
        // the parent's Drop). After the transfer, the submenu is dropped as usual with an empty
        // icons (the HMENU is owned and destroyed by the parent).
        self.icons.append(&mut submenu.icons);
        // The item model is transferred to the parent in the same way. A submenu whose content the
        // OS filled (#797) has an empty model, so the `HMENU` to use when opening is kept instead.
        let kind = if submenu.os_populated {
            PopupItemKind::OsSubmenu(submenu.h_menu)
        } else {
            PopupItemKind::Submenu(std::mem::take(&mut submenu.items))
        };
        self.items.push(PopupItem {
            label: text.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind,
        });
        self
    }

    /// Adds a submenu whose content is fetched from the supplier of
    /// [`with_lazy_source`](Self::with_lazy_source) when it opens (#1359). `key` is the
    /// supplier's identifier.
    ///
    /// # When it falls back to the standard menu
    ///
    /// On the `HMENU` side, it is pushed **not as a submenu but as a command item of
    /// `fallback_id`**. To insert the content later with the standard `TrackPopupMenu`, the only
    /// way is to fill it synchronously at `WM_INITMENUPOPUP`, which stalls the UI thread on a slow
    /// FS (#1087). Since this route is only for when the custom popup could not be created, it
    /// falls to a form where at least "choosing the item itself" is possible. This is why the
    /// shapes of the model side and the `HMENU` side differ only here.
    pub fn add_lazy_submenu(mut self, key: usize, text: &str, fallback_id: usize) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                fallback_id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.items.push(PopupItem {
            label: text.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind: PopupItemKind::LazySubmenu { key },
        });
        self
    }

    pub fn add_separator(mut self) -> Self {
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_SEPARATOR.0),
                0,
                PCWSTR::null(),
            );
        }
        self.items.push(PopupItem {
            label: String::new(),
            glyph: None,
            enabled: false,
            checked: false,
            kind: PopupItemKind::Separator,
        });
        self
    }

    pub fn build(self) -> HMENU {
        self.h_menu
    }

    /// Shows the popup at `(x, y)` (screen coordinates) and returns the chosen command id (0 =
    /// nothing chosen).
    ///
    /// If [`with_style`](Self::with_style) was given, it is shown with the Windows 11 style custom
    /// popup (#853). When there is no style, or when the window could not be created, it is shown
    /// with `TrackPopupMenu` as before (the look merely falls to the OS standard; the behavior and
    /// the return value are the same).
    ///
    /// # Do not call this directly (#1725)
    ///
    /// Both routes are **modal loops**, and messages of other windows are dispatched inside. That
    /// is, no exclusive reference to `WindowState` can be kept alive during the call. To guard
    /// this with the type, only `window_state::popup_host` is allowed to call it
    /// (`tests/popup_state_borrow_test.rs` scans and pins it). Code that wants to show a menu
    /// should use
    /// [`popup_host::open`](crate::presentation::windows::window_state::popup_host::open) or
    /// [`popup_host::with_state`](crate::presentation::windows::window_state::popup_host::with_state).
    ///
    /// # Return the cursor to an arrow right before opening (#1741)
    ///
    /// A menu **inherits the shape from right before opening as it is**. For the drop menu of a
    /// right-button drag, it stays the "move" cursor that OLE set (OLE restores it when
    /// `DoDragDrop` returns = after the menu closes), and for a column header menu opened on a
    /// column boundary, it stays the column-resize cursor.
    ///
    /// **The class cursor of the popup cannot substitute.** The custom popup does `SetCapture` of
    /// the mouse to itself, so `WM_SETCURSOR` does not come, and `DefWindowProc` has no chance to
    /// consult the class cursor (measured in #1741: in the control with only the class cursor
    /// added, the cursor stayed the column-resize cursor even when the real cursor was moved over
    /// the menu). Setting it once here is the only remedy that works, and even when it is opened
    /// without moving the finger, it is an arrow from the first frame.
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be a valid window. No mutable reference to
    /// `WindowState` may be alive during the call (it re-enters, as above).
    pub(crate) unsafe fn show_popup(&self, window: HWND, x: i32, y: i32) -> usize {
        reset_cursor_to_arrow();
        if let Some(style) = self.style
            && let Some(cmd) = unsafe {
                popup_menu::track(
                    &self.items,
                    style,
                    window,
                    (x, y),
                    self.exclude,
                    self.lazy_source.as_deref(),
                )
            }
        {
            return cmd;
        }
        let flags = TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        if let Some(exclude) = self.exclude {
            // Ask the OS for the same promise with the standard menu (with `TPM_VERTICAL`, when it
            // does not fit vertically it appears above the exclusion rectangle).
            let params = TPMPARAMS {
                cbSize: std::mem::size_of::<TPMPARAMS>() as u32,
                rcExclude: exclude,
            };
            let cmd = unsafe {
                TrackPopupMenuEx(
                    self.h_menu,
                    (flags | TPM_VERTICAL).0,
                    x,
                    y,
                    window,
                    Some(&params),
                )
            };
            return cmd.0 as usize;
        }
        let cmd = unsafe {
            TrackPopupMenu(
                self.h_menu,
                TRACK_POPUP_MENU_FLAGS(flags.0),
                x,
                y,
                Some(0),
                window,
                None,
            )
        };
        cmd.0 as usize
    }
}

/// Returns the cursor to an arrow right before opening a menu (#1741).
///
/// Only [`MenuBuilder::show_popup`] calls it — it is **the only entrance that both the custom
/// popup and the standard `TrackPopupMenu` pass through**, so there is no need to copy it for
/// each kind of menu. The reason is written in the documentation of
/// [`show_popup`](MenuBuilder::show_popup).
fn reset_cursor_to_arrow() {
    // If it cannot be obtained, do nothing (`SetCursor(None)` hides the cursor, so it must not be
    // passed).
    if let Ok(arrow) = unsafe { LoadCursorW(None, IDC_ARROW) } {
        unsafe {
            SetCursor(Some(arrow));
        }
    }
}

impl Drop for MenuBuilder {
    fn drop(&mut self) {
        // Release the HBITMAPs for icons. The HMENU itself is destroyed by the caller with
        // `build()` + `DestroyMenu` (Drop does not touch it). Because the popup is displayed
        // synchronously, by the time we get here the menu has already closed and the bitmaps are
        // not needed.
        for &b in &self.icons {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};

    /// A synthetic system palette close to the high contrast "Desert" theme. It looks only at the
    /// derivation rules without depending on `GetSysColor`. `highlight` is the value `#903909`
    /// measured in Issue #1110 (COLORREF is 0x00BBGGRR).
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_FF_FF_FF),
            window_text: COLORREF(0x00_3D_3D_3D),
            highlight: COLORREF(0x00_09_39_90),
            highlight_text: COLORREF(0x00_FF_FF_FF),
            gray_text: COLORREF(0x00_A0_A0_A0),
            hotlight: COLORREF(0x00_00_66_00),
        }
    }

    #[test]
    fn high_contrast_gets_no_menu_icons() {
        // The core of the acceptance criterion: in high contrast, where the selected background
        // (COLOR_HIGHLIGHT) and the unselected background (COLOR_MENU) are as far apart as they can
        // be, a static single color cannot satisfy both states, so no icon is attached (#1110).
        let tokens = ColorTokens::high_contrast(high_contrast_sys());
        assert!(tokens.high_contrast);
        assert_eq!(MenuIconStyle::from_tokens(&tokens, 16), None);
    }

    #[test]
    fn light_and_dark_keep_menu_icons_in_text_primary() {
        // The selected background of light/dark is a light gray a few steps off the plain
        // background (measured: light #F9F9F9→#F0F0F0 gives 15.27:1, dark #2C2C2C→#353535 gives
        // about 12:1), so it is shown in `text_primary` as it is. This pins that #1110 did not
        // change it here.
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let style =
                MenuIconStyle::from_tokens(&tokens, 16).expect("an icon is attached in light/dark");
            assert_eq!(style.color, tokens.text_primary, "is_dark={is_dark}");
            assert_eq!(
                style.disabled_color, tokens.text_disabled,
                "is_dark={is_dark}: a disabled icon matches the gray text (#3001)"
            );
            assert_eq!(style.size_px, 16, "is_dark={is_dark}");
        }
    }

    /// Reads the bitmap and text of the item `id` from the real `HMENU`.
    ///
    /// # Safety
    ///
    /// `h_menu` must be a live `HMENU` and the item `id` must exist.
    unsafe fn read_item(h_menu: HMENU, id: u32) -> (HBITMAP, String) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemInfoW, GetMenuStringW, MF_BYCOMMAND,
        };
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_BITMAP,
            ..Default::default()
        };
        // SAFETY: mii has cbSize/fMask set. The caller guarantees h_menu and id.
        unsafe { GetMenuItemInfoW(h_menu, id, false, &mut mii) }
            .expect("the item info can be read");
        let mut buf = [0u16; 128];
        // SAFETY: buf is long enough as a write destination.
        let n = unsafe { GetMenuStringW(h_menu, id, Some(&mut buf), MF_BYCOMMAND) };
        (mii.hbmpItem, String::from_utf16_lossy(&buf[..n as usize]))
    }

    #[test]
    fn no_icon_style_still_appends_the_item_unchanged() {
        // Acceptance criterion: even with the measure of not showing icons, the text, ID and count
        // of the items do not change. This pins with a real HMENU that the `AppendMenuW` of
        // `add_icon_item` is outside the branch that creates the icon (if moved inside, the item
        // itself would vanish in high contrast).
        use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetMenuItemCount};
        const ID: usize = 4242;

        for (label, style) in [
            ("hc", None),
            (
                "light",
                MenuIconStyle::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), 16),
            ),
        ] {
            let builder = MenuBuilder::new_popup()
                .expect("the HMENU can be allocated")
                .with_icon_style(style)
                .add_icon_item(ID, "開く", crate::presentation::glyph_icon::glyph::OPEN);
            let h_menu = builder.h_menu;
            // SAFETY: builder is alive, so h_menu and (if attached) the bitmap are valid.
            let (hbmp, text) = unsafe { read_item(h_menu, ID as u32) };
            // SAFETY: h_menu is a live HMENU.
            let count = unsafe { GetMenuItemCount(Some(h_menu)) };

            assert_eq!(count, 1, "{label}: item count");
            assert_eq!(text, "開く", "{label}: text");
            if style.is_none() {
                assert!(hbmp.is_invalid(), "{label}: no bitmap is attached");
            } else {
                assert!(!hbmp.is_invalid(), "{label}: a bitmap is attached");
            }

            // Drop releases the bitmap. The HMENU is not a target of Drop, so destroy it ourselves.
            drop(builder);
            // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
            unsafe {
                let _ = DestroyMenu(h_menu);
            }
        }
    }

    /// Reads (type flags, state flags, command id) of the item at position `index` from the real
    /// `HMENU`.
    ///
    /// # Safety
    ///
    /// `h_menu` must be a live `HMENU` and the item at `index` must exist.
    unsafe fn read_item_at(h_menu: HMENU, index: u32) -> (u32, u32, u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemInfoW, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
        };
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID,
            ..Default::default()
        };
        // SAFETY: mii has cbSize/fMask set. The caller guarantees h_menu and index.
        unsafe { GetMenuItemInfoW(h_menu, index, true, &mut mii) }
            .expect("the item info can be read");
        (mii.fType.0, mii.fState.0, mii.wID)
    }

    #[test]
    fn the_item_model_mirrors_the_hmenu_for_every_kind_of_item() {
        // With #853, `MenuBuilder` became a double bookkeeping of the HMENU and the item model. The
        // custom popup draws the model, and the fallback (no style given, window creation failed)
        // draws the HMENU. If only one is fixed, they drift silently in the form "the look is
        // right but the id that gets executed is different", so this pins that **from the same
        // builder calls, both get the same order, the same ids and the same availability**.
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetMenuItemCount, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR,
        };

        let sub = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .add_item(11, "フルパス");
        let builder = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .add_item(1, "開く")
            .add_icon_item(2, "コピー", crate::presentation::glyph_icon::glyph::COPY)
            .add_check_item(3, "サイズ", true, true)
            .add_check_item(4, "名前", true, false)
            .add_disabled_item(5, "貼り付け")
            .add_disabled_icon_item(6, "移動", crate::presentation::glyph_icon::glyph::MOVE)
            .add_separator()
            .add_submenu(sub, "パスのコピー");
        let h_menu = builder.h_menu;

        // SAFETY: builder is alive, so h_menu is valid.
        let count = unsafe { GetMenuItemCount(Some(h_menu)) };
        assert_eq!(count as usize, builder.items.len(), "item count");

        let expected_ids = [1usize, 2, 3, 4, 5, 6, 0, 0];
        for (index, item) in builder.items.iter().enumerate() {
            // SAFETY: Reads a position within the range counted above.
            let (ftype, fstate, id) = unsafe { read_item_at(h_menu, index as u32) };
            let is_separator = ftype & MFT_SEPARATOR.0 != 0;
            assert_eq!(
                is_separator,
                matches!(item.kind, PopupItemKind::Separator),
                "position {index}: separator agreement"
            );
            // The OS unconditionally sets `MFS_DISABLED` on a separator (`enabled` on the model
            // side is false in the sense of "cannot be chosen"). The matching of availability is
            // done only for the real items.
            if !is_separator {
                assert_eq!(
                    fstate & MFS_DISABLED.0 == 0,
                    item.enabled,
                    "position {index}: availability agreement"
                );
                assert_eq!(
                    fstate & MFS_CHECKED.0 != 0,
                    item.checked,
                    "position {index}: check agreement"
                );
            }
            if let PopupItemKind::Command { id: model_id } = item.kind {
                assert_eq!(
                    id as usize, model_id,
                    "position {index}: command id agreement"
                );
                assert_eq!(
                    model_id, expected_ids[index],
                    "position {index}: declaration order"
                );
            }
        }

        // The submenu has moved into the model together with its content (it is destroyed along
        // with the HMENU by the parent's Drop, so if it is mixed up here, only the custom popup
        // ends up with an empty submenu).
        match &builder.items[7].kind {
            PopupItemKind::Submenu(children) => {
                assert_eq!(children.len(), 1);
                assert_eq!(children[0].label, "フルパス");
            }
            _ => panic!("it is pushed as a submenu"),
        }

        drop(builder);
        // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards (the
        // submenu disappears together with it).
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    #[test]
    fn an_os_populated_submenu_keeps_its_hmenu_instead_of_a_model() {
        // A submenu that the shell fills with `QueryContextMenu` (#797) cannot have a model. If
        // `mark_os_populated` is dropped, an empty submenu would be shown by the custom drawing,
        // so this pins that the mark becomes `OsSubmenu` (= the route opened with
        // `TrackPopupMenu`).
        use windows::Win32::UI::WindowsAndMessaging::DestroyMenu;

        let sub = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .mark_os_populated();
        let sub_menu = sub.h_menu;
        let builder = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .add_submenu(sub, "その他のオプション");
        let h_menu = builder.h_menu;

        match builder.items[0].kind {
            PopupItemKind::OsSubmenu(handle) => assert_eq!(handle, sub_menu),
            _ => panic!("it is pushed as a submenu filled by the OS"),
        }

        drop(builder);
        // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    /// A lazy submenu (#1359) is pushed as a lazy item in the model and as a command item of
    /// `fallback_id` in the `HMENU`. If the `HMENU` side were an empty submenu, then on falling
    /// back to the standard menu it would become an arrow item with no content and nothing could
    /// be chosen.
    #[test]
    fn a_lazy_submenu_is_lazy_in_the_model_and_a_command_in_the_hmenu() {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetMenuItemCount, GetSubMenu};

        let builder = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .add_lazy_submenu(42, "作業", 0x7501);
        let h_menu = builder.h_menu;

        match builder.items[0].kind {
            PopupItemKind::LazySubmenu { key } => assert_eq!(key, 42),
            _ => panic!("it is pushed as a lazy submenu"),
        }

        assert_eq!(unsafe { GetMenuItemCount(Some(h_menu)) }, 1);
        // SAFETY: Reads the position that was confirmed above to have one item.
        let (_, _, id) = unsafe { read_item_at(h_menu, 0) };
        assert_eq!(
            id as usize, 0x7501,
            "in the standard menu it is the command of fallback_id"
        );
        assert!(
            unsafe { GetSubMenu(h_menu, 0) }.is_invalid(),
            "in the standard menu it is not made a submenu"
        );

        drop(builder);
        // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    #[test]
    fn disabled_icon_item_is_grayed_and_keeps_its_glyph() {
        // #3001: a disabled row of the command bar's "…" keeps its picture, as the bar's
        // disabled button does. Pins on a real HMENU that the row is grayed, that the bitmap is
        // attached only when an icon style is given (high contrast falls back, #1110) without the
        // row itself vanishing, and that the model keeps the glyph for the custom popup either way.
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetMenuItemCount, MFS_DISABLED,
        };
        const ID: usize = 4343;
        let glyph = crate::presentation::glyph_icon::glyph::MOVE;

        for (label, style) in [
            ("hc", None),
            (
                "light",
                MenuIconStyle::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), 16),
            ),
            (
                "dark",
                MenuIconStyle::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT), 16),
            ),
        ] {
            let builder = MenuBuilder::new_popup()
                .expect("the HMENU can be allocated")
                .with_icon_style(style)
                .add_disabled_icon_item(ID, "移動", glyph);
            let h_menu = builder.h_menu;
            // SAFETY: builder is alive, so h_menu and (if attached) the bitmap are valid.
            let (hbmp, text) = unsafe { read_item(h_menu, ID as u32) };
            // SAFETY: h_menu is a live HMENU and holds one item.
            let (_, fstate, _) = unsafe { read_item_at(h_menu, 0) };
            // SAFETY: h_menu is a live HMENU.
            let count = unsafe { GetMenuItemCount(Some(h_menu)) };

            assert_eq!(count, 1, "{label}: item count");
            assert_eq!(text, "移動", "{label}: text");
            assert!(fstate & MFS_DISABLED.0 != 0, "{label}: the row is grayed");
            assert_eq!(
                hbmp.is_invalid(),
                style.is_none(),
                "{label}: a bitmap is attached exactly when there is an icon style"
            );
            assert_eq!(builder.items[0].glyph, Some(glyph), "{label}: model glyph");
            assert!(!builder.items[0].enabled, "{label}: model availability");

            drop(builder);
            // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
            unsafe {
                let _ = DestroyMenu(h_menu);
            }
        }
    }

    #[test]
    fn icon_items_keep_their_glyph_in_the_model_even_in_high_contrast() {
        // The reason #1110 dropped the icons was the constraint that "the standard menu can place
        // only one color". The custom popup can switch the color per state, so the model keeps the
        // glyph even in high contrast (dropping it would fail the acceptance criterion of #853
        // "the icon is reflected").
        let builder = MenuBuilder::new_popup()
            .expect("the HMENU can be allocated")
            .with_icon_style(None)
            .add_icon_item(1, "開く", crate::presentation::glyph_icon::glyph::OPEN);
        assert_eq!(
            builder.items[0].glyph,
            Some(crate::presentation::glyph_icon::glyph::OPEN)
        );
        let h_menu = builder.h_menu;
        drop(builder);
        // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(h_menu);
        }
    }

    #[test]
    fn icon_size_follows_the_caller_dpi_scale() {
        // The dimension holds the caller's DPI-scaled value as it is (32px at 200%).
        let tokens = ColorTokens::new(false, AccentColors::DEFAULT);
        for px in [16, 20, 24, 32] {
            let style =
                MenuIconStyle::from_tokens(&tokens, px).expect("an icon is attached in light");
            assert_eq!(style.size_px, px);
        }
    }
}
