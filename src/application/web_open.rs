//! クラウド上のファイルを外部で開くための URI を決める（#857 / #858 / #1063）。
//!
//! OS シェルで実行できないクラウドの項目は、デスクトップ Office かブラウザーのどちらかへ
//! 渡す。この振り分けは 2 か所から必要になる:
//!
//! 1. ペイン内で項目を Enter したとき（presentation の `FileExecuteController`）
//! 2. `.url` のリンク先がクラウド上のファイルだったとき（`ShortcutResolveJob`、#1063）
//!
//! 同じファイルが経路によって違う開き方をしないよう、判断はここ 1 か所に置く（#1063 は
//! まさに 2 が 1 と食い違っていた不具合）。domain の純粋な判定（[`office_uri`]）と FS の
//! 能力（[`WebOpenableFileSystem`]）を組み合わせるだけなので application 層に置く。

use crate::domain::error::AppError;
use crate::domain::file_system::WebOpenableFileSystem;
use crate::domain::office_uri;
use std::path::Path;

/// クラウド上のファイル `path`（FS 境界のパス）を外部で開くための URI を返す（#858 / #1063）。
///
/// - Office 対象拡張子かつ `document_url()` の直リンクが取れる → `ms-excel:ofe|u|<url>` 等。
///   デスクトップ Office が開き、編集・保存が本体へ反映される。
/// - そうでなければ `browser_url()`（＝既定ブラウザーで表示）。
///
/// 拡張子の判定を先に済ませるのは、直リンクの取得に API 往復を要する FS（個人用 OneDrive）で、
/// Office 対象外のファイルまでその往復を発生させないため。`document_url()` の失敗は
/// ブラウザー経路が残っているので通知せずフォールバックする。
///
/// URL を解決できないときのエラーは [`AppError::ExternalOpenUnavailable`] へ**正規化する**。
/// provider 固有エラー（`GoogleDriveError` 等）は `severity()` が `Blocking` でモーダル
/// ダイアログになるが、ユーザーにとっては「開く先が無い」以上の意味を持たない。原因はログへ残す。
pub fn web_open_uri(
    web_fs: &dyn WebOpenableFileSystem,
    path: &Path,
    name: &str,
) -> Result<String, AppError> {
    let office_uri = office_uri::is_office_document(name)
        .then(|| web_fs.document_url(path).ok())
        .flatten()
        .and_then(|url| office_uri::office_open_uri(name, &url));
    if let Some(uri) = office_uri {
        return Ok(uri);
    }
    web_fs.browser_url(path).map_err(|error| {
        log::warn!("browser_url failed for {}: {error}", path.display());
        AppError::ExternalOpenUnavailable
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileSystem;
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use std::path::PathBuf;
    use std::sync::Arc;

    const DOC_URL: &str = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a.xlsx";
    const VIEWER_URL: &str = "https://contoso.sharepoint.com/sites/Team/_layouts/15/Doc.aspx\
        ?sourcedoc=%7BA765C1B0%7D&file=a.xlsx&action=default";

    /// `document_url()` / `browser_url()` を登録した web_openable なモックを作る。
    fn web_fs(document: Option<&str>, browser: Option<&str>, path: &Path) -> Arc<MockFileSystem> {
        let fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        if let Some(url) = document {
            fs.document_urls
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), url.to_string());
        }
        if let Some(url) = browser {
            fs.browser_urls
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), url.to_string());
        }
        fs
    }

    /// Office 対象拡張子で直リンクが取れたらデスクトップ Office の URI に包む。
    #[test]
    fn wraps_office_document_in_office_uri() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(Some(DOC_URL), Some("https://browser.example/a.xlsx"), &path);
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            format!("ms-excel:ofe|u|{DOC_URL}"),
            "Office 対象は直リンクを Office URI に包むべき"
        );
    }

    /// Office 対象外の拡張子では `document_url()` を**問い合わせない**（API 往復を避ける）。
    #[test]
    fn skips_document_url_for_non_office_extension() {
        let path = PathBuf::from("https://contoso.sharepoint.com/sites/Team/Docs/a.pdf");
        let fs = web_fs(Some(DOC_URL), Some("https://browser.example/a.pdf"), &path);

        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.pdf").unwrap(),
            "https://browser.example/a.pdf"
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::DocumentUrl(_))),
            "Office 対象外では直リンクを問い合わせないべき: {:?}",
            fs.get_calls()
        );
    }

    /// 直リンクでない URL（`Doc.aspx` の Web ビューアー）は Office へ渡さずブラウザーへ落とす。
    /// 包むと Office が「コマンドを認識できなかった」で失敗する。
    #[test]
    fn falls_back_to_browser_when_document_url_is_not_direct() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(
            Some(VIEWER_URL),
            Some("https://browser.example/a.xlsx"),
            &path,
        );
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            "https://browser.example/a.xlsx"
        );
    }

    /// `document_url()` が失敗してもブラウザー経路が残っているので通知しない。
    #[test]
    fn falls_back_to_browser_when_document_url_fails() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(None, Some("https://browser.example/a.xlsx"), &path);
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            "https://browser.example/a.xlsx"
        );
    }

    /// どちらの URL も取れないときは「開く先が無い」へ正規化する（モーダルにしない）。
    #[test]
    fn normalizes_failure_to_external_open_unavailable() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(None, None, &path);
        assert!(matches!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx"),
            Err(AppError::ExternalOpenUnavailable)
        ));
    }
}
