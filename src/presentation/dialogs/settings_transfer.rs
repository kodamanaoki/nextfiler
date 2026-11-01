//! The operation flow for exporting / importing the whole set of settings (#1504).
//!
//! The core (the archive's shape, its validation, the atomic replacement) lives in
//! [`settings_archive`](crate::infrastructure::settings_archive). What this module owns is
//! **the part shown to the user**: making them pick a file, asking for confirmation before
//! replacing, and reporting the result and failures with i18n texts.
//!
//! There are two entry points. The "Export and Import" panel of the settings dialog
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

use crate::infrastructure::app_paths;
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
    let manifest = match settings_archive::inspect(&archive) {
        Ok(m) => m,
        Err(e) => {
            report_error(window, &e);
            return false;
        }
    };

    let confirmed = DialogHelper::confirm_yes_no(
        window,
        &crate::fl!("settings-transfer-import-title"),
        &crate::fl!(
            "settings-transfer-import-confirm",
            files = manifest.files.join(", "),
            exported = manifest.exported_at.clone(),
            version = manifest.app_version.clone()
        ),
    );
    if !confirmed {
        return false;
    }

    match settings_archive::import(&archive, &app_paths::data_dir()) {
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
