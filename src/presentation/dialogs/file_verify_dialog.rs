//! The result dialog of file verification (#643 / #1240).
//!
//! It receives the computed [`FileHashEntry`] values, shows them in a list, and checks them on the
//! spot when an expected hash is pasted. Neither the computation nor the signature verification is
//! done here (`FileHashJob` has already finished them), so the dialog never freezes (signature
//! verification goes out to the network for the revocation check).
//!
//! **The list is "File / Item / Value"**, and lines up the hash values and the digital signature
//! (#1240) in the same table. It is not split into tabs or separate sections because the
//! verification of a distributed product is meant to be completed on 1 screen, because this code
//! base has no precedent of a tab control (and no record of it following the dark theme either,
//! #833), and because stretching the dialog vertically would be the same kind of failure as the
//! one #643 stepped on with the width (sticking out of the screen).
//!
//! **It is an independent dialog rather than a tab of the property sheet.** NextFiler's
//! "Properties" (`I`) only opens the OS shell property sheet with `ShellExecuteEx`
//! (`verb="properties"` + `SEE_MASK_INVOKEIDLIST`, #1514), and adding a tab there would require
//! registering a shell extension DLL for `IShellPropSheetExt`, which departs from the
//! configuration of a single exe built directly on Win32 (the implementation policy of Issue #643
//! assumed there was a property dialog of our own, but no such implementation exists).
//!
//! The assembly of the display and the check is dropped into the pure functions [`verify_rows`] /
//! [`verdict_text`] / [`copy_all_text`] (the same shape as `sync_preview_dialog`). The order of the
//! rows and the wording can be pinned by unit tests without creating Win32 controls.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_GETCOLUMNWIDTH, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::file_hash::{
    ExpectedComparison, FileHashEntry, HashAlgorithm, compare_expected, parse_expected_hash,
};
use crate::application::file_signature::{SignatureTrust, is_normally_signed};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::itemviews::clipboard::set_clipboard_text;

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates long wording in the middle and keeps the
/// end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_EXPECTED_LABEL: i32 = 102;
const ID_EXPECTED_EDIT: i32 = 103;
const ID_VERDICT: i32 = 104;
const ID_COPY: i32 = 105;
const ID_COPY_ALL: i32 = 106;

// Layout (relative to 96 DPI)
/// The dialog width. **It must not be solved by widening** — when widened to 880, the result of
/// centering on the parent window went off the left of the screen on a 150% real machine, and the
/// text at the left edge and the buttons at the bottom were cut off. Fitting the 64 digits is done
/// not by the width but by the **distribution of the columns** and the re-packing at run time.
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 260;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const EXPECTED_Y: i32 = SUMMARY_Y + ROW_H + 12;
const EXPECTED_LABEL_W: i32 = 128;
const EXPECTED_EDIT_H: i32 = 24;
const VERDICT_Y: i32 = EXPECTED_Y + EXPECTED_EDIT_H + 8;
const BUTTON_AREA_TOP: i32 = VERDICT_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
/// The widths of [Copy all], [Copy] and [Close] (96 DPI) (#2988); pinned by
/// `file_verify_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 3] = [140, 108, 96];
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// The initial widths of File name / Item / Value.
///
/// The Item and Value columns are re-packed to exactly fit their content with [`LVSCW_AUTOSIZE`]
/// after the rows are fed in, so this is only "the width visible before the re-packing". **A fixed
/// width is not enough** — when 480 relative to 96 DPI was given, the 64 digits of SHA-256 were cut
/// off with an ellipsis on a 150% (144 DPI) real machine. The width per character changes with the
/// UI font and the DPI, so the approach of fixing the width from the number of digits does not
/// work in the first place.
///
/// **The Item column cannot be fixed in advance for the same reason** (#1240). 78 is enough for
/// `SHA-256`, but when "Digital signature" lines up next to it, it does not fit and turned into an
/// ellipsis on a real machine (item names are translated, so there is no width that fits in every
/// language).
///
/// A cut-off value wholly breaks the purpose of this screen (comparing the hash of a distributed
/// product by eye). When the re-packed result exceeds the display area, a horizontal scroll bar
/// appears — **showing it is better than cutting silently**. Conversely, the File name column may
/// settle for an ellipsis when it overflows (what file it is can also be traced from the order).
///
/// The total is exactly [`CONTENT_W`]. By measurement (a 150% real machine), what the 64 digits of
/// SHA-256 need is about 500 in logical width, so after the re-packing it fits without a
/// horizontal scroll bar.
const COL_WIDTHS: [i32; 3] = [150, 90, 508];

/// `LVSCW_AUTOSIZE`. Fits the column width to exactly the **content** (the header is not
/// included). The `windows` crate does not expose the constant, so the real value is held here.
const LVSCW_AUTOSIZE: isize = -1;

/// The slack added to the re-packed Value column (relative to 96 DPI).
///
/// With "exactly" the tail of only 1 row turned into an ellipsis on a real machine — the UI font is
/// proportional, so the real width differs per row even for 64 hexadecimal digits, and in the dark
/// theme the drawing area is also narrower by the scroll bar.
const HASH_COLUMN_SLACK: i32 = 24;

/// The slack added to the re-packed Item column (relative to 96 DPI). It may be smaller than that
/// of the Value column (item names are short, and the difference in real width between rows is
/// small too).
const ITEM_COLUMN_SLACK: i32 = 12;

/// The width below which the File name column is not shrunk (relative to 96 DPI).
///
/// The overflow is absorbed by this column, but if it were truncated all the way, not even 1
/// character of the name could be read. It gives up here and leaves it to the horizontal scroll
/// bar.
const NAME_COLUMN_MIN_W: i32 = 90;

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

fn get_control_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

/// One row of the list (File name / Item / Value).
///
/// **The file name is repeated on every row.** Each file produces several rows, so putting it only
/// on the first row would look calmer, but when a row is read on its own it would not be clear what
/// file it is (assistive technology reads row by row; #802 / #1222). The same holds when a copied
/// single row is pasted.
///
/// A file that could not be read is not hidden: the item field is a dash and the reason goes in
/// the value field. If it were dropped from the list, only "I chose it but it does not appear"
/// would remain, and the failure would not be conveyed.
///
/// The digital signature rows follow the hash rows (#1240). The signature is not placed first
/// because the first row, selected by default, is the target of "Copy" — this keeps the main use of
/// this screen, "copy one hash value", intact. The summary of the signatures appears directly under
/// the list ([`summary_text`]), so it can be seen at a glance.
pub fn verify_rows(entries: &[FileHashEntry]) -> Vec<[String; 3]> {
    let mut rows = Vec::new();
    for entry in entries {
        match &entry.outcome {
            Ok(outcome) => {
                for hash in &outcome.hashes {
                    rows.push([
                        entry.target.name.clone(),
                        hash.algorithm.label().to_string(),
                        hash.hex.clone(),
                    ]);
                }
            }
            Err(message) => rows.push([
                entry.target.name.clone(),
                crate::fl!("file-verify-no-algorithm"),
                crate::fl!(
                    "file-verify-error",
                    message =
                        crate::presentation::error_notification::ErrorPresenter::localize_detail(
                            message
                        )
                ),
            ]),
        }
        rows.extend(signature_rows(entry));
    }
    rows
}

/// The digital signature rows for 1 file (#1240). Empty for a result that is unverified or not
/// worth showing.
///
/// **"Not signed" is shown only for formats that can be signed.** Showing it even for photos and
/// text would bury the fact that really deserves attention, that an executable is unsigned (the OS
/// property sheet also shows the "Digital Signatures" tab only for files that carry a signature).
/// If a signature is actually attached, it is always shown regardless of the extension.
fn signature_rows(entry: &FileHashEntry) -> Vec<[String; 3]> {
    let Some(signature) = &entry.signature else {
        return Vec::new();
    };
    let name = &entry.target.name;
    let report = match signature {
        Ok(report) => report,
        // The verification itself could not be done. If hidden, "the signature was not looked at"
        // could no longer be told apart from "there is no signature".
        Err(message) => {
            return vec![[
                name.clone(),
                crate::fl!("file-verify-item-signature"),
                crate::fl!(
                    "file-verify-signature-error",
                    message =
                        crate::presentation::error_notification::ErrorPresenter::localize_detail(
                            message
                        )
                ),
            ]];
        }
    };
    match report.trust {
        SignatureTrust::NotApplicable => return Vec::new(),
        SignatureTrust::NoSignature if !is_normally_signed(name) => return Vec::new(),
        _ => {}
    }

    let mut rows = vec![[
        name.clone(),
        crate::fl!("file-verify-item-signature"),
        trust_text(report.trust),
    ]];
    // The fact that it is a catalog signature is not hidden. It is a **signature that does not
    // travel with the file**, so the same file copied to another machine becomes "Not signed" — for
    // the purpose of verifying a distributed product it cannot be treated the same as an embedded
    // signature.
    if report.catalog {
        rows.push([
            name.clone(),
            crate::fl!("file-verify-item-signature-kind"),
            crate::fl!("file-verify-signature-catalog"),
        ]);
    }
    // The signer comes first, followed by the higher certificates. One certificate per row is used
    // because concatenating them would make the Value column extremely wide (longer than the 64
    // hash digits) and force a horizontal scroll.
    for (index, subject) in report.chain.iter().enumerate() {
        let label = if index == 0 {
            crate::fl!("file-verify-item-signer")
        } else {
            crate::fl!("file-verify-item-issuer")
        };
        rows.push([name.clone(), label, subject.clone()]);
    }
    if let Some(timestamp) = report.timestamp {
        rows.push([
            name.clone(),
            crate::fl!("file-verify-item-timestamp"),
            format_timestamp(timestamp),
        ]);
    }
    rows
}

/// The wording of the trust judgment.
///
/// **It is not collapsed into the two values "valid / invalid".** The action the user should take
/// differs between "there is no signature", "modified after signing" and "the root is not trusted".
/// When the judgment could not be made, the HRESULT is attached (if it were collapsed, only "I do
/// not know why it is bad" would remain).
fn trust_text(trust: SignatureTrust) -> String {
    match trust {
        SignatureTrust::Trusted => crate::fl!("file-verify-signature-trusted"),
        SignatureTrust::NoSignature => crate::fl!("file-verify-signature-none"),
        // The side that is not shown (`signature_rows` drops it first). Wording that is not a lie
        // even if it is reached.
        SignatureTrust::NotApplicable => crate::fl!("file-verify-signature-not-applicable"),
        SignatureTrust::Malformed => crate::fl!("file-verify-signature-malformed"),
        SignatureTrust::BadDigest => crate::fl!("file-verify-signature-bad-digest"),
        SignatureTrust::UntrustedRoot => crate::fl!("file-verify-signature-untrusted-root"),
        SignatureTrust::ExplicitDistrust => crate::fl!("file-verify-signature-distrusted"),
        SignatureTrust::Expired => crate::fl!("file-verify-signature-expired"),
        SignatureTrust::Revoked => crate::fl!("file-verify-signature-revoked"),
        SignatureTrust::RevocationUnavailable => {
            crate::fl!("file-verify-signature-revocation-unknown")
        }
        SignatureTrust::NotTrusted => crate::fl!("file-verify-signature-not-trusted"),
        SignatureTrust::Other(code) => crate::fl!(
            "file-verify-signature-unknown",
            code = format!("{:#010x}", code as u32)
        ),
    }
}

/// The display of a timestamp. Aligned to the same format as the modified date of the list
/// (`item_model`).
fn format_timestamp(time: std::time::SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y/%m/%d %H:%M").to_string()
}

/// The breakdown of the signature counts (#1240).
///
/// `problem` includes not only revocation and modification but also **those for which no
/// judgment could be made**. Bundling everything that cannot be called "valid" into 1 number is
/// meant to convey, as a summary, "how many things need to be checked" — the breakdown is held by
/// the rows of the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignatureCounts {
    pub trusted: usize,
    pub problem: usize,
    pub unsigned: usize,
}

impl SignatureCounts {
    fn is_empty(self) -> bool {
        self.trusted == 0 && self.problem == 0 && self.unsigned == 0
    }
}

/// Counts the signatures. They are counted by **the same criterion as the rows shown in the list**
/// (unsigned only for formats that can be signed). If the summary and the list disagreed, the
/// reader could not decide which one is correct.
pub fn signature_counts(entries: &[FileHashEntry]) -> SignatureCounts {
    let mut counts = SignatureCounts::default();
    for entry in entries {
        match entry.signature.as_ref() {
            None => {}
            Some(Err(_)) => counts.problem += 1,
            Some(Ok(report)) => match report.trust {
                SignatureTrust::Trusted => counts.trusted += 1,
                SignatureTrust::NotApplicable => {}
                SignatureTrust::NoSignature => {
                    if is_normally_signed(&entry.target.name) {
                        counts.unsigned += 1;
                    }
                }
                _ => counts.problem += 1,
            },
        }
    }
    counts
}

/// The count summary. If there are files that could not be read, they are always appended.
///
/// If silently hidden, someone looking only at what is in the list would take it that "all the
/// chosen files could be verified" (the same idea as `unreadable` of `sync_preview_dialog`).
///
/// `signature_checked` is whether signature verification was performed for the targets (#1240).
/// The note is appended when it was not, because **the reason there is not a single signature row
/// cannot be read from the result** — so that "not looked at because it is not local" is not
/// mistaken for "looked at but there was no signature". Notifying separately with a toast is not
/// adopted (if a warning appears although the hash computation succeeded, the whole thing reads as
/// if it failed).
pub fn summary_text(entries: &[FileHashEntry], signature_checked: bool) -> String {
    let failed = entries.iter().filter(|e| e.outcome.is_err()).count();
    let succeeded = entries.len() - failed;
    let mut text = crate::fl!("file-verify-summary", files = succeeded);
    if failed > 0 {
        text.push_str(&crate::fl!("file-verify-summary-failed", count = failed));
    }
    if !signature_checked {
        text.push_str(&crate::fl!("file-verify-summary-signature-skipped"));
        return text;
    }
    let counts = signature_counts(entries);
    if counts.is_empty() {
        // They were all files that cannot carry a signature. Forcing "0 signatures" to be written
        // would convey no information.
        return text;
    }
    if counts.trusted > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-trusted",
            count = counts.trusted
        ));
    }
    if counts.problem > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-problem",
            count = counts.problem
        ));
    }
    if counts.unsigned > 0 {
        text.push_str(&crate::fl!(
            "file-verify-summary-signature-unsigned",
            count = counts.unsigned
        ));
    }
    text
}

/// The wording of the check of the expected hash against the computed results.
///
/// **Which algorithm to compare with is decided by the number of digits of the pasted value**, so
/// the user is not made to choose. When several files are selected, the purpose becomes finding out
/// "which file the value belongs to", so the name of the file that matched is returned.
///
/// The point is not calling a value that cannot be read a "mismatch" — **a pasting mistake and
/// tampering must be distinguishable**. A "mismatch" is a strong claim that makes one suspect
/// tampering, and showing it for a paste with too few digits would be misinformation.
///
/// For the same reason, **a target that could not be checked is not counted as a "mismatch"**
/// (review finding P2). The list intentionally keeps the targets that failed to be read too
/// ([`verify_rows`]), so "there is not even 1 match" does not mean "it matches none" — it remains
/// possible that the unverified side actually matched. When unverified ones are mixed in, it says
/// so, and when not even 1 could be matched, it says the check was not established.
pub fn verdict_text(expected: &str, entries: &[FileHashEntry]) -> String {
    if expected.trim().is_empty() {
        return String::new();
    }
    let Some(hex) = parse_expected_hash(expected) else {
        return crate::fl!("file-verify-verdict-unrecognized");
    };
    // It is decided by the number of digits, so it never becomes `None` here (the contract of
    // `parse_expected_hash`).
    let Some(algorithm) = HashAlgorithm::from_hex_len(hex.len()) else {
        return crate::fl!("file-verify-verdict-unrecognized");
    };

    let mut matched: Vec<&FileHashEntry> = Vec::new();
    // The number of targets that "could not be matched with that algorithm". Besides read
    // failures, the case where an expected value for an algorithm that was not requested was
    // pasted (`NotComputed`) also goes here.
    let mut unverified = 0usize;
    for entry in entries {
        match &entry.outcome {
            Ok(outcome) => match compare_expected(&hex, outcome) {
                ExpectedComparison::Match(_) => matched.push(entry),
                ExpectedComparison::Mismatch(_) => {}
                // `Empty` / `Unrecognized` cannot happen by the time we get here (`hex` is
                // hexadecimal of a known number of digits). Even if it did, it is not asserted to
                // be a "mismatch".
                ExpectedComparison::NotComputed(_)
                | ExpectedComparison::Empty
                | ExpectedComparison::Unrecognized => unverified += 1,
            },
            Err(_) => unverified += 1,
        }
    }

    match matched.as_slice() {
        // Not even 1 could be matched, i.e. the check was not established. It cannot be said that
        // "it does not match".
        [] if unverified == entries.len() => {
            crate::fl!("file-verify-verdict-unverifiable", count = unverified)
        }
        // It did not match what could be matched, but unverified ones remain. It is not asserted.
        [] if unverified > 0 => crate::fl!(
            "file-verify-verdict-mismatch-partial",
            algorithm = algorithm.label(),
            count = unverified
        ),
        [] => crate::fl!(
            "file-verify-verdict-mismatch",
            algorithm = algorithm.label()
        ),
        [only] => crate::fl!(
            "file-verify-verdict-match",
            algorithm = algorithm.label(),
            name = only.target.name.clone()
        ),
        // It can happen when several files with identical contents are selected (a situation that
        // becomes an entry point of the duplicate file search #879). Naming only the first one
        // would look like "the others are a mismatch", so it is stated as a count.
        many => crate::fl!(
            "file-verify-verdict-match-multiple",
            algorithm = algorithm.label(),
            count = many.len()
        ),
    }
}

/// The content of "Copy All". `<file name>\t<algorithm>\t<hash value>`, 1 line each.
///
/// Tab separation is used so that it can be pasted as it is into a spreadsheet or a text editor.
/// The `sha256sum` format (`<hex>  <name>`) is not used — the 3 algorithms are mixed, so the
/// receiver could not tell which row is in which format.
pub fn copy_all_text(entries: &[FileHashEntry]) -> String {
    verify_rows(entries)
        .iter()
        .map(|r| r.join("\t"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

struct DialogState {
    entries: Vec<FileHashEntry>,
    /// The rows fed to the list. Kept so that they can be looked up from the selected row when
    /// copying.
    rows: Vec<[String; 3]>,
    /// Whether signature verification was performed for the targets (#1240). It only affects the
    /// wording of the summary.
    signature_checked: bool,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // `LVS_SINGLESEL`: "Copy" puts the hash of 1 row on the clipboard, so the selection is
        // narrowed to 1 row (if several could be selected, it could not be read which one is
        // copied). When everything is wanted, there is "Copy All".
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("file-verify-col-file"),
                    crate::fl!("file-verify-col-item"),
                    crate::fl!("file-verify-col-value"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(COL_WIDTHS[index], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(index)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("file-verify-expected-label"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, EXPECTED_Y + 4, EXPECTED_LABEL_W, ROW_H)
            .id(ID_EXPECTED_LABEL)
            .build()?;

        // `ES_AUTOHSCROLL`: without it a single-line EDIT discards key input at the right edge of
        // the display width (the Win32 default). The 64 digits of SHA-256 do not fit in the width
        // of the field, so it is required (#985).
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .rect(
                MARGIN_H + EXPECTED_LABEL_W,
                EXPECTED_Y,
                CONTENT_W - EXPECTED_LABEL_W,
                EXPECTED_EDIT_H,
            )
            .id(ID_EXPECTED_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, VERDICT_Y, CONTENT_W, ROW_H)
            .id(ID_VERDICT)
            .build()?;

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_COPY_ALL, crate::fl!("file-verify-copy-all")),
            (ID_COPY, crate::fl!("file-verify-copy")),
            (id::ID_CANCEL, crate::fl!("common-close")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(
                    btn_xs[index],
                    btn_y,
                    s(BUTTON_WIDTHS[index], dpi),
                    s(BUTTON_H, dpi),
                )
                .id(*ctrl_id);
            // From the 2nd button of the band on, they are put in the same group so that the arrow
            // keys can move to the neighbor.
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_EXPECTED_LABEL,
                ID_EXPECTED_EDIT,
                ID_VERDICT,
                ID_COPY,
                ID_COPY_ALL,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, cols) in self.rows.iter().enumerate() {
                for (col_index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
            // Re-pack the Item and Value columns to exactly their content. **It has no effect
            // unless it runs after the rows are inserted** (`LVSCW_AUTOSIZE` looks at the
            // contents of the cells that are actually in). If the width were fixed from the number
            // of digits, the 64 digits of SHA-256 would be cut off with an ellipsis depending on
            // the UI font and the DPI (it really was cut off on a 150% real machine). A cut-off
            // value makes this screen pointless. The Item column is the same: the width fitted to
            // `SHA-256` did not hold "Digital signature" (it turned into an ellipsis on a real
            // machine in #1240).
            //
            // **Re-packing alone is not enough.** The UI font is proportional, so the real width
            // differs per row even for 64 hexadecimal digits, and in the dark theme the drawing
            // area is also narrower by the scroll bar — the tail of only 1 row turned into an
            // ellipsis on a real machine. Slack is added to absorb that.
            //
            // The overflow is **taken from the File name column**. When the total of the 3 columns
            // exceeds the drawing area a horizontal scroll bar appears, but cutting down the Value
            // column to avoid it would be putting the cart before the horse — an ellipsis is
            // allowed only on the name side (what file it is can also be traced from the order).
            if !self.rows.is_empty() {
                let fit_column = |index: usize, slack: i32| -> isize {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(index)),
                        Some(LPARAM(LVSCW_AUTOSIZE)),
                    );
                    let fitted =
                        SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(index)), Some(LPARAM(0)))
                            .0;
                    let width = fitted + s(slack, self.dpi) as isize;
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(index)),
                        Some(LPARAM(width)),
                    );
                    width
                };
                let item_w = fit_column(1, ITEM_COLUMN_SLACK);
                let hash_w = fit_column(2, HASH_COLUMN_SLACK);

                let mut client = RECT::default();
                if GetClientRect(lv, &mut client).is_ok() {
                    let available = (client.right - client.left) as isize;
                    let total = s(COL_WIDTHS[0], self.dpi) as isize + item_w + hash_w;
                    let overflow = total - available;
                    if overflow > 0 {
                        // Take from the name column first. Going below the lower limit would make
                        // not even 1 character of the name readable, so stop there.
                        let name_w = s(COL_WIDTHS[0], self.dpi) as isize;
                        let shrunk =
                            (name_w - overflow).max(s(NAME_COLUMN_MIN_W, self.dpi) as isize);
                        SendMessageW(
                            lv,
                            LVM_SETCOLUMNWIDTH,
                            Some(WPARAM(0)),
                            Some(LPARAM(shrunk)),
                        );
                        // If it still overflows after the name column reaches the lower limit, give
                        // back the slack added to the Item column. The slack is "insurance so that
                        // the tail is not cut off by the difference in real width between rows",
                        // and is **not something to protect at the cost of showing a horizontal
                        // scroll bar** (even when given back, the exact content width remains, so
                        // the item name itself is not cut off).
                        let remaining = overflow - (name_w - shrunk);
                        if remaining > 0 {
                            let give_back = remaining.min(s(ITEM_COLUMN_SLACK, self.dpi) as isize);
                            SendMessageW(
                                lv,
                                LVM_SETCOLUMNWIDTH,
                                Some(WPARAM(1)),
                                Some(LPARAM(item_w - give_back)),
                            );
                        }
                    }
                }
            }
            // Select the first row beforehand. "Copy" puts the selected row on the clipboard, so if
            // it could be pressed with no selection it would be a button that does nothing.
            if !self.rows.is_empty() {
                let state = LVITEMW {
                    mask: LVIF_STATE,
                    state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                    stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&state as *const _ as isize)),
                );
            }
        }
    }

    /// The hash value of the selected row (the 3rd column). `None` if nothing is selected.
    fn selected_hash(&self, window: HWND) -> Option<String> {
        let lv = unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }.ok()?;
        let index = unsafe {
            SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
        }
        .0;
        if index < 0 {
            return None;
        }
        self.rows.get(index as usize).map(|r| r[2].clone())
    }

    fn refresh_verdict(&self, window: HWND) {
        let expected = get_control_text(window, ID_EXPECTED_EDIT);
        set_control_text(window, ID_VERDICT, &verdict_text(&expected, &self.entries));
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        set_control_text(
            window,
            ID_SUMMARY,
            &summary_text(&self.entries, self.signature_checked),
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, code: u32) -> LRESULT {
        match ctrl_id {
            // Check again on every input. The EDIT also sends `EN_SETFOCUS` and others with the
            // same id, so this is narrowed to `EN_CHANGE`.
            ID_EXPECTED_EDIT => {
                if code == EN_CHANGE {
                    self.refresh_verdict(window);
                }
            }
            // The clipboard cannot be opened while another process holds it. A toast cannot be
            // shown during a modal, so at least leave it in the log instead of swallowing it (the
            // cause of the lack of response can be traced later).
            ID_COPY => {
                if let Some(hash) = self.selected_hash(window)
                    && !set_clipboard_text(window, &hash)
                {
                    log::warn!("Could not copy the hash value to the clipboard");
                }
            }
            ID_COPY_ALL => {
                if !set_clipboard_text(window, &copy_all_text(&self.entries)) {
                    log::warn!("Could not copy the computed results to the clipboard");
                }
            }
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct FileVerifyDialog {
    parent: HWND,
}

impl FileVerifyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the computed results. It only closes, so it has no return value.
    pub fn show(
        &self,
        entries: Vec<FileHashEntry>,
        signature_checked: bool,
        h_font: HFONT,
    ) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let rows = verify_rows(&entries);
        let state = Rc::new(RefCell::new(DialogState {
            entries,
            rows,
            signature_checked,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerFileVerifyDialog"),
            title: &crate::fl!("file-verify-title"),
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::file_hash::{HashOutcome, HashOutput, HashTarget, hash_stream};
    use std::path::PathBuf;

    /// Every caption fits the control that shows it, in every catalog (#2988): the three buttons,
    /// the label of the expected value and the three column headers (about 12 px of margin around
    /// the text), and the button row stays inside the dialog without overlapping.
    #[test]
    fn file_verify_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_label_fits_in_every_catalog,
            assert_line_fits_in_every_catalog,
        };

        for (key, width) in [
            ("file-verify-copy-all", BUTTON_WIDTHS[0]),
            ("file-verify-copy", BUTTON_WIDTHS[1]),
            ("common-close", BUTTON_WIDTHS[2]),
        ] {
            assert_button_fits_in_every_catalog(key, width);
        }
        assert_label_fits_in_every_catalog("file-verify-expected-label", EXPECTED_LABEL_W, ROW_H);
        for (key, width) in [
            ("file-verify-col-file", COL_WIDTHS[0]),
            ("file-verify-col-item", COL_WIDTHS[1]),
            ("file-verify-col-value", COL_WIDTHS[2]),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            for i in 0..2 {
                assert!(
                    xs[i] + s(BUTTON_WIDTHS[i], dpi) <= xs[i + 1],
                    "{dpi} DPI: buttons {i} and {} overlap",
                    i + 1
                );
            }
            assert!(
                xs[2] + s(BUTTON_WIDTHS[2], dpi) <= client,
                "{dpi} DPI: sticks out"
            );
        }
    }

    fn target(name: &str) -> HashTarget {
        HashTarget {
            path: PathBuf::from(format!(r"C:\work\{name}")),
            name: name.to_string(),
            size: 3,
        }
    }

    fn hashed(name: &str, data: &[u8]) -> FileHashEntry {
        let mut r = data;
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap();
        FileHashEntry {
            target: target(name),
            outcome: Ok(outcome),
            signature: None,
        }
    }

    fn failed(name: &str, message: &str) -> FileHashEntry {
        FileHashEntry {
            target: target(name),
            outcome: Err(message.into()),
            signature: None,
        }
    }

    /// An entry whose hashes are already computed and in which only the signature verdict is
    /// swapped.
    fn signed(name: &str, trust: SignatureTrust) -> FileHashEntry {
        signed_with(name, trust, Vec::new(), None)
    }

    fn signed_with(
        name: &str,
        trust: SignatureTrust,
        chain: Vec<&str>,
        timestamp: Option<std::time::SystemTime>,
    ) -> FileHashEntry {
        let mut entry = hashed(name, b"abc");
        entry.signature = Some(Ok(crate::application::file_signature::SignatureReport {
            trust,
            chain: chain.into_iter().map(|s| s.to_string()).collect(),
            timestamp,
            catalog: false,
        }));
        entry
    }

    fn sha256_of(entry: &FileHashEntry) -> String {
        entry
            .outcome
            .as_ref()
            .unwrap()
            .get(HashAlgorithm::Sha256)
            .unwrap()
            .to_string()
    }

    /// Each file produces as many rows as the number of requested algorithms, and **every row
    /// carries the file name**. It must be clear what file a row is when it is read on its own
    /// (assistive technology, single-row copy).
    #[test]
    fn rows_repeat_the_file_name_on_every_algorithm_row() {
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        let rows = verify_rows(&entries);

        assert_eq!(rows.len(), 6, "2 files × 3 algorithms");
        assert!(
            rows.iter().all(|r| !r[0].is_empty()),
            "no row may have an empty file name: {rows:?}"
        );
        assert_eq!(
            rows.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(),
            vec!["a.bin", "a.bin", "a.bin", "b.bin", "b.bin", "b.bin"]
        );
        // The display order is the declaration order of `HashAlgorithm::ALL` (SHA-256 first).
        assert_eq!(rows[0][1], "SHA-256");
        assert_eq!(rows[0][2], sha256_of(&entries[0]));
    }

    /// A failure keeps its key until the row is built, so the row shows the wording of the current
    /// language and never the raw key (#2972).
    #[test]
    fn a_failure_with_a_key_is_resolved_in_the_row() {
        crate::tests::i18n::init_i18n();
        let mut entry = failed("locked.bin", "");
        entry.outcome = Err(crate::domain::error::AppError::ArchiveError(
            crate::domain::error::ErrorDetail::key("error-detail-not-signed-in"),
        )
        .as_detail());

        let rows = verify_rows(&[entry]);
        let text = &rows[0][2];
        assert!(
            !text.contains("error-detail-"),
            "raw key in the row: {text}"
        );
        assert!(
            text.contains(&crate::fl!("error-detail-not-signed-in")),
            "the detail is missing from the row: {text}"
        );
    }

    /// A file that could not be read also stays in the list. **If dropped, only "I chose it but it
    /// does not appear" remains, and the failure is not conveyed.**
    #[test]
    fn unreadable_files_stay_in_the_list_with_the_reason() {
        crate::tests::i18n::init_i18n();
        let entries = vec![
            hashed("ok.bin", b"abc"),
            failed("locked.bin", "アクセスが拒否されました"),
        ];
        let rows = verify_rows(&entries);

        assert_eq!(rows.len(), 4, "3 success rows + 1 failure row");
        let failed_row = rows.last().unwrap();
        assert_eq!(failed_row[0], "locked.bin");
        assert!(
            failed_row[2].contains("アクセスが拒否されました"),
            "the reason cannot be read: {failed_row:?}"
        );
    }

    /// Returns the name of the file that matched. The purpose is finding out "which one is that
    /// value" from several files.
    #[test]
    fn verdict_names_the_file_that_matches() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        let expected = sha256_of(&entries[1]);

        let verdict = verdict_text(&expected, &entries);
        assert!(
            verdict.contains("b.bin"),
            "the name of the file that matched should be shown: {verdict}"
        );
        assert!(
            !verdict.contains("a.bin"),
            "a file that did not match must not be named: {verdict}"
        );
        assert!(verdict.contains("SHA-256"), "actual: {verdict}");
    }

    /// It is judged a match even when pasted in upper case, or in the `sha256sum` format with a
    /// file name.
    #[test]
    fn verdict_accepts_published_formats() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let hex = sha256_of(&entries[0]);
        let matched = verdict_text(&hex, &entries);

        for input in [
            hex.to_ascii_uppercase(),
            format!("{hex}  a.bin"),
            format!("  {hex}\r\n"),
        ] {
            assert_eq!(
                verdict_text(&input, &entries),
                matched,
                "input: {input:?} should be judged the same as plain hexadecimal"
            );
        }
    }

    /// **A value that cannot be read is not called a "mismatch".** A "mismatch" is a strong claim
    /// that makes one suspect tampering, and showing it for a paste with too few digits is
    /// misinformation.
    #[test]
    fn unparsable_input_is_not_reported_as_mismatch() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let hex = sha256_of(&entries[0]);

        let unrecognized = verdict_text(&hex[..63], &entries);
        let mismatch = verdict_text(&"0".repeat(64), &entries);
        assert_ne!(
            unrecognized, mismatch,
            "too few digits and a mismatch must have different wording"
        );
        assert_eq!(unrecognized, crate::fl!("file-verify-verdict-unrecognized"));
    }

    /// Nothing is said when nothing is entered (a "mismatch" is not shown right after opening).
    #[test]
    fn empty_expected_shows_no_verdict() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        assert_eq!(verdict_text("", &entries), "");
        assert_eq!(verdict_text("   \r\n", &entries), "");
    }

    /// When several files with the same contents are selected, it is stated as a count (naming
    /// only the first one would look like "the others are a mismatch").
    #[test]
    fn verdict_reports_count_when_several_files_match() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("copy.bin", b"abc")];
        let verdict = verdict_text(&sha256_of(&entries[0]), &entries);
        assert_eq!(
            verdict,
            crate::fl!(
                "file-verify-verdict-match-multiple",
                algorithm = "SHA-256",
                count = 2
            )
        );
    }

    /// A file that could not be read is not counted on the matching side of the check (`Err` must
    /// not pass straight through). But it is **not called a "mismatch" either** — the 3 tests below
    /// pin that distinction.
    #[test]
    fn failed_entries_never_count_as_a_match() {
        crate::tests::i18n::init_i18n();
        let entries = vec![failed("locked.bin", "アクセスが拒否されました")];
        let verdict = verdict_text(&"a".repeat(64), &entries);
        assert_ne!(
            verdict,
            crate::fl!(
                "file-verify-verdict-match",
                algorithm = "SHA-256",
                name = "locked.bin"
            ),
            "a target that could not be read must not be made a match"
        );
    }

    /// **While there are unverified targets, "Does not match the … of any selected file" is not
    /// asserted** (review finding P2).
    ///
    /// When A could be computed and is a mismatch and B failed to be read, it remains possible that
    /// the expected value actually matches B. Asserting it would be misinformation that makes one
    /// suspect tampering.
    #[test]
    fn mismatch_is_not_asserted_while_some_targets_are_unverified() {
        crate::tests::i18n::init_i18n();
        let entries = vec![
            hashed("a.bin", b"abc"),
            failed("locked.bin", "アクセスが拒否されました"),
        ];
        // A value that matches neither. a.bin could be computed and is a mismatch, locked.bin is
        // unverified.
        let verdict = verdict_text(&"0".repeat(64), &entries);

        assert_ne!(
            verdict,
            crate::fl!("file-verify-verdict-mismatch", algorithm = "SHA-256"),
            "a mismatch must not be asserted while unverified targets remain"
        );
        assert_eq!(
            verdict,
            crate::fl!(
                "file-verify-verdict-mismatch-partial",
                algorithm = "SHA-256",
                count = 1
            )
        );
    }

    /// When not even 1 could be matched, it says the check itself was not established.
    #[test]
    fn all_unreadable_reports_that_nothing_could_be_verified() {
        crate::tests::i18n::init_i18n();
        let entries = vec![
            failed("a.bin", "アクセスが拒否されました"),
            failed("b.bin", "ネットワークに接続できません"),
        ];
        assert_eq!(
            verdict_text(&"0".repeat(64), &entries),
            crate::fl!("file-verify-verdict-unverifiable", count = 2)
        );
    }

    /// If every target could be matched, "Does not match the … of any selected file" may be
    /// asserted as before (a regression stop against excessive vagueness).
    #[test]
    fn mismatch_is_asserted_when_every_target_was_verified() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc"), hashed("b.bin", b"xyz")];
        assert_eq!(
            verdict_text(&"0".repeat(64), &entries),
            crate::fl!("file-verify-verdict-mismatch", algorithm = "SHA-256")
        );
    }

    /// Even with unverified targets mixed in, a match that was found may be asserted (a match is
    /// conclusive).
    #[test]
    fn a_match_is_reported_even_when_other_targets_are_unverified() {
        crate::tests::i18n::init_i18n();
        let ok = hashed("a.bin", b"abc");
        let expected = sha256_of(&ok);
        let entries = vec![ok, failed("locked.bin", "アクセスが拒否されました")];
        assert_eq!(
            verdict_text(&expected, &entries),
            crate::fl!(
                "file-verify-verdict-match",
                algorithm = "SHA-256",
                name = "a.bin"
            )
        );
    }

    /// The summary counts the successes, and appends a count only when there are failures.
    #[test]
    fn summary_mentions_failures_only_when_there_are_any() {
        crate::tests::i18n::init_i18n();
        let ok_only = summary_text(&[hashed("a.bin", b"abc")], true);
        let with_failure = summary_text(&[hashed("a.bin", b"abc"), failed("b.bin", "boom")], true);

        assert!(with_failure.starts_with(&ok_only), "actual: {with_failure}");
        assert!(with_failure.len() > ok_only.len());
    }

    /// "Copy All" outputs the same rows as the list, tab-separated.
    #[test]
    fn copy_all_matches_the_visible_rows() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("a.bin", b"abc")];
        let text = copy_all_text(&entries);
        let lines: Vec<&str> = text.split("\r\n").collect();

        assert_eq!(lines.len(), verify_rows(&entries).len());
        assert_eq!(
            lines[0],
            format!("a.bin\tSHA-256\t{}", sha256_of(&entries[0]))
        );
    }

    /// An expected value for an algorithm that was not computed is made neither a match nor a
    /// mismatch (`NotComputed` of `compare_expected` must not turn into `Match`).
    #[test]
    fn expected_for_uncomputed_algorithm_is_not_a_match() {
        crate::tests::i18n::init_i18n();
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|_| {}).unwrap();
        let entries = vec![FileHashEntry {
            target: target("a.bin"),
            outcome: Ok(outcome),
            signature: None,
        }];
        // Paste with the number of digits of MD5 (32). Only SHA-256 was computed, so there is
        // nothing to match against. **It does not say "Does not match the … of any selected
        // file"** — asserting a mismatch for something that was not compared is misinformation
        // (treated the same as a read failure; review finding P2).
        let verdict = verdict_text(&"a".repeat(32), &entries);
        assert_ne!(
            verdict,
            crate::fl!("file-verify-verdict-mismatch", algorithm = "MD5")
        );
        assert_eq!(
            verdict,
            crate::fl!("file-verify-verdict-unverifiable", count = 1)
        );
    }

    /// A minimal check to prevent missed imports of types that are otherwise unused (that
    /// `HashOutput` / `HashOutcome` have the shape the row assembly assumes).
    #[test]
    fn outcome_shape_matches_row_building() {
        let outcome = HashOutcome {
            hashes: vec![HashOutput {
                algorithm: HashAlgorithm::Md5,
                hex: "0".repeat(32),
            }],
            bytes_hashed: 0,
            truncated: false,
        };
        let entries = vec![FileHashEntry {
            target: target("a.bin"),
            outcome: Ok(outcome),
            signature: None,
        }];
        let rows = verify_rows(&entries);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][1], "MD5");
    }

    // --- Digital signature (#1240) ---

    /// The signature rows come **after** the hash rows, and every row carries the file name.
    ///
    /// The order matters because "the first row is selected by default and becomes the target of
    /// 'Copy'" — putting the signature first would break the main use of this screen, "copy one
    /// hash value".
    #[test]
    fn signature_rows_follow_the_hash_rows() {
        crate::tests::i18n::init_i18n();
        let ts = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd.", "Contoso CA", "Contoso Root"],
            Some(ts),
        )];
        let rows = verify_rows(&entries);

        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec![
                "SHA-256",
                "SHA-1",
                "MD5",
                &crate::fl!("file-verify-item-signature"),
                &crate::fl!("file-verify-item-signer"),
                &crate::fl!("file-verify-item-issuer"),
                &crate::fl!("file-verify-item-issuer"),
                &crate::fl!("file-verify-item-timestamp"),
            ]
        );
        assert!(rows.iter().all(|r| r[0] == "setup.exe"));
        assert_eq!(rows[3][2], crate::fl!("file-verify-signature-trusted"));
        assert_eq!(
            rows[4][2], "Contoso Ltd.",
            "the signer is the head of the chain"
        );
        assert_eq!(rows[6][2], "Contoso Root");
    }

    /// **The certificate chain is 1 certificate per row.** Concatenating would make the Value
    /// column wider than the 64 hash digits, and break the column width that #643 struggled with,
    /// "fit the 64 digits without cutting them off".
    #[test]
    fn each_certificate_gets_its_own_row() {
        crate::tests::i18n::init_i18n();
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd.", "Contoso CA"],
            None,
        )];
        let values: Vec<String> = verify_rows(&entries)
            .into_iter()
            .skip(4)
            .map(|r| r[2].clone())
            .collect();
        assert_eq!(values, vec!["Contoso Ltd.", "Contoso CA"]);
    }

    /// A format that cannot carry a signature shows no signature rows.
    #[test]
    fn a_format_that_cannot_be_signed_shows_no_signature_rows() {
        crate::tests::i18n::init_i18n();
        let entries = vec![signed("photo.jpg", SignatureTrust::NotApplicable)];
        assert_eq!(verify_rows(&entries).len(), 3, "only the 3 hash rows");
    }

    /// **"Not signed" is shown only for formats that can be signed.** Showing it even for data
    /// files would bury the fact that really deserves attention, that an executable is unsigned.
    #[test]
    fn unsigned_is_reported_only_for_formats_that_are_normally_signed() {
        crate::tests::i18n::init_i18n();
        let exe = vec![signed("setup.exe", SignatureTrust::NoSignature)];
        let data = vec![signed("notes.txt", SignatureTrust::NoSignature)];

        assert_eq!(verify_rows(&exe).len(), 4, "an executable shows unsigned");
        assert_eq!(
            verify_rows(&exe)[3][2],
            crate::fl!("file-verify-signature-none")
        );
        assert_eq!(verify_rows(&data).len(), 3, "not shown for a data file");
    }

    /// **If a signature is attached, it is shown regardless of the extension.** What the table of
    /// extensions controls is only "whether to say that there is none", and it must not influence
    /// the detection itself.
    #[test]
    fn a_real_signature_is_shown_whatever_the_extension_is() {
        crate::tests::i18n::init_i18n();
        let entries = vec![signed_with(
            "payload.dat",
            SignatureTrust::BadDigest,
            vec!["Contoso Ltd."],
            None,
        )];
        let rows = verify_rows(&entries);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[3][2], crate::fl!("file-verify-signature-bad-digest"));
    }

    /// **The fact that it is a catalog signature is not hidden.** A catalog signature does not
    /// travel with the file, so the same file copied to another machine becomes "Not signed" — for
    /// the purpose of verifying a distributed product it cannot be treated the same as an embedded
    /// signature.
    #[test]
    fn a_catalog_signature_is_labelled_as_such() {
        crate::tests::i18n::init_i18n();
        let mut entry = signed_with(
            "driver.sys",
            SignatureTrust::Trusted,
            vec!["Microsoft Windows"],
            None,
        );
        entry.signature.as_mut().unwrap().as_mut().unwrap().catalog = true;
        let embedded = signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Microsoft Windows"],
            None,
        );

        let rows = verify_rows(&[entry]);
        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec![
                "SHA-256",
                "SHA-1",
                "MD5",
                &crate::fl!("file-verify-item-signature"),
                &crate::fl!("file-verify-item-signature-kind"),
                &crate::fl!("file-verify-item-signer"),
            ]
        );
        assert_eq!(rows[4][2], crate::fl!("file-verify-signature-catalog"));
        // For an embedded signature the Signature type row is not shown (the default appearance is
        // not filled with an extra row).
        assert_eq!(verify_rows(&[embedded]).len(), 5);
    }

    /// Unchecked (`None`) shows no signature rows. It is **a different thing from "Not signed"**,
    /// and confusing them would assert "there is none" for something that was not looked at.
    #[test]
    fn an_unchecked_signature_produces_no_rows() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("setup.exe", b"abc")];
        assert_eq!(verify_rows(&entries).len(), 3);
    }

    /// The fact that verification could not be done is not hidden either (the reason is shown in
    /// the value field).
    #[test]
    fn a_verification_error_is_shown_with_its_reason() {
        crate::tests::i18n::init_i18n();
        let mut entry = hashed("setup.exe", b"abc");
        entry.signature = Some(Err("ハンドルが無効です".into()));
        let rows = verify_rows(&[entry]);

        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3][1], crate::fl!("file-verify-item-signature"));
        assert!(rows[3][2].contains("ハンドルが無効です"), "{:?}", rows[3]);
    }

    /// Each verdict has its own wording ("revoked" and "cannot tell whether revoked" must not be
    /// the same sentence).
    #[test]
    fn every_verdict_has_its_own_wording() {
        crate::tests::i18n::init_i18n();
        let verdicts = [
            SignatureTrust::Trusted,
            SignatureTrust::NoSignature,
            SignatureTrust::NotApplicable,
            SignatureTrust::Malformed,
            SignatureTrust::BadDigest,
            SignatureTrust::UntrustedRoot,
            SignatureTrust::ExplicitDistrust,
            SignatureTrust::Expired,
            SignatureTrust::Revoked,
            SignatureTrust::RevocationUnavailable,
            SignatureTrust::NotTrusted,
            SignatureTrust::Other(-1),
        ];
        let mut texts: Vec<String> = verdicts.iter().map(|t| trust_text(*t)).collect();
        assert!(texts.iter().all(|t| !t.is_empty()));
        let count = texts.len();
        texts.sort();
        texts.dedup();
        assert_eq!(
            texts.len(),
            count,
            "each verdict should have its own wording"
        );
    }

    /// When no judgment could be made, the HRESULT is attached (if collapsed, the reason cannot be
    /// traced).
    #[test]
    fn an_unknown_verdict_carries_the_status_code() {
        crate::tests::i18n::init_i18n();
        let text = trust_text(SignatureTrust::Other(0x8007_0005_u32 as i32));
        assert!(text.contains("0x80070005"), "actual: {text}");
    }

    /// The breakdown of the summary is counted by **the same criterion as the rows shown in the
    /// list** (if they disagreed, it could not be decided which is correct).
    #[test]
    fn the_summary_counts_match_what_the_list_shows() {
        crate::tests::i18n::init_i18n();
        let entries = vec![
            signed("a.exe", SignatureTrust::Trusted),
            signed("b.exe", SignatureTrust::Revoked),
            signed("c.exe", SignatureTrust::NoSignature),
            // The extension is out of scope, so it is not counted as unsigned (no row appears
            // either).
            signed("d.txt", SignatureTrust::NoSignature),
            // A format that cannot carry a signature is not counted.
            signed("e.jpg", SignatureTrust::NotApplicable),
        ];
        assert_eq!(
            signature_counts(&entries),
            SignatureCounts {
                trusted: 1,
                problem: 1,
                unsigned: 1,
            }
        );

        // All 3 parts of the breakdown appear in the summary (`fl!` only accepts a literal as the
        // message id, so they are written out one by one).
        let summary = summary_text(&entries, true);
        for fragment in [
            crate::fl!("file-verify-summary-signature-trusted", count = 1),
            crate::fl!("file-verify-summary-signature-problem", count = 1),
            crate::fl!("file-verify-summary-signature-unsigned", count = 1),
        ] {
            assert!(
                summary.contains(fragment.trim()),
                "{fragment} is not in the summary: {summary}"
            );
        }
    }

    /// Those for which no judgment could be made are also counted as "needs review" (they are not
    /// silently moved to the "valid" side).
    #[test]
    fn undecidable_verdicts_count_as_needing_review() {
        crate::tests::i18n::init_i18n();
        let mut error_entry = hashed("a.exe", b"abc");
        error_entry.signature = Some(Err("boom".into()));
        let entries = vec![error_entry, signed("b.exe", SignatureTrust::Other(-1))];

        assert_eq!(
            signature_counts(&entries),
            SignatureCounts {
                trusted: 0,
                problem: 2,
                unsigned: 0,
            }
        );
    }

    /// **The fact that signatures were not verified is stated explicitly.** If nothing were
    /// written, the absence of signature rows would be read as "there is no signature".
    #[test]
    fn the_summary_says_when_signatures_were_not_checked() {
        crate::tests::i18n::init_i18n();
        let entries = vec![hashed("setup.exe", b"abc")];
        let skipped = summary_text(&entries, false);
        let checked = summary_text(&entries, true);

        assert!(
            skipped.contains(crate::fl!("file-verify-summary-signature-skipped").trim()),
            "actual: {skipped}"
        );
        assert_ne!(skipped, checked);
    }

    /// If every file is one that cannot carry a signature, the summary says nothing about
    /// signatures (writing "0 signatures" would convey no information).
    #[test]
    fn the_summary_stays_quiet_when_nothing_could_be_signed() {
        crate::tests::i18n::init_i18n();
        let entries = vec![signed("photo.jpg", SignatureTrust::NotApplicable)];
        assert_eq!(
            summary_text(&entries, true),
            crate::fl!("file-verify-summary", files = 1)
        );
    }

    /// "Copy All" also includes the signature rows (the same content as the list goes to the
    /// clipboard).
    #[test]
    fn copy_all_includes_the_signature_rows() {
        crate::tests::i18n::init_i18n();
        let entries = vec![signed_with(
            "setup.exe",
            SignatureTrust::Trusted,
            vec!["Contoso Ltd."],
            None,
        )];
        let lines: Vec<String> = copy_all_text(&entries)
            .split("\r\n")
            .map(str::to_string)
            .collect();

        assert_eq!(lines.len(), verify_rows(&entries).len());
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&crate::fl!("file-verify-item-signer"))),
            "actual: {lines:?}"
        );
    }
}
