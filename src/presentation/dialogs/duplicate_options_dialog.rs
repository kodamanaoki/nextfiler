//! The options dialog before the scan of a duplicate file search (#1466).
//!
//! Before the scan starts, it asks how to search (all duplicates / copies of the selected files)
//! and the filter by name and attributes. The display of the origins just shows the strings the
//! caller prepared, and the dialog holds no assembly of the scan. The parts of the judgment that
//! are decided purely (validating the filter string, whether the reference mode can be chosen) are
//! cut out into functions and can be tested without a window.
//!
//! Validation errors are shown as in the precedent of
//! [`sftp_connect_dialog`](super::sftp_connect_dialog) (an error message box is shown, the dialog
//! is not closed, and focus returns to the relevant input field).

use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTORADIOBUTTON, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW,
    GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::application::duplicate_finder::DuplicateMode;
use crate::application::item_condition::ItemCondition;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::virtual_path::SearchQuery;
use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// The request handed to the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateOptionsRequest {
    /// The origins of the all-duplicates mode (for display).
    pub root_labels: Vec<String>,
    /// The names of the reference candidates. If empty, the reference mode cannot be chosen.
    pub reference_names: Vec<String>,
    /// Where the reference mode searches (the display path of the opposite pane). If `None`, the
    /// reference mode cannot be chosen.
    pub reference_search_root: Option<String>,
    pub initial_mode: DuplicateMode,
    pub initial_filter: String,
}

/// The selection confirmed with OK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateOptions {
    pub mode: DuplicateMode,
    /// The filter string (already trimmed; if empty, nothing is filtered).
    pub filter_text: String,
}

/// The reason a filter string cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterError {
    /// It contains tokens that a duplicate search cannot evaluate (`content:` / `in:` and so on).
    DroppedTokens(Vec<&'static str>),
    /// The name pattern cannot be read (an invalid regular expression, for example). The content
    /// is wording shown to the user.
    InvalidName(String),
    /// It contains conditions whose value cannot be read (`size:big` / `after:tomorrow` / `type:`
    /// and so on). A value that cannot be read neither remains as a condition nor appears in
    /// `dropped`, so unless it is looked at first the filter is silently dropped and the scan
    /// becomes wider than intended.
    UnreadableTokens(Vec<String>),
}

/// Validates the filter string. Empty or whitespace-only is Ok, as "do not filter".
///
/// Silently accepting dropped tokens or an unreadable regular expression would make the scan wider
/// than intended (i.e. more deletion candidates), so they are rejected here before confirming.
pub fn validate_filter(text: &str) -> Result<(), FilterError> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let unreadable = SearchQuery::unreadable_condition_tokens(text);
    if !unreadable.is_empty() {
        return Err(FilterError::UnreadableTokens(unreadable));
    }
    let parsed = ItemCondition::parse(text);
    if !parsed.dropped.is_empty() {
        return Err(FilterError::DroppedTokens(parsed.dropped));
    }
    NameMatcher::try_parse(&parsed.query.term).map_err(|e| {
        // The wording is the same as the toasts of search and mark (the reading is done in 1 place,
        // `NameMatcher`, and the phrasing is aligned too).
        FilterError::InvalidName(match e {
            NamePatternError::UnterminatedRegex => {
                crate::fl!("toast-name-pattern-unterminated-regex")
            }
            NamePatternError::EmptyRegex => crate::fl!("toast-name-pattern-empty-regex"),
            NamePatternError::InvalidRegex(reason) => {
                crate::fl!("toast-name-pattern-invalid-regex", reason = reason)
            }
        })
    })?;
    Ok(())
}

/// Turns a [`FilterError`] into wording for the user.
pub fn filter_error_text(e: &FilterError) -> String {
    match e {
        FilterError::DroppedTokens(tokens) => crate::fl!(
            "duplicate-options-error-dropped-tokens",
            tokens = tokens
                .iter()
                .map(|k| format!("{k}:"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        FilterError::InvalidName(reason) => reason.clone(),
        FilterError::UnreadableTokens(tokens) => crate::fl!(
            "duplicate-options-error-unreadable-tokens",
            tokens = tokens.join(" / ")
        ),
    }
}

/// Whether the reference mode can be chosen (when there are reference candidates and the place to
/// search is decided).
pub fn reference_mode_available(req: &DuplicateOptionsRequest) -> bool {
    !req.reference_names.is_empty() && req.reference_search_root.is_some()
}

/// The initial mode. If a mode that cannot be chosen is passed, it falls to the all-duplicates
/// mode.
pub fn effective_initial_mode(req: &DuplicateOptionsRequest) -> DuplicateMode {
    if req.initial_mode == DuplicateMode::Reference && !reference_mode_available(req) {
        DuplicateMode::All
    } else {
        req.initial_mode
    }
}

/// The display strings of the top 2 lines for the mode (the 2nd line is empty in the
/// all-duplicates mode).
fn header_lines(req: &DuplicateOptionsRequest, mode: DuplicateMode) -> (String, String) {
    match mode {
        DuplicateMode::All => (
            crate::fl!(
                "duplicate-options-roots",
                places = req.root_labels.join("; ")
            ),
            String::new(),
        ),
        DuplicateMode::Reference => (
            crate::fl!(
                "duplicate-options-reference",
                names = req.reference_names.join(", "),
                count = req.reference_names.len()
            ),
            crate::fl!(
                "duplicate-options-search-in",
                path = req.reference_search_root.clone().unwrap_or_default()
            ),
        ),
    }
}

// Layout constants (relative to 96 DPI)
const DIALOG_CLIENT_WIDTH: i32 = 460;
const MARGIN_LEFT: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // Right margin of the buttons (same value as dialog_helper)
const CONTENT_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - MARGIN_RIGHT;
const LINE_HEIGHT: i32 = 20;
const LINE1_Y: i32 = 16;
const LINE2_Y: i32 = LINE1_Y + LINE_HEIGHT + 2;
const RADIO_HEIGHT: i32 = 22;
const RADIO_ALL_Y: i32 = LINE2_Y + LINE_HEIGHT + 14;
const RADIO_REF_Y: i32 = RADIO_ALL_Y + RADIO_HEIGHT + 4;
const FILTER_LABEL_Y: i32 = RADIO_REF_Y + RADIO_HEIGHT + 14;
const EDIT_Y: i32 = FILTER_LABEL_Y + LINE_HEIGHT + 2;
const EDIT_HEIGHT: i32 = 24;
const HINT_Y: i32 = EDIT_Y + EDIT_HEIGHT + 4;
/// The format example wraps, so room for 2 lines is reserved.
const HINT_HEIGHT: i32 = LINE_HEIGHT * 2;
const BUTTON_AREA_TOP: i32 = HINT_Y + HINT_HEIGHT + 12;
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

const ID_LINE1: i32 = 100;
const ID_LINE2: i32 = 101;
const ID_MODE_ALL: i32 = 102;
const ID_MODE_REFERENCE: i32 = 103;
const ID_FILTER_LABEL: i32 = 104;
const ID_FILTER_EDIT: i32 = 105;
const ID_FILTER_HINT: i32 = 106;

/// (id, y, height). Used for the re-layout on a DPI change (built from the same constants as the
/// coordinates at creation).
const PLACEMENTS: [(i32, i32, i32); 7] = [
    (ID_LINE1, LINE1_Y, LINE_HEIGHT),
    (ID_LINE2, LINE2_Y, LINE_HEIGHT),
    (ID_MODE_ALL, RADIO_ALL_Y, RADIO_HEIGHT),
    (ID_MODE_REFERENCE, RADIO_REF_Y, RADIO_HEIGHT),
    (ID_FILTER_LABEL, FILTER_LABEL_Y, LINE_HEIGHT),
    (ID_FILTER_EDIT, EDIT_Y, EDIT_HEIGHT),
    (ID_FILTER_HINT, HINT_Y, HINT_HEIGHT),
];
const FONT_IDS: [i32; 7] = [
    ID_LINE1,
    ID_LINE2,
    ID_MODE_ALL,
    ID_MODE_REFERENCE,
    ID_FILTER_LABEL,
    ID_FILTER_EDIT,
    ID_FILTER_HINT,
];

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates a long list of origins or names in the
/// middle.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(ctrl, PCWSTR(wide.as_ptr()));
        }
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 != 0)
            .unwrap_or(false)
    }
}

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            SendMessageW(
                c,
                BM_SETCHECK,
                Some(WPARAM(checked as usize)),
                Some(LPARAM(0)),
            );
        }
    }
}

struct DialogState {
    request: DuplicateOptionsRequest,
    result: Option<DuplicateOptions>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let line_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS);
        let (line1, line2) = header_lines(&self.request, effective_initial_mode(&self.request));
        for (id, y, text) in [(ID_LINE1, LINE1_Y, line1), (ID_LINE2, LINE2_Y, line2)] {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .style(line_style)
                .rect(MARGIN_LEFT, y, CONTENT_WIDTH, LINE_HEIGHT)
                .id(id)
                .build()?;
        }

        // Radio group. Tab stops only at the head of the group, and inside it the arrow keys move.
        let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("duplicate-options-mode-all"))
            .style(radio_style)
            .rect(MARGIN_LEFT, RADIO_ALL_Y, CONTENT_WIDTH, RADIO_HEIGHT)
            .id(ID_MODE_ALL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("duplicate-options-mode-reference"))
            .style(radio_style)
            .group_member(GroupMember::Radio)
            .rect(MARGIN_LEFT, RADIO_REF_Y, CONTENT_WIDTH, RADIO_HEIGHT)
            .id(ID_MODE_REFERENCE)
            .build()?;

        // Close the group with the STATIC right after it (the default of ControlBuilder).
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("duplicate-options-filter-label"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_LEFT, FILTER_LABEL_Y, CONTENT_WIDTH, LINE_HEIGHT)
            .id(ID_FILTER_LABEL)
            .build()?;
        // Without ES_AUTOHSCROLL a single-line EDIT discards key input at the right edge of the
        // display width.
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .rect(MARGIN_LEFT, EDIT_Y, CONTENT_WIDTH, EDIT_HEIGHT)
            .id(ID_FILTER_EDIT)
            .build()?;
        // Let the format example wrap instead of abbreviating it (the default SS_LEFT). With
        // `SS_PATHELLIPSIS` the middle is replaced with `…` and the example itself becomes
        // unreadable (`after:` was cut off in Japanese at 144 DPI).
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("duplicate-options-filter-hint"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_LEFT, HINT_Y, CONTENT_WIDTH, HINT_HEIGHT)
            .id(ID_FILTER_HINT)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            self.h_font,
            dpi,
        )?;
        DialogHelper::apply_font_to_controls(window, &FONT_IDS, self.h_font);
        Ok(())
    }

    fn selected_mode(window: HWND) -> DuplicateMode {
        if is_checked(window, ID_MODE_REFERENCE) {
            DuplicateMode::Reference
        } else {
            DuplicateMode::All
        }
    }

    /// OK pressed. If validation passes, it stores the result and closes. If not, it does not close
    /// and returns to the input field.
    fn confirm(&mut self, window: HWND) {
        let filter = get_text(window, ID_FILTER_EDIT);
        if let Err(e) = validate_filter(&filter) {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("duplicate-options-title"),
                &filter_error_text(&e),
            );
            unsafe {
                if let Ok(edit) = GetDlgItem(Some(window), ID_FILTER_EDIT) {
                    let _ = SetFocus(Some(edit));
                }
            }
            return;
        }
        self.result = Some(DuplicateOptions {
            mode: Self::selected_mode(window),
            filter_text: filter.trim().to_string(),
        });
        DialogHelper::restore_parent_and_close(window);
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{}", e);
            return LRESULT(-1);
        }
        let mode = effective_initial_mode(&self.request);
        set_checked(window, ID_MODE_ALL, mode == DuplicateMode::All);
        set_checked(window, ID_MODE_REFERENCE, mode == DuplicateMode::Reference);
        unsafe {
            if let Ok(radio) = GetDlgItem(Some(window), ID_MODE_REFERENCE) {
                let _ = EnableWindow(radio, reference_mode_available(&self.request));
            }
        }
        set_text(window, ID_FILTER_EDIT, &self.request.initial_filter);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_MODE_ALL | ID_MODE_REFERENCE => {
                let (l1, l2) = header_lines(&self.request, Self::selected_mode(window));
                set_text(window, ID_LINE1, &l1);
                set_text(window, ID_LINE2, &l2);
            }
            const_id::ID_OK => self.confirm(window),
            const_id::ID_CANCEL => {
                self.result = None;
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids = FONT_IDS.to_vec();
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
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
            for (ctrl_id, y, h) in PLACEMENTS {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(CONTENT_WIDTH, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(BUTTON_WIDTH, dpi),
                        s(BUTTON_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct DuplicateOptionsDialog {
    parent: HWND,
}

impl DuplicateOptionsDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Asks for the options before the scan. The selection on OK, `None` on cancel.
    pub fn show(
        &self,
        request: DuplicateOptionsRequest,
        h_font: HFONT,
    ) -> anyhow::Result<Option<DuplicateOptions>> {
        let class_name = w!("NextFilerDuplicateOptionsDialog");
        let title_str = crate::fl!("duplicate-options-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            request,
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: s(DIALOG_CLIENT_WIDTH, dpi),
                height: s(DIALOG_CLIENT_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result.clone();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(names: &[&str], root: Option<&str>, mode: DuplicateMode) -> DuplicateOptionsRequest {
        DuplicateOptionsRequest {
            root_labels: vec!["C:\\a".into()],
            reference_names: names.iter().map(|s| s.to_string()).collect(),
            reference_search_root: root.map(String::from),
            initial_mode: mode,
            initial_filter: String::new(),
        }
    }

    #[test]
    fn validate_filter_rejects_dropped_tokens() {
        assert!(matches!(
            validate_filter("content:foo"),
            Err(FilterError::DroppedTokens(t)) if t == vec!["content"]
        ));
        assert!(matches!(
            validate_filter("in:C:\\x"),
            Err(FilterError::DroppedTokens(t)) if t == vec!["in"]
        ));
        assert!(!filter_error_text(&validate_filter("content:foo").unwrap_err()).is_empty());
    }

    /// A condition whose value cannot be read neither remains as a condition nor appears in
    /// `dropped`, so it is rejected specifically.
    /// Fails when: the `unreadable_condition_tokens` check is removed (`size:big` passes through as
    /// Ok, the filter is silently dropped, and the scan becomes wider).
    #[test]
    fn validate_filter_rejects_unreadable_values() {
        assert!(matches!(
            validate_filter("size:big"),
            Err(FilterError::UnreadableTokens(t)) if t == vec!["size:big"]
        ));
        assert!(matches!(
            validate_filter("*.log after:tomorrow"),
            Err(FilterError::UnreadableTokens(t)) if t == vec!["after:tomorrow"]
        ));
        assert!(!filter_error_text(&validate_filter("size:big").unwrap_err()).is_empty());
    }

    #[test]
    fn validate_filter_rejects_invalid_regex() {
        let e = validate_filter("m/[/").unwrap_err();
        assert!(
            matches!(e, FilterError::InvalidName(ref r) if !r.is_empty()),
            "{e:?}"
        );
        assert!(!filter_error_text(&e).is_empty());
    }

    #[test]
    fn empty_filter_means_no_filter() {
        assert_eq!(validate_filter(""), Ok(()));
        assert_eq!(validate_filter("  "), Ok(()));
        assert_eq!(validate_filter("*.txt size:>1KB"), Ok(()));
    }

    #[test]
    fn reference_mode_unavailable_without_names_or_search_root() {
        assert!(reference_mode_available(&req(
            &["a"],
            Some("D:\\"),
            DuplicateMode::All
        )));
        assert!(!reference_mode_available(&req(
            &[],
            Some("D:\\"),
            DuplicateMode::All
        )));
        assert!(!reference_mode_available(&req(
            &["a"],
            None,
            DuplicateMode::All
        )));
    }

    #[test]
    fn effective_initial_mode_falls_back_to_all() {
        assert_eq!(
            effective_initial_mode(&req(&[], Some("D:\\"), DuplicateMode::Reference)),
            DuplicateMode::All
        );
        assert_eq!(
            effective_initial_mode(&req(&["a"], None, DuplicateMode::Reference)),
            DuplicateMode::All
        );
        assert_eq!(
            effective_initial_mode(&req(&["a"], Some("D:\\"), DuplicateMode::Reference)),
            DuplicateMode::Reference
        );
        assert_eq!(
            effective_initial_mode(&req(&[], None, DuplicateMode::All)),
            DuplicateMode::All
        );
    }
}
