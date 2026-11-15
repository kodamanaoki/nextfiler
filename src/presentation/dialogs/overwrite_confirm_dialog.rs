//! Confirmation dialog for an overwrite conflict (extended in #801 to an Explorer-style
//! comparison UI).
//!
//! # Where it comes from
//!
//! Local → local copy/move is delegated to `IFileOperation`, and the OS's own conflict
//! confirmation (Replace / Skip / Compare info for both files) appears (#576). **This dialog
//! appears only on the routes that resolve the conflict by themselves** — the cross-FS streaming
//! copy, the same-FS transfer on Graph (SharePoint / OneDrive), and the same-server transfer on
//! WebDAV.
//!
//! # What it shows
//!
//! A name alone does not tell "which one is newer", so the size and modified date of the source
//! and the destination are placed side by side, and the newer / larger side is marked. The mark
//! is shown by **wording** ("newer", "larger") and color only assists it — in high contrast mode
//! arbitrary colors cannot be brought in (#905).
//!
//! Some file systems cannot supply a value, so a row that could not be obtained is left empty
//! (the row itself is always reserved so that the layout does not move).

use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetDlgCtrlID, GetDlgItem, HICON, MoveWindow, SM_CXICON, STM_SETICON, SendMessageW,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::job_ui::{ConflictInfo, ConflictSide};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, scale_to_dpi,
};
use crate::presentation::dialogs::dialog_theme;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;

/// The result of the overwrite operation the user chose.
///
/// The definition lives in the domain layer (`crate::domain::job_ui`); it is re-exported here to
/// keep the existing reference path.
pub use crate::domain::job_ui::OverwriteChoice;

const ID_HEADING: i32 = 101;
const ID_SKIP: i32 = 104;
const ID_KEEP_BOTH: i32 = 105;
const ID_APPLY_ALL: i32 = 106;

/// Control IDs of the source section (icon / heading / size / modified date).
const ID_SRC: SectionIds = SectionIds {
    icon: 110,
    title: 111,
    size: 112,
    modified: 113,
};
/// Control IDs of the destination section.
const ID_DEST: SectionIds = SectionIds {
    icon: 120,
    title: 121,
    size: 122,
    modified: 123,
};

struct SectionIds {
    icon: i32,
    title: i32,
    size: i32,
    modified: i32,
}

/// BM_GETCHECK: the message that gets the state of a check box
const BM_GETCHECK: u32 = 0x00F0;
/// BST_CHECKED: the checked state
const BST_CHECKED: isize = 1;

/// SS_EDITCONTROL: makes a STATIC treat `\n` as a line break.
const SS_EDITCONTROL: WINDOW_STYLE = WINDOW_STYLE(0x2000);
/// SS_ICON: makes a STATIC display an icon.
const SS_ICON: WINDOW_STYLE = WINDOW_STYLE(0x0003);
/// BS_AUTOCHECKBOX
const BS_AUTOCHECKBOX: WINDOW_STYLE = WINDOW_STYLE(3);
/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// Layout constants (at 96 DPI)
/// Width of this dialog. The common `DIALOG_WIDTH` (400) cannot fit four buttons in a row, and
/// since #2988 the four buttons each have the width their caption needs ([`button_width`]). 624
/// since the fr Keep both grew to 172 (#3020).
const DIALOG_WIDTH: i32 = 624;
const MARGIN: i32 = 16;
/// Height of the heading (2 lines). 36 → 40 (#2988): two lines of the dialog font did not fit.
const HEADING_HEIGHT: i32 = 40;
/// Bottom edge of the heading to top edge of the first section.
const HEADING_GAP: i32 = 12;
/// Gap between sections.
const SECTION_GAP: i32 = 10;
/// Height of one line inside a section.
const LINE_HEIGHT: i32 = 20;
/// Number of lines in a section (heading + size + modified date).
const SECTION_LINES: i32 = 3;
/// Right edge of the icon to left edge of the text.
const ICON_TEXT_GAP: i32 = 12;
const CONTENT_BUTTON_MARGIN: i32 = 12;
const CHECKBOX_TOP_MARGIN: i32 = 12;
const CHECKBOX_HEIGHT: i32 = 20;
const CHECKBOX_BUTTON_MARGIN: i32 = 12;
const BUTTON_TOP_MARGIN: i32 = 12;
const BUTTON_BOTTOM_MARGIN: i32 = 12;

// ============================================================
// Comparison (pure functions)
// ============================================================

/// Which of the two conflicting sides gets the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Source,
    Dest,
}

/// The side with the newer modified date. `None` (no mark) when either is missing or the times
/// are "the same".
///
/// **The width of "the same time" is decided by [`ConflictInfo::timestamp_tolerance`]** (#1485).
/// Marking a difference caused by the 2-second granularity of FAT/exFAT or by rounding in a cloud
/// round trip as "newer" would show misleading material every time the user decides whether to
/// overwrite a file with identical content. The judgment itself has a single source in
/// [`TimestampTolerance::is_newer`](crate::domain::timestamp_tolerance::TimestampTolerance::is_newer),
/// which makes it the same rule as the comparison mark (#861) and folder sync (#940).
pub(crate) fn newer_side(info: &ConflictInfo) -> Option<Side> {
    let (a, b) = (info.source.modified, info.dest.modified);
    let tolerance = info.timestamp_tolerance;
    if tolerance.is_newer(a, b) {
        Some(Side::Source)
    } else if tolerance.is_newer(b, a) {
        Some(Side::Dest)
    } else {
        None
    }
}

/// The larger side. `None` when either is missing or the sizes are equal.
pub(crate) fn larger_side(info: &ConflictInfo) -> Option<Side> {
    let (a, b) = (info.source.size?, info.dest.size?);
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => Some(Side::Source),
        std::cmp::Ordering::Less => Some(Side::Dest),
        std::cmp::Ordering::Equal => None,
    }
}

/// The one line "Size: 1.2 MB (larger)". `None` for a side whose size cannot be obtained (the row
/// is left empty).
pub(crate) fn size_line(side: &ConflictSide, marked: bool) -> Option<String> {
    let value = crate::presentation::utils::format_size(side.size?);
    Some(with_marker(
        crate::fl!("confirmation-overwrite-size", value = value),
        marked.then(|| crate::fl!("confirmation-overwrite-marker-larger")),
    ))
}

/// The one line "Modified: 2026/07/31 10:00 (newer)". The format matches the list and the
/// preview.
pub(crate) fn modified_line(side: &ConflictSide, marked: bool) -> Option<String> {
    let dt: chrono::DateTime<chrono::Local> = side.modified?.into();
    Some(with_marker(
        crate::fl!(
            "confirmation-overwrite-modified",
            value = dt.format("%Y/%m/%d %H:%M").to_string()
        ),
        marked.then(|| crate::fl!("confirmation-overwrite-marker-newer")),
    ))
}

fn with_marker(text: String, marker: Option<String>) -> String {
    match marker {
        Some(m) => crate::fl!("confirmation-overwrite-marked", text = text, marker = m),
        None => text,
    }
}

/// The body of the heading (2 lines).
///
/// What it names is **the real item at the destination** (#1186). The subject of `"X" already
/// exists at the destination.` is the file that is there, so putting the source's name would make
/// the sentence itself false — when `Test.txt` is copied to Box and hits `tèst.txt`, there is no
/// `Test.txt` at the destination.
pub(crate) fn heading_text(conflict: &ConflictInfo) -> String {
    crate::fl!(
        "confirmation-overwrite-message",
        name = safe_name(conflict.dest_name())
    )
}

/// The name shown on screen (#1987). Bidirectional control characters are expanded to the
/// `<U+202E>` spelling.
///
/// **It is not passed through for [`SectionSpec::name`], which looks up the icon.** That one is
/// the material handed to `SHGetFileInfoW` to resolve the type icon, and expanding the spelling
/// would put another string in front of the extension. What is expanded here is only **the
/// sentence on which the user decides whether to overwrite**.
fn safe_name(name: &str) -> String {
    crate::domain::suspicious_name::display_safe(name).into_owned()
}

/// The heading of a section. The real name is appended only when the names differ because of
/// folding (#1186).
///
/// For an ordinary same-name conflict (the great majority) it shows only "Source" and
/// "Destination (existing)" as before. Appending the name every time would merely repeat in the
/// heading that the names match.
pub(crate) fn section_title(label: String, name: &str, differ: bool) -> String {
    if differ {
        crate::fl!(
            "confirmation-overwrite-section-named",
            label = label,
            name = safe_name(name)
        )
    } else {
        label
    }
}

// ============================================================
// Layout
// ============================================================

/// Height of one section. The larger of the two is taken so that nothing is cut off even at a
/// DPI where the icon is taller than the sum of the lines.
fn section_height(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    (scale(LINE_HEIGHT) * SECTION_LINES).max(icon_size)
}

/// Top edge of the `index`-th section (0 = source, 1 = destination).
fn section_y(index: i32, icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(MARGIN + HEADING_HEIGHT + HEADING_GAP)
        + index * (section_height(icon_size, scale) + scale(SECTION_GAP))
}

fn text_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(MARGIN) + icon_size + scale(ICON_TEXT_GAP)
}

fn text_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - text_x(icon_size, scale) - scale(MARGIN)
}

fn heading_width(scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH - MARGIN * 2)
}

fn calc_content_bottom(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    section_y(1, icon_size, scale) + section_height(icon_size, scale)
}

fn calc_checkbox_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_content_bottom(icon_size, scale) + scale(CHECKBOX_TOP_MARGIN)
}

fn calc_button_area_top(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    if multi {
        calc_checkbox_y(icon_size, scale) + scale(CHECKBOX_HEIGHT) + scale(CHECKBOX_BUTTON_MARGIN)
    } else {
        calc_content_bottom(icon_size, scale) + scale(CONTENT_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_button_area_top(icon_size, multi, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

/// The button order (from the left) when "Apply to all remaining files" is shown. When it is not
/// shown, Skip is dropped.
fn button_ids(multi: bool) -> Vec<i32> {
    use crate::presentation::constants::id as const_id;
    if multi {
        vec![const_id::ID_OK, ID_SKIP, ID_KEEP_BOTH, const_id::ID_CANCEL]
    } else {
        // For a single item, "Skip" and "Cancel" give the same result, so Skip is not shown (as
        // before).
        vec![const_id::ID_OK, ID_KEEP_BOTH, const_id::ID_CANCEL]
    }
}

/// The width of a button (at 96 DPI) (#2988). Each caption gets what it needs in the longest
/// catalog; pinned by `overwrite_confirm_text_fits_every_catalog`. Keep both is 172 for the fr
/// caption (#3020).
fn button_width(id: i32) -> i32 {
    use crate::presentation::constants::id as const_id;
    match id {
        const_id::ID_OK => 150,
        ID_SKIP => 140,
        ID_KEEP_BOTH => 172,
        _ => BUTTON_WIDTH,
    }
}

/// The widths of the buttons of `ids`, in the same order.
fn button_widths(ids: &[i32]) -> Vec<i32> {
    ids.iter().map(|&id| button_width(id)).collect()
}

/// The label of a button.
///
/// The point is not to use the common "OK" for `ID_OK`: in a dialog with three or four choices it
/// does not convey the result of pressing it.
fn button_label(id: i32) -> String {
    use crate::presentation::constants::id as const_id;
    match id {
        const_id::ID_OK => crate::fl!("confirmation-overwrite-overwrite"),
        ID_SKIP => crate::fl!("confirmation-overwrite-skip"),
        ID_KEEP_BOTH => crate::fl!("confirmation-overwrite-keep-both"),
        _ => crate::fl!("common-cancel"),
    }
}

// ============================================================
// Icon
// ============================================================

/// Gets a shell icon from just the name (extension) and the kind.
///
/// `SHGFI_USEFILEATTRIBUTES` is set, so no real entity is needed — an item that is not local, such
/// as one inside the cloud or an archive, gets the same picture. The caller must `DestroyIcon` the
/// return value.
fn shell_icon(name: &str, is_dir: bool, size: i32) -> Option<HICON> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
    };
    use windows::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_ICON, LR_COPYDELETEORG};
    use windows::core::{HSTRING, PCWSTR};

    unsafe {
        let name_w = HSTRING::from(name);
        let mut info: SHFILEINFOW = std::mem::zeroed();
        let attrs = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        let ok = SHGetFileInfoW(
            PCWSTR(name_w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs.0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        // It comes back at a fixed 32px, so recreate it to match the DPI. `LR_COPYDELETEORG`
        // deletes the original, so there is no double free (the `hIcon` obtained here is owned,
        // not a shared icon).
        let handle = windows::Win32::Foundation::HANDLE(info.hIcon.0);
        match CopyImage(handle, IMAGE_ICON, size, size, LR_COPYDELETEORG) {
            Ok(resized) => Some(HICON(resized.0)),
            // If it cannot be recreated, use the original size as it is.
            Err(_) => Some(info.hIcon),
        }
    }
}

// ============================================================
// The dialog itself
// ============================================================

/// Everything needed to build one section.
struct SectionSpec<'a> {
    ids: &'a SectionIds,
    title: String,
    side: &'a ConflictSide,
    /// The file name of **this side** (used to resolve the icon). In a conflict detected through
    /// folding, it differs between the source and the destination (#1186).
    name: &'a str,
    /// Whether this side wins on size.
    larger: bool,
    /// Whether this side wins on modified date.
    newer: bool,
    /// 0 = source, 1 = destination.
    index: i32,
}

/// Builds the material for the two sections, source and destination, including the comparison
/// result.
fn section_specs(conflict: &ConflictInfo) -> Vec<SectionSpec<'_>> {
    let larger = larger_side(conflict);
    let newer = newer_side(conflict);
    let differ = conflict.names_differ();
    [Side::Source, Side::Dest]
        .into_iter()
        .enumerate()
        .map(|(index, which)| {
            let name = section_name(conflict, which);
            SectionSpec {
                ids: match which {
                    Side::Source => &ID_SRC,
                    Side::Dest => &ID_DEST,
                },
                title: section_title(
                    match which {
                        Side::Source => crate::fl!("confirmation-overwrite-source"),
                        Side::Dest => crate::fl!("confirmation-overwrite-dest"),
                    },
                    name,
                    differ,
                ),
                side: match which {
                    Side::Source => &conflict.source,
                    Side::Dest => &conflict.dest,
                },
                name,
                larger: larger == Some(which),
                newer: newer == Some(which),
                index: index as i32,
            }
        })
        .collect()
}

/// The real name of that side. In a conflict detected through folding it differs between the two
/// sides (#1186).
fn section_name(conflict: &ConflictInfo, which: Side) -> &str {
    match which {
        Side::Source => &conflict.name,
        Side::Dest => conflict.dest_name(),
    }
}

struct DialogState {
    result: OverwriteChoice,
    conflict: ConflictInfo,
    h_font: HFONT,
    owned_font: Option<HFONT>, // Font created on a DPI change (released in on_destroy)
    show_checkbox: bool,
    icon_size: i32,
    /// The HICONs handed over with STM_SETICON. Released in `on_destroy`.
    icons: Vec<HICON>,
    /// Control IDs of the labels to emphasize (the newer / larger side).
    emphasis_ids: Vec<i32>,
    dpi: u32,
}

impl DialogState {
    /// If control `id` is to be emphasized, returns the emphasis color of the palette passed in.
    ///
    /// The point is to **receive the palette as an argument**. If `dialog_theme::palette_for` were
    /// called again here, a plain STATIC has no mode burned in at creation time, so it would fall
    /// back to the current system setting, and when the theme is switched while the dialog is open
    /// only the emphasized text would move to a different palette (PR#1149 review finding).
    fn emphasis_color(&self, id: i32, palette: &dialog_theme::DialogPalette) -> Option<COLORREF> {
        self.emphasis_ids.contains(&id).then_some(palette.emphasis)
    }

    /// Decides the label IDs to emphasize from the conflict information.
    fn emphasis_ids(conflict: &ConflictInfo) -> Vec<i32> {
        let mut ids = Vec::new();
        match larger_side(conflict) {
            Some(Side::Source) => ids.push(ID_SRC.size),
            Some(Side::Dest) => ids.push(ID_DEST.size),
            None => {}
        }
        match newer_side(conflict) {
            Some(Side::Source) => ids.push(ID_SRC.modified),
            Some(Side::Dest) => ids.push(ID_DEST.modified),
            None => {}
        }
        ids
    }

    /// Creates one section (icon + heading + size + modified date).
    unsafe fn create_section(
        window: HWND,
        spec: &SectionSpec,
        icon_size: i32,
        dpi: u32,
    ) -> anyhow::Result<Option<HICON>> {
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let top = section_y(spec.index, icon_size, &scale);
        let x = text_x(icon_size, &scale);
        let w = text_width(icon_size, &scale);
        let line_h = scale(LINE_HEIGHT);

        let icon = ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | SS_ICON)
            .rect_raw(scale(MARGIN), top, icon_size, icon_size)
            .id(spec.ids.icon)
            .build()?;
        let hicon = shell_icon(
            &crate::infrastructure::system_icon::icon_lookup_name(spec.name, spec.side.subkind),
            spec.side.is_dir,
            icon_size,
        );
        if let Some(h) = hicon {
            unsafe {
                SendMessageW(
                    icon,
                    STM_SETICON,
                    Some(windows::Win32::Foundation::WPARAM(h.0 as usize)),
                    None,
                );
            }
        }

        // A row that could not be obtained is placed as an empty string. Removing the row itself
        // would shrink the layout on one side only.
        for (row, (id, text)) in [
            (spec.ids.title, spec.title.to_string()),
            (
                spec.ids.size,
                size_line(spec.side, spec.larger).unwrap_or_default(),
            ),
            (
                spec.ids.modified,
                modified_line(spec.side, spec.newer).unwrap_or_default(),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(x, top + row as i32 * line_h, w, line_h)
                .id(id)
                .build()?;
        }

        Ok(hicon)
    }

    unsafe fn create_controls(
        window: HWND,
        conflict: &ConflictInfo,
        h_font: HFONT,
        show_checkbox: bool,
        dpi: u32,
    ) -> anyhow::Result<(i32, Vec<HICON>)> {
        use crate::presentation::constants::id as const_id;
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };

        // Heading (SS_EDITCONTROL makes it treat `\n` as a line break)
        ControlBuilder::new(window, dpi)
            .text(&heading_text(conflict))
            .style(WS_CHILD | WS_VISIBLE | SS_EDITCONTROL)
            .rect_raw(
                scale(MARGIN),
                scale(MARGIN),
                heading_width(&scale),
                scale(HEADING_HEIGHT),
            )
            .id(ID_HEADING)
            .build()?;

        let mut icons = Vec::new();
        for spec in section_specs(conflict) {
            icons.extend(unsafe { Self::create_section(window, &spec, icon_size, dpi) }?);
        }

        // "Apply to all remaining files" check box (only for a multi-file operation)
        if show_checkbox {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::fl!("confirmation-overwrite-apply-to-all"))
                .style(WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX)
                .rect_raw(
                    scale(MARGIN),
                    calc_checkbox_y(icon_size, &scale),
                    heading_width(&scale),
                    scale(CHECKBOX_HEIGHT),
                )
                .id(ID_APPLY_ALL)
                .build()?;
        }

        let button_y =
            calc_button_area_top(icon_size, show_checkbox, &scale) + scale(BUTTON_TOP_MARGIN);
        let ids = button_ids(show_checkbox);
        let x_positions =
            DialogHelper::right_aligned_button_xs(scale(DIALOG_WIDTH), &button_widths(&ids), dpi);
        let btn_h = scale(BUTTON_HEIGHT);

        // All the buttons are created here. The common `create_ok_cancel_buttons` is not used —
        // in a dialog with three or four choices the default label "OK" does not tell what will
        // happen (confirmed on a real machine). Not using the helper does not drop them from the
        // Tab order — `ControlBuilder` sets `WS_TABSTOP` from the class (#1665 / #1682). The arrow
        // keys move only within the band (the second and later buttons declare that they belong
        // to the same group; #1697).
        for (i, id) in ids.iter().enumerate() {
            // The default button (fired by Enter) is Overwrite.
            let style = if *id == const_id::ID_OK {
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON
            } else {
                WS_CHILD | WS_VISIBLE
            };
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&button_label(*id))
                .style(style)
                .rect_raw(x_positions[i], button_y, scale(button_width(*id)), btn_h)
                .id(*id);
            if i == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &font_target_ids(show_checkbox), h_font);

        Ok((icon_size, icons))
    }

    fn is_apply_all_checked(window: HWND) -> bool {
        unsafe {
            GetDlgItem(Some(window), ID_APPLY_ALL)
                .ok()
                .is_some_and(|ctrl| {
                    SendMessageW(
                        ctrl,
                        BM_GETCHECK,
                        Some(windows::Win32::Foundation::WPARAM(0)),
                        Some(windows::Win32::Foundation::LPARAM(0)),
                    )
                    .0 == BST_CHECKED
                })
        }
    }
}

/// The set of control IDs the font is applied to (the icons are excluded).
fn font_target_ids(show_checkbox: bool) -> Vec<i32> {
    use crate::presentation::constants::id as const_id;
    let mut ids = vec![
        ID_HEADING,
        ID_SRC.title,
        ID_SRC.size,
        ID_SRC.modified,
        ID_DEST.title,
        ID_DEST.size,
        ID_DEST.modified,
        ID_KEEP_BOTH,
        const_id::ID_OK,
        const_id::ID_CANCEL,
    ];
    if show_checkbox {
        ids.push(ID_APPLY_ALL);
        ids.push(ID_SKIP);
    }
    ids
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (conflict, h_font, show_checkbox, dpi) = (
            self.conflict.clone(),
            self.h_font,
            self.show_checkbox,
            self.dpi,
        );
        match unsafe { Self::create_controls(window, &conflict, h_font, show_checkbox, dpi) } {
            Ok((icon_size, icons)) => {
                self.icon_size = icon_size;
                self.icons = icons;
                LRESULT(0)
            }
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                LRESULT(-1)
            }
        }
    }

    fn ctl_text_color(&self, ctl: HWND, palette: &dialog_theme::DialogPalette) -> Option<COLORREF> {
        self.emphasis_color(unsafe { GetDlgCtrlID(ctl) }, palette)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let scale = |v: i32| scale_to_dpi(v, new_dpi);
        let new_icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, new_dpi) };
        self.icon_size = new_icon_size;

        unsafe {
            // Move the dialog itself to the suggested size and position
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // Recreate the font at the new DPI size and apply it to all controls
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                if let Some(old) = self.owned_font.take() {
                    let _ = DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &font_target_ids(self.show_checkbox),
                    new_font,
                );
            }

            // Reposition the heading
            if let Ok(heading) = GetDlgItem(Some(window), ID_HEADING) {
                let _ = MoveWindow(
                    heading,
                    scale(MARGIN),
                    scale(MARGIN),
                    heading_width(&scale),
                    scale(HEADING_HEIGHT),
                    true,
                );
            }

            // Reload the icons at the new DPI size and reposition the sections
            let old_icons = std::mem::take(&mut self.icons);
            for (index, (ids, which)) in [(&ID_SRC, Side::Source), (&ID_DEST, Side::Dest)]
                .into_iter()
                .enumerate()
            {
                let index = index as i32;
                let top = section_y(index, new_icon_size, &scale);
                let side = match which {
                    Side::Source => &self.conflict.source,
                    Side::Dest => &self.conflict.dest,
                };
                // The icon is looked up from the real name of that side (#1186). The difference
                // introduced by folding does not change the extension, so the picture is the same,
                // but the name and the source of the picture are kept from disagreeing.
                let name = section_name(&self.conflict, which);
                if let Ok(icon_ctrl) = GetDlgItem(Some(window), ids.icon) {
                    if let Some(h) = shell_icon(
                        &crate::infrastructure::system_icon::icon_lookup_name(name, side.subkind),
                        side.is_dir,
                        new_icon_size,
                    ) {
                        SendMessageW(
                            icon_ctrl,
                            STM_SETICON,
                            Some(windows::Win32::Foundation::WPARAM(h.0 as usize)),
                            None,
                        );
                        self.icons.push(h);
                    }
                    let _ = MoveWindow(
                        icon_ctrl,
                        scale(MARGIN),
                        top,
                        new_icon_size,
                        new_icon_size,
                        true,
                    );
                }
                let x = text_x(new_icon_size, &scale);
                let w = text_width(new_icon_size, &scale);
                let line_h = scale(LINE_HEIGHT);
                for (row, id) in [ids.title, ids.size, ids.modified].into_iter().enumerate() {
                    if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                        let _ = MoveWindow(ctrl, x, top + row as i32 * line_h, w, line_h, true);
                    }
                }
            }
            // Release the old icons that have been replaced (STM_SETICON does not transfer
            // ownership).
            for icon in old_icons {
                let _ = DestroyIcon(icon);
            }

            // Reposition the check box
            if self.show_checkbox
                && let Ok(cb) = GetDlgItem(Some(window), ID_APPLY_ALL)
            {
                let _ = MoveWindow(
                    cb,
                    scale(MARGIN),
                    calc_checkbox_y(new_icon_size, &scale),
                    heading_width(&scale),
                    scale(CHECKBOX_HEIGHT),
                    true,
                );
            }

            // Reposition the buttons
            let button_y = calc_button_area_top(new_icon_size, self.show_checkbox, &scale)
                + scale(BUTTON_TOP_MARGIN);
            let btn_h = scale(BUTTON_HEIGHT);
            let ids = button_ids(self.show_checkbox);
            let x_positions = DialogHelper::right_aligned_button_xs(
                scale(DIALOG_WIDTH),
                &button_widths(&ids),
                new_dpi,
            );
            for (i, id) in ids.iter().enumerate() {
                if let Ok(btn) = GetDlgItem(Some(window), *id) {
                    let _ = MoveWindow(
                        btn,
                        x_positions[i],
                        button_y,
                        scale(button_width(*id)),
                        btn_h,
                        true,
                    );
                }
            }

            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        // So as not to destroy an icon before its child, detach it from the STATIC first and then
        // release it (`STM_SETICON` does not transfer ownership, so releasing is our
        // responsibility).
        for ids in [&ID_SRC, &ID_DEST] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ids.icon) } {
                unsafe {
                    SendMessageW(
                        ctrl,
                        STM_SETICON,
                        Some(windows::Win32::Foundation::WPARAM(0)),
                        None,
                    );
                }
            }
        }
        for icon in std::mem::take(&mut self.icons) {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        // Clicking the check box only changes its state and does not close the dialog
        if id == ID_APPLY_ALL {
            return LRESULT(0);
        }
        let apply_all = self.show_checkbox && Self::is_apply_all_checked(window);
        self.result = match id {
            const_id::ID_OK => {
                if apply_all {
                    OverwriteChoice::OverwriteAll
                } else {
                    OverwriteChoice::Overwrite
                }
            }
            ID_SKIP => {
                if apply_all {
                    OverwriteChoice::SkipAll
                } else {
                    OverwriteChoice::Skip
                }
            }
            ID_KEEP_BOTH => {
                if apply_all {
                    OverwriteChoice::KeepBothAll
                } else {
                    OverwriteChoice::KeepBoth
                }
            }
            _ => OverwriteChoice::Cancel,
        };
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| scale_to_dpi(v, self.dpi);
        Some(calc_button_area_top(
            self.icon_size,
            self.show_checkbox,
            &scale,
        ))
    }
}

pub struct OverwriteConfirmDialog {
    parent: HWND,
}

impl OverwriteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the overwrite confirmation dialog.
    ///
    /// - `conflict`: the conflicting file name and the comparison material for the source and the
    ///   destination
    /// - `show_all_buttons`: `true` during a multi-file operation (shows "Apply to all remaining
    ///   files" and Skip)
    pub fn show(
        &self,
        conflict: &ConflictInfo,
        h_font: HFONT,
        show_all_buttons: bool,
    ) -> OverwriteChoice {
        let class_name = w!("NextFilerOverwriteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(icon_size, show_all_buttons, &scale);

        // If h_font is null, create the default dialog font (Body 14px) to match the other dialogs
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = if let Some(f) = &initial_font {
            *f
        } else {
            h_font
        };

        let show_checkbox = show_all_buttons;
        let state = Rc::new(RefCell::new(DialogState {
            result: OverwriteChoice::Cancel,
            emphasis_ids: DialogState::emphasis_ids(conflict),
            conflict: conflict.clone(),
            h_font: effective_font,
            owned_font: None, // Only a font created on a DPI change is managed here
            show_checkbox,
            icon_size: 0,      // Updated in on_create
            icons: Vec::new(), // Updated in on_create
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("confirmation-overwrite-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: scale(DIALOG_WIDTH),
                height: dialog_height,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return OverwriteChoice::Cancel;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        // Release the initial font created in show()
        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// Starts Fluent for the tests that look at the wording itself.
    ///
    /// While it is uninitialized, `fl!` returns the message ID as it is, so `{$name}` is not
    /// expanded and "which name was put in" cannot be checked (it would compare IDs with each
    /// other and always pass). The locale is left to the environment, but what is checked is the
    /// **name** that was inserted, so it works for either ja or en.
    fn setup() {
        crate::tests::i18n::init_i18n();
    }

    fn side(size: Option<u64>, secs_from_epoch: Option<u64>) -> ConflictSide {
        ConflictSide {
            size,
            modified: secs_from_epoch.map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
            is_dir: false,
            subkind: None,
        }
    }

    #[test]
    fn newer_side_prefers_the_later_timestamp() {
        let info = ConflictInfo::new("a.txt", side(None, Some(200)), side(None, Some(100)));
        assert_eq!(newer_side(&info), Some(Side::Source));
        let info = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(200)));
        assert_eq!(newer_side(&info), Some(Side::Dest));
    }

    #[test]
    fn newer_side_is_none_when_equal_or_missing() {
        // Neither of two equal times is "newer". If either side is missing, they cannot be
        // compared.
        let equal = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(100)));
        assert_eq!(newer_side(&equal), None);
        let missing = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, None));
        assert_eq!(newer_side(&missing), None);
    }

    /// The mark is put only on a difference that **exceeds** the tolerance (#1485).
    ///
    /// With the default (2 seconds) a 1-second difference gets no mark, and when `0` is set the
    /// same 1-second difference gets a mark — **both directions** are checked because
    /// `newer_side` calls `is_newer` twice (forward and reverse), and a test that looks only at
    /// the forward direction stays green even if only one side is passed through the tolerance.
    #[test]
    fn the_newer_marker_follows_the_tolerance() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        // The default of 2 seconds. A 1-second difference marks neither side.
        let within = ConflictInfo::new("a.txt", side(None, Some(101)), side(None, Some(100)));
        assert_eq!(newer_side(&within), None);
        let within_dest = ConflictInfo::new("a.txt", side(None, Some(100)), side(None, Some(101)));
        assert_eq!(newer_side(&within_dest), None);

        // When strict comparison is set, the same 1-second difference gets a mark.
        let strict = within
            .clone()
            .with_timestamp_tolerance(TimestampTolerance::STRICT);
        assert_eq!(newer_side(&strict), Some(Side::Source));
        let strict_dest = within_dest
            .clone()
            .with_timestamp_tolerance(TimestampTolerance::STRICT);
        assert_eq!(newer_side(&strict_dest), Some(Side::Dest));

        // Beyond the tolerance, the mark is put even with the default.
        let beyond = ConflictInfo::new("a.txt", side(None, Some(103)), side(None, Some(100)));
        assert_eq!(newer_side(&beyond), Some(Side::Source));
    }

    #[test]
    fn larger_side_prefers_the_bigger_size() {
        let info = ConflictInfo::new("a.txt", side(Some(20), None), side(Some(10), None));
        assert_eq!(larger_side(&info), Some(Side::Source));
        let info = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(20), None));
        assert_eq!(larger_side(&info), Some(Side::Dest));
    }

    #[test]
    fn larger_side_is_none_when_equal_or_missing() {
        let equal = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(10), None));
        assert_eq!(larger_side(&equal), None);
        // A folder has no `size` (`ConflictSide::of` makes it `None`).
        let missing = ConflictInfo::new("a.txt", side(Some(10), None), side(None, None));
        assert_eq!(larger_side(&missing), None);
    }

    #[test]
    fn lines_are_omitted_when_the_value_is_missing() {
        // The row of a field that could not be obtained is empty (the row itself stays so that the
        // layout does not move).
        assert!(size_line(&side(None, None), false).is_none());
        assert!(modified_line(&side(None, None), false).is_none());
        assert!(size_line(&side(Some(1), None), false).is_some());
        assert!(modified_line(&side(None, Some(1)), false).is_some());
    }

    #[test]
    fn emphasis_targets_only_the_winning_labels() {
        // When the larger one is the source and the newer one is the destination, only those
        // respective rows are emphasized.
        let info = ConflictInfo::new(
            "a.txt",
            side(Some(20), Some(100)),
            side(Some(10), Some(200)),
        );
        let ids = DialogState::emphasis_ids(&info);
        assert!(ids.contains(&ID_SRC.size));
        assert!(ids.contains(&ID_DEST.modified));
        assert!(!ids.contains(&ID_DEST.size));
        assert!(!ids.contains(&ID_SRC.modified));
    }

    #[test]
    fn emphasis_is_empty_without_comparable_metadata() {
        assert!(DialogState::emphasis_ids(&ConflictInfo::named("a.txt")).is_empty());
    }

    /// The minimal state just for trying `emphasis_color` (no window is created).
    fn state_for(conflict: &ConflictInfo) -> DialogState {
        DialogState {
            result: OverwriteChoice::Cancel,
            emphasis_ids: DialogState::emphasis_ids(conflict),
            conflict: conflict.clone(),
            h_font: HFONT(std::ptr::null_mut()),
            owned_font: None,
            show_checkbox: false,
            icon_size: 0,
            icons: Vec::new(),
            dpi: 96,
        }
    }

    #[test]
    fn the_emphasis_color_comes_from_the_palette_it_is_given() {
        // The palette passed in must be used as it is. If the implementation went back to calling
        // `palette_for` again here, a plain STATIC has no mode burned in, so it would fall back to
        // the current system setting, and when the theme is switched while the dialog is open only
        // the emphasized text would move to a different palette (PR#1149 review finding).
        let info = ConflictInfo::new(
            "a.txt",
            side(Some(20), Some(100)),
            side(Some(10), Some(200)),
        );
        let state = state_for(&info);

        // Whichever of the dark and light palettes is passed, the emphasis color of that palette
        // must be returned.
        for is_dark in [true, false] {
            let palette = dialog_theme::palette_of(is_dark);
            assert_eq!(
                state.emphasis_color(ID_SRC.size, &palette),
                Some(palette.emphasis),
                "is_dark={is_dark}: the larger side is emphasized"
            );
            assert_eq!(
                state.emphasis_color(ID_DEST.modified, &palette),
                Some(palette.emphasis),
                "is_dark={is_dark}: the newer side is emphasized"
            );
            // The losing rows, and rows that are not emphasis targets at all (heading, icon),
            // keep the default color.
            assert_eq!(state.emphasis_color(ID_DEST.size, &palette), None);
            assert_eq!(state.emphasis_color(ID_SRC.modified, &palette), None);
            assert_eq!(state.emphasis_color(ID_HEADING, &palette), None);
        }
    }

    /// A conflict detected through folding (Box's `Test.txt` → `tèst.txt`, #1186).
    fn folded() -> ConflictInfo {
        ConflictInfo::new("Test.txt", side(Some(10), None), side(Some(20), None))
            .with_dest_name("tèst.txt")
    }

    #[test]
    fn each_section_carries_its_own_name() {
        // In a conflict detected through folding, the spelling of the name differs between the
        // source and the destination. If the same name were put in both sections, the name of the
        // file that is lost by the overwrite (`tèst.txt`) would appear nowhere.
        setup();
        let info = folded();
        let specs = section_specs(&info);
        assert_eq!(
            specs[0].name, "Test.txt",
            "the source is the name being written"
        );
        assert_eq!(
            specs[1].name, "tèst.txt",
            "the destination is the name of the existing item"
        );
        // The real name is also in the heading (it must not end up used only for resolving the
        // icon).
        assert!(specs[0].title.contains("Test.txt"), "{}", specs[0].title);
        assert!(specs[1].title.contains("tèst.txt"), "{}", specs[1].title);
        // Detecting a mix-up: neither brings in the name of the other side.
        assert!(!specs[0].title.contains("tèst.txt"));
        assert!(!specs[1].title.contains("Test.txt"));
    }

    #[test]
    fn a_plain_conflict_keeps_the_bare_section_titles() {
        // An ordinary conflict whose names matched without folding looks unchanged (the heading
        // naming it once is enough).
        setup();
        let plain = ConflictInfo::new("a.txt", side(Some(10), None), side(Some(20), None))
            .with_dest_name("a.txt");
        for info in [plain, ConflictInfo::named("a.txt")] {
            let specs = section_specs(&info);
            assert_eq!(specs[0].title, crate::fl!("confirmation-overwrite-source"));
            assert_eq!(specs[1].title, crate::fl!("confirmation-overwrite-dest"));
        }
    }

    #[test]
    fn the_heading_names_what_actually_sits_at_the_destination() {
        // The X in `"X" already exists at the destination.` is the real item at the destination.
        // Putting the source's name would name a file that does not exist in that folder (the very
        // symptom of #1186).
        setup();
        let heading = heading_text(&folded());
        assert!(heading.contains("tèst.txt"), "{heading}");
        assert!(!heading.contains("Test.txt"), "{heading}");
        // On a route where the real name could not be obtained, it asks with a single name as
        // before.
        assert!(heading_text(&ConflictInfo::named("a.txt")).contains("a.txt"));
    }

    /// #1987: Expands bidirectional control characters in the sentence that asks whether to
    /// overwrite.
    ///
    /// This is **the last screen on which the user decides whether to allow the overwrite**, and
    /// if `photo\u{202E}gnp.exe` could be read as "overwrite `photoexe.png`?", the warning that the
    /// color coding (#1372) showed in the list would be nullified here. [`SectionSpec::name`],
    /// which is used to resolve the icon, is not expanded (it is the material handed to
    /// `SHGetFileInfoW`, so it stays the real name) — both are checked in one test.
    #[test]
    fn the_confirmation_text_opens_bidi_controls() {
        setup();
        let info = ConflictInfo::named("photo\u{202E}gnp.exe");

        let heading = heading_text(&info);
        assert!(heading.contains("photo<U+202E>gnp.exe"), "{heading}");
        assert!(!heading.contains('\u{202E}'), "a control character remains");

        let named = section_title("コピー先".to_string(), "photo\u{202E}gnp.exe", true);
        assert!(named.contains("photo<U+202E>gnp.exe"), "{named}");

        let specs = section_specs(&info);
        assert_eq!(
            specs[0].name, "photo\u{202E}gnp.exe",
            "even the name passed for resolving the icon is expanded"
        );
    }

    #[test]
    fn skip_is_offered_only_for_multi_item_operations() {
        // For a single item, Skip and Cancel give the same result, so Skip is not shown (the
        // existing behavior).
        assert!(!button_ids(false).contains(&ID_SKIP));
        assert!(button_ids(true).contains(&ID_SKIP));
        // "Keep both" is meaningful even for a single item, so it is always shown (#801).
        assert!(button_ids(false).contains(&ID_KEEP_BOTH));
        assert!(button_ids(true).contains(&ID_KEEP_BOTH));
    }

    #[test]
    fn the_primary_button_says_what_it_does() {
        crate::tests::i18n::init_i18n();
        // A finding confirmed on a real machine: in a dialog with three or four choices, the
        // default label "OK" does not convey the result of pressing it. The primary button must
        // be "Overwrite".
        let primary = button_label(crate::presentation::constants::id::ID_OK);
        assert_ne!(primary, crate::fl!("common-ok"));
        assert_eq!(primary, crate::fl!("confirmation-overwrite-overwrite"));
        // Every button in the row has a label (a miss would show a blank button).
        for id in button_ids(true) {
            assert!(
                !button_label(id).is_empty(),
                "the label of id={id} is empty"
            );
        }
    }

    #[test]
    fn every_button_fits_the_dialog_width() {
        // Three buttons (a single item) and four (for a multiple selection) fit right-aligned,
        // without overlapping, at each DPI. If the left edge goes inside the margin, it is cut
        // off (#2988: each button has its own width now).
        for dpi in [96u32, 120, 144, 150, 192] {
            let scale = |v: i32| scale_to_dpi(v, dpi);
            for multi in [false, true] {
                let ids = button_ids(multi);
                let widths = button_widths(&ids);
                let xs = DialogHelper::right_aligned_button_xs(scale(DIALOG_WIDTH), &widths, dpi);
                assert!(
                    xs[0] >= scale(MARGIN),
                    "{dpi} DPI multi={multi}: the left edge is inside the margin: {xs:?}"
                );
                for i in 0..xs.len() - 1 {
                    assert!(
                        xs[i] + scale(widths[i]) <= xs[i + 1],
                        "{dpi} DPI multi={multi}: buttons {i} and {} overlap",
                        i + 1
                    );
                }
                assert!(
                    xs[xs.len() - 1] + scale(widths[widths.len() - 1]) <= scale(DIALOG_WIDTH),
                    "{dpi} DPI multi={multi}: the last button sticks out"
                );
            }
        }
    }

    /// Every caption fits the control that shows it, in every catalog (#2988): the heading, the
    /// buttons by id (the same widths the dialog uses), and the check box.
    #[test]
    fn overwrite_confirm_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_with_samples_fits_in_every_catalog,
        };

        // Each line of the heading has to stay on one line, with a name of about 30 characters.
        assert_label_with_samples_fits_in_every_catalog(
            "confirmation-overwrite-message",
            &[("name", "a-file-of-thirty-characters.txt")],
            heading_width(&|v| v),
            HEADING_HEIGHT,
        );
        for (key, id) in [
            (
                "confirmation-overwrite-overwrite",
                crate::presentation::constants::id::ID_OK,
            ),
            ("confirmation-overwrite-skip", ID_SKIP),
            ("confirmation-overwrite-keep-both", ID_KEEP_BOTH),
            (
                "common-cancel",
                crate::presentation::constants::id::ID_CANCEL,
            ),
        ] {
            assert_button_fits_in_every_catalog(key, button_width(id));
        }
        assert_check_fits_in_every_catalog(
            "confirmation-overwrite-apply-to-all",
            DIALOG_WIDTH - MARGIN * 2,
        );
    }

    /// The tallest variant (with the check box) still fits the work area of a small screen (about
    /// 545 logical px of client height at 1366x768 and 125%), so the buttons are not cut off
    /// (#2988: the heading got taller).
    #[test]
    fn overwrite_confirm_fits_small_work_area() {
        let identity = |v: i32| v;
        let height = calc_dialog_height(32, true, &identity);
        assert!(height <= 545, "{height} px tall");
    }

    /// A stand-in for the dialog for verification. Like the real one it is a plain window, not
    /// `#32770`, and `IsDialogMessageW` looks at the styles of the children rather than the
    /// class, so this is enough.
    fn host() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CLIPCHILDREN};
        use windows::core::PCWSTR;
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification window")
    }

    /// The same function `IsDialogMessageW` uses to decide the next control on Tab.
    fn next_tab_item(host: HWND, from: HWND) -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgTabItem;
        unsafe { GetNextDlgTabItem(host, Some(from), false) }.expect("cannot get the next tab item")
    }

    /// This dialog creates its buttons itself (there are three or four choices, so the label of
    /// the common helper cannot be used), so dropping `WS_TABSTOP` would not be caught by the
    /// helper's own check. It is measured independently (#1665).
    #[test]
    fn every_choice_is_reachable_by_tab() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let host = host();
        let conflict = ConflictInfo::named("a.txt");
        let (_, icons) = unsafe {
            DialogState::create_controls(host, &conflict, HFONT(std::ptr::null_mut()), true, 96)
        }
        .expect("cannot create the controls");

        let control = |id: i32| unsafe { GetDlgItem(Some(host), id) }.expect("no such control");

        // The cycle follows the creation order (Z order): "Apply to all remaining files" →
        // Overwrite → Skip → Keep both → Cancel.
        let mut ring = vec![control(ID_APPLY_ALL)];
        ring.extend(button_ids(true).into_iter().map(control));

        for (i, from) in ring.iter().enumerate() {
            let expected = ring[(i + 1) % ring.len()];
            assert_eq!(
                next_tab_item(host, *from),
                expected,
                "cannot move on from item {i} of the cycle (WS_TABSTOP is missing)"
            );
        }

        unsafe {
            for icon in icons {
                let _ = DestroyIcon(icon);
            }
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn the_dialog_grows_when_the_checkbox_is_shown() {
        let scale = |v: i32| v;
        let without = calc_dialog_height(32, false, &scale);
        let with = calc_dialog_height(32, true, &scale);
        assert!(with > without);
        // The button band is below the content (the band's fill does not cut into the body).
        assert!(calc_button_area_top(32, true, &scale) > calc_content_bottom(32, &scale));
    }
}
