//! 設定一式の書き出し / 読み込みの操作フロー（#1504）。
//!
//! 中核（アーカイブの形・検証・原子的な置き換え）は
//! [`settings_archive`](crate::infrastructure::settings_archive)。ここが持つのは
//! **利用者に見せる部分**——ファイルを選ばせ、置き換える前に確認を取り、結果と失敗を
//! i18n の文言で出すところまで。
//!
//! 呼び出し口は 2 つある。設定ダイアログの「書き出しと読み込み」パネル
//! （[`panel_settings_transfer`](super::settings_dialog::category::panel_settings_transfer)）と、
//! メニュー / コマンドパレット / キー割当から来るコマンド（`IDM_SETTINGS_EXPORT` /
//! `IDM_SETTINGS_IMPORT`）。**同じ操作なので流れも 1 本にする**——確認文言や検証の順序が
//! 入口ごとに違うと、片方だけ「確認せずに置き換える」形へ倒れうる。
//!
//! 分かれるのは**読み込んだ後**だけ。設定ダイアログから来た場合はダイアログを閉じてから
//! `AppMessage::SettingsImported` を投函する（[`run_import`] の doc 参照）。

use windows::Win32::Foundation::HWND;
use windows::core::w;

use crate::infrastructure::app_paths;
use crate::infrastructure::settings_archive::{self, SettingsArchiveError};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

/// 書き出しを実行する。
///
/// `window` はファイル選択ダイアログとメッセージボックスの親。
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

/// 読み込みを実行する。実際に置き換えたら `true`。
///
/// **`AppMessage::SettingsImported` はここでは投げない。** 反映はツリーの組み直しや
/// ペイン構成の切り替えまで含むので、モーダル（設定ダイアログ + 完了のメッセージボックス）が
/// 出ている最中に走らせない——投函は呼び出し側が、ダイアログを閉じた後に行う。
/// 戻り値はそのための合図でもある。
pub fn run_import(window: HWND) -> bool {
    let Some(path) = choose_archive_path(window, ArchiveDialogKind::Open) else {
        return false;
    };
    let archive = std::path::PathBuf::from(&path);

    // 先に中身を確かめてから訊く。「置き換えますか？」だけを出して、押した後に
    // 「読めませんでした」と続けるより、選び直せる方が早い。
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

/// 失敗を利用者向けの文言にして出す。原因の詳細はログへ残す。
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
        // 「設定アーカイブとして読めない」で 1 つにまとめる。マニフェストが無い・壊れている・
        // 知らないエントリが入っている・大きすぎる・そもそも zip ではない——利用者にとっては
        // どれも「このファイルは選び直す」で、区別しても打つ手が変わらない。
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

/// アーカイブを選ぶダイアログの種類。
enum ArchiveDialogKind {
    /// 書き出し先を決める（既定のファイル名を入れる）。
    Save,
    /// 読み込むアーカイブを選ぶ。
    Open,
}

/// 書き出し先 / 読み込み元のアーカイブを選ばせる。キャンセルは `None`。
///
/// `IFileSaveDialog` と `IFileOpenDialog` は生成する CLSID と既定名の有無だけが違い、
/// フィルターもタイトルの出し方も同じなので 1 本にまとめてある。どちらも `IFileDialog`
/// を実装しているので、以降の操作は共通のインターフェース越しに書ける。
fn choose_archive_path(parent: HWND, kind: ArchiveDialogKind) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog,
        SIGDN_FILESYSPATH,
    };

    // `SetFileTypes` / `SetTitle` / `SetFileName` は文字列を借用するだけなので、`Show` を
    // 抜けるまで生存させる（先に落ちると表示が壊れる）。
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
    // 既定のファイル名は日付入りの ASCII 固定。世代を並べたときに順序が見えるので、
    // 翻訳して分岐させる価値が無い。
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
            // 拡張子を省いて入力されたときに `.zip` を補う。読み込み側は名前で判断しないが、
            // 拡張子の無いファイルは次に選び直すときにフィルターで見えなくなる。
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
    /// ロケールごとの (言語名, ftl 全文)。`include_str!` はこのソースからの相対パスで
    /// コンパイル時に解決される。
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

    /// この機能が使う i18n キーが ja / en 両方に在る。
    ///
    /// `fl!` はフォールバック言語（en）だけをコンパイル時に検証するので、ja への追加漏れは
    /// **画面にだけ**英語が出る形で通る。エラー文言はどれも「失敗したときにしか出ない」ので、
    /// 通常の操作では気付けない。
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
                    "i18n キー '{key}' が {lang} カタログに無い"
                );
            }
        }
    }
}
