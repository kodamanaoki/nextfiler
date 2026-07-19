//! プレゼンテーション層のユーティリティ

use crate::application::job_manager::WindowHandle;
use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Foundation::HWND;

/// Win32 の `HWND` を application 境界の [`WindowHandle`] へ変換する。JobManager の
/// `request_*` にウィンドウを渡す際、presentation 側でこの変換を通して windows crate 型を
/// application へ露出させない（#694）。
impl From<HWND> for WindowHandle {
    fn from(hwnd: HWND) -> Self {
        WindowHandle(hwnd.0 as isize)
    }
}

/// ホームノードに流用する UsersFiles シェルフォルダーの parsing name（#656）。
pub const HOME_PARSING_NAME: &str = "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}";

/// ツリーのホーム/セクションノード（#656）の固定ローカライズ表示名。
///
/// ツリー・タブ・アドレスバーで同じ名前を出すための単一ソース。ホームはシェルの
/// 表示名（ユーザー名）ではなく固定で「ホーム」を使う。該当しないパスは `None`。
pub fn section_display_name(vpath: &VirtualPath) -> Option<String> {
    match vpath {
        VirtualPath::Shell(s) if s == HOME_PARSING_NAME => Some(crate::fl!("tree-home")),
        // セクション見出し（`pinned://` / `drives://` / `cloud://`）の表示名は
        // section_spec レジストリを単一ソースとして引く（配線集約 #664）。
        VirtualPath::Physical(p) => {
            crate::application::navigator::section_spec_for(&p.to_string_lossy())
                .map(|spec| (spec.display_name)())
        }
        _ => None,
    }
}

/// 履歴ドロップダウン等でロケーションを表示する名前（#656）。
/// ホーム/セクションノードは固定ローカライズ名、それ以外は `address_bar_path()`。
pub fn display_path(vpath: &VirtualPath) -> String {
    section_display_name(vpath).unwrap_or_else(|| vpath.address_bar_path())
}

/// 実体（バイトストリーム）を持たない合成コンテナ項目のパスか（#656）。
///
/// クラウドセクションのサービスルート（SharePoint 等）、SharePoint サイトノード、
/// OneDrive ログインプレースホルダーはいずれも `open_read` できず、ドラッグ元にできない
/// （遅延レンダリング `IDataObject` に載せると空/エラードロップになる）。ドラッグ開始の
/// 抑止判定に使う。実フォルダー（`gdrive://{id}` の実 ID・実 SharePoint URL 等）は含めない。
pub fn is_synthetic_container_path(path: &str) -> bool {
    crate::application::navigator::service_svg_id(path).is_some()
        || path
            .starts_with(crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX)
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_PERSONAL_PATH
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_BUSINESS_PATH
}

/// 「ピン留め」セクション見出し（`pinned://`, #657）か。
pub fn is_pinned_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
    )
}

/// 「ドライブ」セクション見出し（`drives://`, #656）か。
pub fn is_drives_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
    )
}

/// 「クラウドドライブ」セクション見出し（`cloud://`, #656）か。
pub fn is_cloud_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH
    )
}

/// 現在フォルダーがサブツリー一括適用（#485・`ApplyViewPropsJob`）の対象にできる
/// 「実ディレクトリツリー」か。走査は開始時の `FileSystem` を子孫にも使い続けるため、
/// ルートしか列挙できない疑似 FS を起点にすると走査が直下で破綻し、子孫を全置換だけして
/// サブツリーには適用しない不整合が起きる。以下は対象外とする:
/// - 検索結果（`search://`）: 一時ビュー。
/// - セクション見出し（`pinned://` / `drives://` / `cloud://`）: `SectionRootFileSystem` は
///   ルート以外を `PathNotFound` にする。
/// - ごみ箱（Shell の RecycleBin）: 再帰適用の意味を持たない。
pub fn supports_apply_view_props(vpath: &VirtualPath) -> bool {
    if vpath.search_base().is_some() {
        return false;
    }
    if is_pinned_root(vpath) || is_drives_root(vpath) || is_cloud_root(vpath) {
        return false;
    }
    if let VirtualPath::Shell(s) = vpath
        && s.to_ascii_uppercase()
            .contains("645FF040-5081-101B-9F08-00AA002F954E")
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::SearchQuery;
    use std::path::PathBuf;

    #[test]
    fn test_supports_apply_view_props_allows_real_directories() {
        // 実ローカルフォルダー・UNC・実クラウドフォルダーは対象。
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"C:\Users\foo\Documents")
        )));
        assert!(supports_apply_view_props(&VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("abc".into(), "Folder".into())
            ],
        }));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_section_roots() {
        // セクション疑似ルート（pinned/drives/cloud）は SectionRootFileSystem がルートしか
        // 列挙できず走査が破綻するため対象外（#485 レビュー P1）。
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH)
        )));
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH)
        )));
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH)
        )));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_search_and_recycle_bin() {
        // 検索結果（一時ビュー）は対象外。
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\data"))),
            query: SearchQuery::new("report"),
        };
        assert!(!supports_apply_view_props(&search));
        // ごみ箱（Shell の RecycleBin GUID）は対象外。
        let recycle = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        assert!(!supports_apply_view_props(&recycle));
    }
}
