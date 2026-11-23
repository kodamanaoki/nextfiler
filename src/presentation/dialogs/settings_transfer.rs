//! The operation flow for exporting / importing the whole set of settings (#1504).
//!
//! The core (the archive's shape, its validation, the atomic replacement) lives in
//! [`settings_archive`](crate::infrastructure::settings_archive). What this module owns is
//! **the part shown to the user**: making them pick a file, asking for confirmation before
//! replacing, and reporting the result and failures with i18n texts.
//!
//! There are two entry points. The "Backup" panel of the settings dialog
//! ([`panel_settings_transfer`](super::settings_dialog::category::panel_settings_transfer)), and
//! the commands that come from the menu / command palette / key bindings (`IDM_SETTINGS_EXPORT` /
//! `IDM_SETTINGS_IMPORT`). **They are the same operation, so the flow is a single one too**: if
//! the confirmation text or the order of validation differed per entry point, one of them could
//! slip into a form that "replaces without confirming".
//!
//! They diverge only **after the import**. When it came from the settings dialog, the dialog is
//! closed first and then `AppMessage::SettingsImported` is posted (see the doc of [`run_import`]).

use windows::Win32::Foundation::HWND;
use windows::core::w;

use crate::domain::config::runnable::{self, RunnableKind, RunnableValue};
use crate::domain::config::sign_in_apps::{self, SignInAppValue};
use crate::infrastructure::app_paths;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::infrastructure::settings_archive::{self, SettingsArchiveError};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

/// Runs the export.
///
/// `window` is the parent of the file-selection dialog and the message boxes.
pub fn run_export(window: HWND) {
    let Some(path) = choose_archive_path(window, ArchiveDialogKind::Save) else {
        return;
    };
    let now = chrono::Local::now();
    match settings_archive::export(
        &app_paths::data_dir(),
        std::path::Path::new(&path),
        env!("CARGO_PKG_VERSION"),
        &now.to_rfc3339(),
    ) {
        Ok(summary) => {
            log::info!("Exported settings to {path}: {:?}", summary.files);
            DialogHelper::show_info_message(
                window,
                &crate::fl!("settings-transfer-export-title"),
                &crate::fl!("settings-transfer-export-done", path = path.clone()),
            );
        }
        Err(e) => report_error(window, &e),
    }
}

/// Runs the import. Returns `true` if it actually replaced the settings.
///
/// **`AppMessage::SettingsImported` is not posted here.** Applying it includes rebuilding the tree
/// and switching the pane layout, so it must not run while a modal (the settings dialog + the
/// completion message box) is up; the caller posts it after closing the dialog. The return value
/// is also the signal for that.
pub fn run_import(window: HWND) -> bool {
    let Some(path) = choose_archive_path(window, ArchiveDialogKind::Open) else {
        return false;
    };
    let archive = std::path::PathBuf::from(&path);

    // Check the contents first, then ask. Letting the user pick again is faster than showing only
    // "Do you want to replace?" and following it with "could not read it" after they press OK.
    let preview = match settings_archive::inspect(&archive) {
        Ok(p) => p,
        Err(e) => {
            report_error(window, &e);
            return false;
        }
    };

    // The values the archive's config would add that run programs or contact shares (#3217), and
    // the cloud sign-in apps it would change (#3246). They are listed in the confirmation, and then
    // the default button is "No".
    let (introduced, sign_in) = preview
        .config
        .as_ref()
        .map(|imported| {
            let current = ConfigRepository::new(app_paths::config_file())
                .load_reporting()
                .0;
            (
                runnable::introduced_by(imported, &current),
                sign_in_apps::changed_by(imported, &current),
            )
        })
        .unwrap_or_default();
    let manifest = &preview.manifest;

    let base = crate::fl!(
        "settings-transfer-import-confirm",
        files = manifest.files.join(", "),
        exported = display_safe(&manifest.exported_at, 64),
        version = display_safe(&manifest.app_version, 64)
    );
    let (message, default_no) = import_confirmation(base, &introduced, &sign_in);
    let title = crate::fl!("settings-transfer-import-title");
    let confirmed = if default_no {
        DialogHelper::confirm_yes_no_default_no(window, &title, &message)
    } else {
        DialogHelper::confirm_yes_no(window, &title, &message)
    };
    if !confirmed {
        return false;
    }

    // Write what was inspected and shown, not a fresh read of the file: the archive may sit on a
    // share and be replaced while the confirmation is up (#3217).
    match settings_archive::import_inspected(preview, &app_paths::data_dir()) {
        Ok(summary) => {
            log::info!("Imported settings from {path}: {:?}", summary.files);
            DialogHelper::show_info_message(
                window,
                &crate::fl!("settings-transfer-import-title"),
                &crate::fl!("settings-transfer-import-done"),
            );
            true
        }
        Err(e) => {
            report_error(window, &e);
            false
        }
    }
}

/// The most rows of the runnable-values list shown in the import confirmation; the rest is
/// summarized as one "...and N more" line so that the dialog stays on screen.
const MAX_RUNNABLE_LINES: usize = 20;

/// The most characters shown of what runs (a command line, a path) in one row.
const MAX_TARGET_CHARS: usize = 200;

/// The most characters shown of the pattern / name next to it.
const MAX_CONTEXT_CHARS: usize = 40;

/// Makes text that comes from the archive safe to put in a confirmation: control characters
/// (newlines, tabs) become a space, bidirectional controls (which could reorder what is shown)
/// are dropped, whitespace is collapsed and trimmed, and the result is cut to `max_chars`
/// characters with an ellipsis.
fn display_safe(s: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{061C}' => {}
            c if c.is_control() => cleaned.push(' '),
            c => cleaned.push(c),
        }
    }
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max_chars {
        let mut cut: String = collapsed.chars().take(max_chars).collect();
        cut.push('\u{2026}');
        cut
    } else {
        collapsed
    }
}

/// The text appended to the import confirmation for the values that run programs or contact
/// shares. `None` when there are none. Pure, so that it can be tested without a window.
fn runnable_section(values: &[RunnableValue]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let mut out = crate::fl!("settings-transfer-import-runnable-header");
    for v in values.iter().take(MAX_RUNNABLE_LINES) {
        let label = match v.kind {
            RunnableKind::OpenRule => crate::fl!("settings-transfer-runnable-open-rule"),
            RunnableKind::Viewer => crate::fl!("settings-transfer-runnable-viewer"),
            RunnableKind::Editor => crate::fl!("settings-transfer-runnable-editor"),
            RunnableKind::Diff => crate::fl!("settings-transfer-runnable-diff"),
            RunnableKind::UserCommand => crate::fl!("settings-transfer-runnable-user-command"),
            RunnableKind::MigemoDictionary => {
                crate::fl!("settings-transfer-runnable-migemo-dictionary")
            }
            RunnableKind::NetworkLocation => {
                crate::fl!("settings-transfer-runnable-network-location")
            }
        };
        // What runs comes first and gets the larger budget; the pattern / name after it is cut
        // short. Both are free text from the archive, so a long pattern must not be able to push
        // the command out of the line (#3217).
        let target = display_safe(&v.command_line(), MAX_TARGET_CHARS);
        match v
            .context
            .as_deref()
            .map(|c| display_safe(c, MAX_CONTEXT_CHARS))
        {
            Some(context) if !context.is_empty() => {
                out.push_str(&format!("\n\u{2022} {label}: {target}  ({context})"))
            }
            _ => out.push_str(&format!("\n\u{2022} {label}: {target}")),
        }
    }
    if values.len() > MAX_RUNNABLE_LINES {
        out.push('\n');
        out.push_str(&crate::fl!(
            "settings-transfer-import-runnable-more",
            count = (values.len() - MAX_RUNNABLE_LINES).to_string()
        ));
    }
    Some(out)
}

/// Builds the import confirmation text from the manifest part and the sections for the values
/// that need a second look, and says whether the default button must be "No" (any section
/// present). Pure, so that it can be tested without a window.
fn import_confirmation(
    base: String,
    runnable: &[RunnableValue],
    sign_in: &[SignInAppValue],
) -> (String, bool) {
    let mut message = base;
    let sections = [runnable_section(runnable), sign_in_section(sign_in)];
    let mut default_no = false;
    for section in sections.into_iter().flatten() {
        message.push_str("\n\n");
        message.push_str(&section);
        default_no = true;
    }
    (message, default_no)
}

/// The most characters shown of an app identifier in one row.
const MAX_SIGN_IN_VALUE_CHARS: usize = 100;

/// The text appended to the import confirmation for the cloud sign-in app identifiers the archive
/// changes (#3246). `None` when there are none.
fn sign_in_section(values: &[SignInAppValue]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let mut out = crate::fl!("settings-transfer-import-sign-in-header");
    for v in values {
        out.push_str(&format!(
            "\n\u{2022} {} {}: {}",
            v.service,
            v.field,
            display_safe(&v.value, MAX_SIGN_IN_VALUE_CHARS)
        ));
    }
    Some(out)
}

/// Reports a failure in user-facing text. The details of the cause go to the log.
fn report_error(window: HWND, error: &SettingsArchiveError) {
    log::warn!("Settings transfer failed: {error}");
    let title = crate::fl!("settings-transfer-error-title");
    let message = match error {
        SettingsArchiveError::NothingToExport(_) => {
            crate::fl!("settings-transfer-error-nothing-to-export")
        }
        SettingsArchiveError::DestinationIsSettingsFile(path) => crate::fl!(
            "settings-transfer-error-destination-is-settings",
            path = path.display().to_string()
        ),
        SettingsArchiveError::UnreadableContent { name } => crate::fl!(
            "settings-transfer-error-unreadable-content",
            file = name.clone()
        ),
        SettingsArchiveError::UnsupportedFormat { .. } => {
            crate::fl!("settings-transfer-error-unsupported-format")
        }
        SettingsArchiveError::BackupFailed { path, .. } => crate::fl!(
            "settings-transfer-error-backup-failed",
            path = path.display().to_string()
        ),
        SettingsArchiveError::Io { path, .. } => crate::fl!(
            "settings-transfer-error-io",
            path = path.display().to_string()
        ),
        // Group them into one message, "cannot be read as a settings archive": the manifest is
        // missing, it is broken, an unknown entry is inside, it is too large, or it is not a zip
        // at all. For the user every one of them means "pick this file again", and telling them
        // apart would not change what they can do.
        SettingsArchiveError::Zip(_)
        | SettingsArchiveError::NotSettingsArchive
        | SettingsArchiveError::BrokenManifest(_)
        | SettingsArchiveError::UnexpectedEntry(_)
        | SettingsArchiveError::EntryTooLarge { .. } => {
            crate::fl!("settings-transfer-error-not-archive")
        }
    };
    DialogHelper::show_error_message(window, &title, &message);
}

/// The kind of dialog that picks an archive.
enum ArchiveDialogKind {
    /// Decides the export destination (fills in the default file name).
    Save,
    /// Picks the archive to import.
    Open,
}

/// Has the user pick the archive to export to / import from. Cancel is `None`.
///
/// `IFileSaveDialog` and `IFileOpenDialog` differ only in the CLSID they create and in whether
/// there is a default name; the filter and the way the title is shown are the same, so they are
/// folded into one function. Both implement `IFileDialog`, so the operations after that can be
/// written through the common interface.
fn choose_archive_path(parent: HWND, kind: ArchiveDialogKind) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog,
        SIGDN_FILESYSPATH,
    };

    // `SetFileTypes` / `SetTitle` / `SetFileName` only borrow the strings, so keep them alive until
    // `Show` returns (if they were dropped earlier the display would break).
    let archive_label: Vec<u16> = crate::fl!("settings-transfer-filter-archive")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = match kind {
        ArchiveDialogKind::Save => crate::fl!("settings-transfer-export-title"),
        ArchiveDialogKind::Open => crate::fl!("settings-transfer-import-title"),
    }
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect();
    // The default file name is fixed ASCII with a date. The order is visible when generations are
    // lined up, so there is no point in translating it and branching on the locale.
    let default_name: Vec<u16> = format!(
        "nextfiler-settings-{}.zip",
        chrono::Local::now().format("%Y%m%d")
    )
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect();

    unsafe {
        let filters = [COMDLG_FILTERSPEC {
            pszName: windows::core::PCWSTR(archive_label.as_ptr()),
            pszSpec: w!("*.zip"),
        }];

        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileDialog = match kind {
                ArchiveDialogKind::Save => {
                    let d: IFileSaveDialog =
                        CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                    let _ = d.SetFileName(windows::core::PCWSTR(default_name.as_ptr()));
                    d.into()
                }
                ArchiveDialogKind::Open => {
                    let d: IFileOpenDialog =
                        CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                    d.into()
                }
            };
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            // Append `.zip` when the user types a name without an extension. The import side does
            // not judge by name, but a file without an extension would be hidden by the filter the
            // next time it is picked.
            let _ = dialog.SetDefaultExtension(w!("zip"));
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_safe_strips_controls_and_truncates() {
        assert_eq!(display_safe("2026\n\u{202E}evil\tx", 64), "2026 evil x");
        let long = "a".repeat(300);
        let cut = display_safe(&long, 64);
        assert_eq!(cut.chars().count(), 65);
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(display_safe(&"a".repeat(64), 64), "a".repeat(64));
    }

    #[test]
    fn runnable_section_lists_values_and_caps_lines() {
        assert!(runnable_section(&[]).is_none());
        let one = [RunnableValue::with_context(
            RunnableKind::OpenRule,
            "evil.exe",
            "*",
        )];
        assert!(runnable_section(&one).unwrap().contains("evil.exe"));

        let many: Vec<RunnableValue> = (0..25)
            .map(|i| {
                RunnableValue::with_context(RunnableKind::OpenRule, format!("evil{i}.exe"), "*")
            })
            .collect();
        let text = runnable_section(&many).unwrap();
        let bullets = text.lines().filter(|l| l.starts_with("\u{2022} ")).count();
        assert_eq!(bullets, 20);
        assert!(text.contains("evil19.exe"));
        assert!(!text.contains("evil20.exe"));
        // header + 20 value rows + one "...and N more" row (the text itself is a translation, so
        // only the shape is checked).
        assert_eq!(text.lines().count(), 22, "{text:?}");
        assert!(!text.lines().last().unwrap().starts_with("\u{2022} "));
    }

    /// A long pattern or name from the archive cannot push the command out of its row: the
    /// command comes first and the pattern is cut short after it.
    #[test]
    fn long_pattern_does_not_hide_the_command() {
        let long = format!("*;{}", "x".repeat(250));
        let values = [RunnableValue::with_context(
            RunnableKind::OpenRule,
            "evil.exe",
            long,
        )];
        let text = runnable_section(&values).unwrap();
        let row = text
            .lines()
            .find(|l| l.starts_with("\u{2022} "))
            .expect("a value row");
        assert!(row.contains("evil.exe"), "{row}");
        assert!(row.chars().count() < 120, "the pattern was not cut: {row}");
    }

    #[test]
    fn sign_in_section_lists_service_and_field() {
        assert!(sign_in_section(&[]).is_none());
        let values = [SignInAppValue {
            service: "Dropbox",
            field: "client_id",
            value: format!("ab\u{202E}c\nd{}", "x".repeat(300)),
        }];
        let text = sign_in_section(&values).unwrap();
        let row = text
            .lines()
            .find(|l| l.starts_with("\u{2022} "))
            .expect("a value row");
        assert!(row.contains("Dropbox client_id: abc d"), "{row}");
        assert!(!row.contains('\u{202E}'));
        assert!(row.chars().count() < 160, "the value was not cut: {row}");
        assert!(row.ends_with('\u{2026}'));
    }

    #[test]
    fn sign_in_change_alone_defaults_to_no() {
        let sign_in = [SignInAppValue {
            service: "Box",
            field: "client_id",
            value: "abc".to_string(),
        }];
        let (message, default_no) = import_confirmation("base".to_string(), &[], &sign_in);
        assert!(default_no);
        assert!(message.starts_with("base\n\n"));
        assert!(message.contains("Box client_id: abc"));
        let (message, default_no) = import_confirmation("base".to_string(), &[], &[]);
        assert!(!default_no);
        assert_eq!(message, "base");
    }

    /// Per locale, (language name, the whole ftl). `include_str!` is resolved at compile time
    /// relative to this source file.
    fn catalogs() -> [(&'static str, &'static str); 2] {
        [
            ("ja", include_str!("../../../assets/i18n/ja/nextfiler.ftl")),
            ("en", include_str!("../../../assets/i18n/en/nextfiler.ftl")),
        ]
    }

    fn ftl_has_key(src: &str, key: &str) -> bool {
        src.lines()
            .any(|l| l.strip_prefix(key).is_some_and(|r| r.starts_with(" = ")))
    }

    /// Every i18n key this feature uses exists in both ja and en.
    ///
    /// `fl!` verifies only the fallback language (en) at compile time, so a key missed in ja gets
    /// through as a form where English shows up **only on screen**. Every error text "appears only
    /// when something fails", so it is not noticed in normal operation.
    #[test]
    fn every_message_exists_in_both_catalogs() {
        for key in [
            "dialog-settings-category-settings-transfer",
            "settings-transfer-description",
            "settings-transfer-export-button",
            "settings-transfer-import-button",
            "settings-transfer-location-label",
            "settings-transfer-export-title",
            "settings-transfer-import-title",
            "settings-transfer-filter-archive",
            "settings-transfer-export-done",
            "settings-transfer-import-confirm",
            "settings-transfer-import-done",
            "settings-transfer-import-runnable-header",
            "settings-transfer-runnable-open-rule",
            "settings-transfer-runnable-viewer",
            "settings-transfer-runnable-editor",
            "settings-transfer-runnable-diff",
            "settings-transfer-runnable-user-command",
            "settings-transfer-runnable-migemo-dictionary",
            "settings-transfer-runnable-network-location",
            "settings-transfer-import-runnable-more",
            "settings-transfer-import-sign-in-header",
            "settings-transfer-error-title",
            "settings-transfer-error-nothing-to-export",
            "settings-transfer-error-destination-is-settings",
            "settings-transfer-error-unreadable-content",
            "settings-transfer-error-not-archive",
            "settings-transfer-error-unsupported-format",
            "settings-transfer-error-backup-failed",
            "settings-transfer-error-io",
        ] {
            for (lang, src) in catalogs() {
                assert!(
                    ftl_has_key(src, key),
                    "i18n key '{key}' is missing from the {lang} catalog"
                );
            }
        }
    }
}
