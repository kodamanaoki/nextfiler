//! The About dialog (#1183; menu bar "Help > About").
//!
//! `IDM_HELP_ABOUT` had its id defined, was listed in the menu bar and was registered in the
//! command registry, but no stage of `command_handler` had a handler for it, so pressing it just
//! ended with `LRESULT(0)`. This module is the catcher for it, and is called from
//! [`ViewHandler`](crate::presentation::command_handler::view::ViewHandler).
//!
//! ## Choosing the container
//!
//! It goes on the same route as the existing 19 kinds,
//! [`DialogHelper::register_and_create_window`] + [`dialog_wnd_proc`].
//! `dialog_theme::apply_to_dialog` runs right after `WM_CREATE`, so following dark mode (#903) and
//! high contrast (#905) comes without writing anything for this screen.
//!
//! ## Separating the content from the container
//!
//! The facts to show are held by [`AboutFacts::current`], and this module only pours them into
//! STATICs (the same form as the cheat sheet of #906). They are values burned into the build, so a
//! unit test can pin "matches the actual build".
//!
//! ## Where the license line comes from
//!
//! The license burns in the `license` of `Cargo.toml` with `env!("CARGO_PKG_LICENSE")` (#1838).
//! The same fact is also written in the heading of `LICENSE` and the license section of
//! `README.md`, and that those three agree is pinned by `tests/publishing_test.rs` (#1511). If a
//! separate spelling were brought out for display, then when the license changes only this screen
//! would silently keep showing the old name.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, MoveWindow, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::{APP_NAME, id};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_GAP, BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, MARGIN_RIGHT, WindowCreateParams,
    scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

/// The URL of the repository. It points to the same repository the update check (#803) looks at
/// (that they do not diverge is pinned by this module's tests).
pub const REPOSITORY_URL: &str = "https://github.com/kodamanaoki/nextfiler";

/// The facts shown as the About information. All of them are fixed at build time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AboutFacts {
    /// The `version` of `Cargo.toml`.
    pub version: &'static str,
    /// The build configuration. It is a cargo profile name, so it is not translated.
    pub profile: &'static str,
    /// The target architecture (`x86_64` / `aarch64`). So that the ARM64 and x64 builds are not
    /// mistaken for each other.
    pub arch: &'static str,
    /// The repository URL.
    pub repository_url: &'static str,
    /// The `license` of `Cargo.toml` (an SPDX identifier). License names are not translated, so it
    /// is shown as is.
    pub license: &'static str,
}

impl AboutFacts {
    /// Returns the facts of the running binary.
    pub fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            // `debug_assertions` separates cargo's dev profile (enabled by default) from release
            // (disabled by default). The profile name itself cannot be obtained at run time.
            profile: if cfg!(debug_assertions) {
                "Debug"
            } else {
                "Release"
            },
            arch: std::env::consts::ARCH,
            repository_url: REPOSITORY_URL,
            license: env!("CARGO_PKG_LICENSE"),
        }
    }
}

// Control IDs
const ID_NAME: i32 = 101;
const ID_VERSION: i32 = 102;
const ID_BUILD: i32 = 103;
const ID_REPOSITORY: i32 = 104;
const ID_LICENSE: i32 = 105;
const ID_BTN_OPEN_REPO: i32 = 106;
/// `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so the Close button is received by this id.
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

/// The body STATICs. The targets the font is distributed to (the heading is not included, since it
/// has a separate font).
const BODY_CONTROL_IDS: [i32; 6] = [
    ID_VERSION,
    ID_BUILD,
    ID_REPOSITORY,
    ID_LICENSE,
    ID_BTN_OPEN_REPO,
    ID_BTN_CLOSE,
];

// Layout constants (based on 96 DPI)
const MARGIN: i32 = 16;
/// One line of the product name (BodyStrong).
const NAME_HEIGHT: i32 = 24;
/// One line of body text.
const LINE_HEIGHT: i32 = 20;
/// Between the product name and the version line below it.
const NAME_GAP: i32 = 6;
/// Between the version / build pair and the repository / license pair.
const SECTION_GAP: i32 = 12;
/// From the bottom edge of the buttons to the bottom edge of the client area.
const BUTTON_BOTTOM_MARGIN: i32 = 12;
/// The width of the "Open Repository" button. The default 96 does not fit the text in either
/// Japanese or English.
const OPEN_REPO_BUTTON_WIDTH: i32 = 160;

/// The y coordinate of each row (client coordinates, already DPI-scaled).
struct Rows {
    name: i32,
    version: i32,
    build: i32,
    repository: i32,
    license: i32,
    /// The top edge of the button band (the position of the separator).
    button_area_top: i32,
}

fn rows(dpi: u32) -> Rows {
    let s = |v: i32| scale_to_dpi(v, dpi);
    let name = s(MARGIN);
    let version = name + s(NAME_HEIGHT) + s(NAME_GAP);
    let build = version + s(LINE_HEIGHT);
    let repository = build + s(LINE_HEIGHT) + s(SECTION_GAP);
    let license = repository + s(LINE_HEIGHT);
    Rows {
        name,
        version,
        build,
        repository,
        license,
        button_area_top: license + s(LINE_HEIGHT) + s(MARGIN),
    }
}

/// The client height. It is decided by stacking the rows, so the proportions do not break when the
/// DPI changes.
fn client_height(dpi: u32) -> i32 {
    let s = |v: i32| scale_to_dpi(v, dpi);
    rows(dpi).button_area_top
        + s(BUTTON_AREA_TOP_MARGIN)
        + s(BUTTON_HEIGHT)
        + s(BUTTON_BOTTOM_MARGIN)
}

/// The top-left x of the two buttons (right-aligned). The widths differ, so
/// [`DialogHelper::calc_right_aligned_buttons`] (which assumes equal widths) cannot be used.
fn button_x(dpi: u32) -> (i32, i32) {
    let s = |v: i32| scale_to_dpi(v, dpi);
    let close_x = s(DIALOG_WIDTH) - s(MARGIN_RIGHT) - s(BUTTON_WIDTH);
    let open_x = close_x - s(BUTTON_GAP) - s(OPEN_REPO_BUTTON_WIDTH);
    (open_x, close_x)
}

struct DialogState {
    facts: AboutFacts,
    /// The body font (the caller's UI font; created by the dialog itself after a DPI change).
    h_font: HFONT,
    /// The body font the dialog created itself at a DPI change (released in `on_destroy`).
    owned_font: Option<HFONT>,
    /// The heading font of the product name (always created by the dialog itself, so it must be
    /// released).
    name_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let s = |v: i32| scale_to_dpi(v, dpi);
        let r = rows(dpi);
        let text_width = s(DIALOG_WIDTH) - s(MARGIN) * 2;

        for (text, y, height, ctrl_id) in [
            (APP_NAME.to_string(), r.name, s(NAME_HEIGHT), ID_NAME),
            (
                crate::fl!("about-version", version = self.facts.version),
                r.version,
                s(LINE_HEIGHT),
                ID_VERSION,
            ),
            (
                crate::fl!(
                    "about-build",
                    profile = self.facts.profile,
                    arch = self.facts.arch
                ),
                r.build,
                s(LINE_HEIGHT),
                ID_BUILD,
            ),
            (
                crate::fl!("about-repository", url = self.facts.repository_url),
                r.repository,
                s(LINE_HEIGHT),
                ID_REPOSITORY,
            ),
            (
                crate::fl!("about-license", license = self.facts.license),
                r.license,
                s(LINE_HEIGHT),
                ID_LICENSE,
            ),
        ] {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .rect_raw(s(MARGIN), y, text_width, height)
                .id(ctrl_id)
                .build()?;
        }

        let (open_x, close_x) = button_x(dpi);
        let button_y = r.button_area_top + s(BUTTON_AREA_TOP_MARGIN);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("about-open-repository"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(
                open_x,
                button_y,
                s(OPEN_REPO_BUTTON_WIDTH),
                s(BUTTON_HEIGHT),
            )
            .id(ID_BTN_OPEN_REPO)
            .build()?;
        // The default button is "Close". `IsDialogMessageW` sends Enter to the default button, so
        // both Enter and Esc close the dialog (opening happens only on an explicit click).
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            // The second of the button band. Keep the Win32 convention that the arrow keys move to
            // the neighboring button (#1697).
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(close_x, button_y, s(BUTTON_WIDTH), s(BUTTON_HEIGHT))
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &BODY_CONTROL_IDS, self.h_font);
        if let Some(font) = self.name_font {
            DialogHelper::apply_font_to_controls(window, &[ID_NAME], font);
        }
        Ok(())
    }

    /// Lays the children out again for the current DPI (for `WM_DPICHANGED` only. The size is
    /// fixed, so it is not moved on `WM_SIZE`).
    fn layout(&self, window: HWND) {
        let dpi = self.dpi;
        let s = |v: i32| scale_to_dpi(v, dpi);
        let r = rows(dpi);
        let text_width = s(DIALOG_WIDTH) - s(MARGIN) * 2;

        let place = |ctrl_id: i32, x: i32, y: i32, w: i32, h: i32| {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
                unsafe {
                    let _ = MoveWindow(ctrl, x, y, w, h, true);
                }
            }
        };
        place(ID_NAME, s(MARGIN), r.name, text_width, s(NAME_HEIGHT));
        place(ID_VERSION, s(MARGIN), r.version, text_width, s(LINE_HEIGHT));
        place(ID_BUILD, s(MARGIN), r.build, text_width, s(LINE_HEIGHT));
        place(
            ID_REPOSITORY,
            s(MARGIN),
            r.repository,
            text_width,
            s(LINE_HEIGHT),
        );
        place(ID_LICENSE, s(MARGIN), r.license, text_width, s(LINE_HEIGHT));

        let (open_x, close_x) = button_x(dpi);
        let button_y = r.button_area_top + s(BUTTON_AREA_TOP_MARGIN);
        place(
            ID_BTN_OPEN_REPO,
            open_x,
            button_y,
            s(OPEN_REPO_BUTTON_WIDTH),
            s(BUTTON_HEIGHT),
        );
        place(
            ID_BTN_CLOSE,
            close_x,
            button_y,
            s(BUTTON_WIDTH),
            s(BUTTON_HEIGHT),
        );
    }

    /// Opens the repository in the default browser.
    ///
    /// A failure (no default browser set, etc.) is not swallowed — this Issue is about fixing a
    /// screen where pressing does nothing, so no non-response is created here. The text takes the
    /// mapping of `AppError` as its only source (#696).
    fn open_repository(&self, window: HWND) {
        if let Err(e) = crate::infrastructure::external_open::open_uri(
            self.facts.repository_url,
            Some(window.0 as isize),
        ) {
            log::error!("Could not open the repository: {e}");
            DialogHelper::show_error_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::presentation::error_notification::ErrorPresenter::localize(&e),
            );
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_OPEN_REPO => self.open_repository(window),
            ID_BTN_CLOSE => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(rows(self.dpi).button_area_top)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            self.h_font = new_font;
            DialogHelper::apply_font_to_controls(window, &BODY_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        if let Some(new_font) = create_name_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &[ID_NAME], new_font);
            if let Some(old) = self.name_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.layout(window);
        // The separator and the button band are drawn in WM_PAINT, so have them repainted when the
        // position changes.
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        self.release_fonts();
        LRESULT(0)
    }
}

impl DialogState {
    /// Releases the fonts the dialog created itself. It uses `take()`, so calling it twice is safe.
    fn release_fonts(&mut self) {
        for font in [self.owned_font.take(), self.name_font.take()]
            .into_iter()
            .flatten()
        {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

/// A catcher for the route where `on_destroy` is not called.
///
/// The heading font is created **before the window is created**, so if
/// `register_and_create_window` fails without reaching `WM_CREATE` (a failure of
/// `GetModuleHandleW` / `LoadCursorW`), `on_destroy` never runs and the HFONT leaks. `show()` drops
/// the `Rc` on that route too, so it is reclaimed reliably here. On the normal route `on_destroy`
/// has already done the `take()`, and nothing happens.
impl Drop for DialogState {
    fn drop(&mut self) {
        self.release_fonts();
    }
}

/// The heading font of the product name (BodyStrong). The caller releases it.
fn create_name_font(dpi: u32) -> Option<HFONT> {
    use crate::presentation::theme::{TextStyle, typography};
    let font = typography::create_font(TextStyle::BodyStrong, dpi, None, None);
    if font.is_invalid() { None } else { Some(font) }
}

pub struct AboutDialog {
    parent: HWND,
}

impl AboutDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Opens the About dialog (#1183). It does not return until it is closed (modal).
    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            facts: AboutFacts::current(),
            h_font,
            owned_font: None,
            name_font: create_name_font(dpi),
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerAboutDialog"),
            title: &crate::fl!("about-title"),
            width: scale_to_dpi(DIALOG_WIDTH, dpi),
            height: client_height(dpi),
            style: dialog_style(),
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        // It is modal, so it is not released at `WM_DESTROY` (ownership is here).
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

/// The window style. The content is a fixed amount, so it is not made resizable (no
/// `WS_THICKFRAME`).
fn dialog_style() -> WINDOW_STYLE {
    WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins the acceptance condition "the version number matches the actual build". If a separate
    /// constant were brought out for display, raising `Cargo.toml` would silently leave an old
    /// value.
    #[test]
    fn facts_report_the_compiled_in_package_version() {
        assert_eq!(AboutFacts::current().version, env!("CARGO_PKG_VERSION"));
        assert!(!AboutFacts::current().version.is_empty());
    }

    /// The license has exactly one source, the `license` of `Cargo.toml` (#1838). If `"MIT"` were
    /// hard-coded for display, then when the license changes only this screen would keep showing
    /// the old name (the three-way agreement of `Cargo.toml` / `LICENSE` / `README.md` is in
    /// `tests/publishing_test.rs`).
    #[test]
    fn facts_report_the_compiled_in_package_license() {
        assert_eq!(AboutFacts::current().license, env!("CARGO_PKG_LICENSE"));
        assert!(
            !AboutFacts::current().license.is_empty(),
            "without a `license` in Cargo.toml an empty line would be shown (#1511)"
        );
    }

    /// The build configuration is derived from `debug_assertions`. The test itself does not
    /// necessarily run under the dev profile (`cargo test --release`), so it is checked with the
    /// same conditional expression.
    #[test]
    fn facts_report_the_build_profile_and_architecture() {
        let facts = AboutFacts::current();
        let expected = if cfg!(debug_assertions) {
            "Debug"
        } else {
            "Release"
        };
        assert_eq!(facts.profile, expected);
        assert_eq!(facts.arch, std::env::consts::ARCH);
    }

    /// "The repository the About dialog points to" and "the repository the update check goes to
    /// for a new version" (#803) must be the same. If they were kept as separate strings, then
    /// when only one is moved, users would keep being guided to the page where no updates come.
    #[test]
    fn repository_url_points_at_the_update_check_repository() {
        let expected = format!(
            "https://github.com/{}",
            crate::infrastructure::github_release_source::REPO
        );
        assert_eq!(REPOSITORY_URL, expected);
    }

    /// The rows do not overlap from the top down, and the button band is below all the rows.
    /// Check at both 96 DPI and 192 DPI (if rows overlap through a scaling miss, characters get
    /// cut off).
    #[test]
    fn rows_stack_downward_at_every_dpi() {
        for dpi in [96u32, 120, 144, 192] {
            let r = rows(dpi);
            assert!(r.name < r.version, "dpi={dpi}");
            assert!(r.version < r.build, "dpi={dpi}");
            assert!(r.build < r.repository, "dpi={dpi}");
            assert!(r.repository < r.license, "dpi={dpi}");
            assert!(r.license < r.button_area_top, "dpi={dpi}");
            assert!(
                r.button_area_top < client_height(dpi),
                "the button band should fit inside the client area dpi={dpi}"
            );
        }
    }

    /// The buttons line up from the left as "Open Repository", "Close" without overlapping, and
    /// keep the margin at the right edge.
    #[test]
    fn buttons_are_right_aligned_without_overlap() {
        for dpi in [96u32, 144, 192] {
            let s = |v: i32| scale_to_dpi(v, dpi);
            let (open_x, close_x) = button_x(dpi);
            assert!(
                open_x + s(OPEN_REPO_BUTTON_WIDTH) <= close_x,
                "the buttons overlap each other dpi={dpi}"
            );
            assert_eq!(
                close_x + s(BUTTON_WIDTH),
                s(DIALOG_WIDTH) - s(MARGIN_RIGHT),
                "the right-edge margin is broken dpi={dpi}"
            );
            assert!(open_x >= s(MARGIN), "the left margin is violated dpi={dpi}");
        }
    }
}
