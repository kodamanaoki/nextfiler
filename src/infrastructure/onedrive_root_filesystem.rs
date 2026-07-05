//! OneDrive トップノード（`onedrive-root://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの OneDrive トップノードを ListView で開いたとき、配下の Personal / Business
//! 各ドライブのルートを項目として列挙する（#608）。`onedrive-root://` は単一の実 FS を
//! 持たず、2 つの OneDrive アカウント（Personal / Business）を束ねる合成ビューであるため、
//! ツリーの子構築（`populate_onedrive_root_children`）と同一ソースから列挙する。
//!
//! - ログイン済みドライブ … 実 URL のルートを列挙対象とする（実ユーザー名ラベル）。
//! - 未ログインドライブ … プレースホルダー項目（`onedrive-personal://` /
//!   `onedrive-business://`）として表示し、ダブルクリック時に presentation 層が
//!   ログイン確認ダイアログを出す。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `onedrive-root://` 疑似パス本体。
pub const ONEDRIVE_ROOT_PATH: &str = "onedrive-root://";
/// 未ログイン Personal のプレースホルダーパス。presentation 層の判定値と一致させる。
pub const ONEDRIVE_PERSONAL_PATH: &str = "onedrive-personal://";
/// 未ログイン Business のプレースホルダーパス。presentation 層の判定値と一致させる。
pub const ONEDRIVE_BUSINESS_PATH: &str = "onedrive-business://";

pub struct OneDriveRootFileSystem {
    personal_auth: Option<Arc<AuthService>>,
    business_auth: Option<Arc<AuthService>>,
}

impl OneDriveRootFileSystem {
    pub fn new(
        personal_auth: Option<Arc<AuthService>>,
        business_auth: Option<Arc<AuthService>>,
    ) -> Self {
        Self {
            personal_auth,
            business_auth,
        }
    }

    /// Personal / Business 各ドライブのルート項目を構築する。
    ///
    /// ロジックは `TreeController::populate_onedrive_root_children` と同一に保つ。
    fn build_children(&self) -> Vec<FileItem> {
        let mut items: Vec<FileItem> = Vec::new();

        // Personal: 認証済みなら実ユーザー名ラベル + 実 URL、未ログインならプレースホルダー
        let (personal_label, personal_path) = if let Some(auth) = &self.personal_auth
            && auth.is_authenticated().unwrap_or(false)
        {
            let display = auth
                .get_user_display()
                .ok()
                .flatten()
                .unwrap_or_else(|| "OneDrive".to_string());
            (
                format!("{} - Personal", display),
                "https://onedrive.live.com".to_string(),
            )
        } else {
            (
                crate::fl!("tree-onedrive-personal"),
                ONEDRIVE_PERSONAL_PATH.to_string(),
            )
        };
        items.push(FileItem::new(
            personal_label,
            PathBuf::from(personal_path),
            FileType::Directory,
            0,
            None,
            0,
        ));

        // Business: 認証済みなら実 URL を API 取得、未ログインならプレースホルダー
        let (business_label, business_path) = if let Some(auth) = &self.business_auth
            && auth.is_authenticated().unwrap_or(false)
        {
            let od_fs = OneDriveFileSystem::new(auth.clone(), OneDriveType::Business);
            if let Ok(Ok(web_url)) = block_on_async(od_fs.get_drive_root_url()) {
                let display = auth
                    .get_user_display()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "OneDrive".to_string());
                let suffix = auth
                    .get_organization_display()
                    .unwrap_or_else(|_| "Business".to_string());
                (format!("{} - {}", display, suffix), web_url)
            } else {
                (
                    crate::fl!("tree-onedrive-business"),
                    ONEDRIVE_BUSINESS_PATH.to_string(),
                )
            }
        } else {
            (
                crate::fl!("tree-onedrive-business"),
                ONEDRIVE_BUSINESS_PATH.to_string(),
            )
        };
        items.push(FileItem::new(
            business_label,
            PathBuf::from(business_path),
            FileType::Directory,
            0,
            None,
            0,
        ));

        items
    }
}

impl FileSystem for OneDriveRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 自ルート以外は列挙不可。再帰列挙する消費側（転送・外部ドラッグ）が誤って
        // 本 FS で子（実 URL やプレースホルダー）を辿った場合、同じ一覧を返し続けると
        // 無限再帰でスタックオーバーフローするため、エラーで確実に止める（drives:// 等と同じ #660）。
        if path.to_string_lossy() != ONEDRIVE_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == ONEDRIVE_ROOT_PATH
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示（`address_bar_path`）と揃えて
    /// 疑似ルートを常に "OneDrive" と表示する。デフォルト実装だと `onedrive-root://` の
    /// `file_name()`（"onedrive-root:"）が返ってしまうため上書きする（#608）。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some("OneDrive".to_string())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // 自ルート以外は本 FS の管轄外（list_directory と同じガード #660）。
        if path.to_string_lossy() != ONEDRIVE_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            "OneDrive".to_string(),
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::collect_directory;

    #[test]
    fn test_root_lists_personal_and_business_placeholders() {
        // 認証サービス未投入なら Personal / Business ともプレースホルダーを列挙する。
        let fs = OneDriveRootFileSystem::new(None, None);
        let items = collect_directory(&fs, Path::new(ONEDRIVE_ROOT_PATH)).unwrap();
        let paths: Vec<String> = items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect();
        assert_eq!(paths, vec![ONEDRIVE_PERSONAL_PATH, ONEDRIVE_BUSINESS_PATH]);
    }

    #[test]
    fn test_non_root_path_is_error() {
        // 配下パス（実 URL・プレースホルダー）は列挙・存在・get_item すべて弾いて再帰を止める。
        let fs = OneDriveRootFileSystem::new(None, None);
        assert!(!fs.exists(Path::new(ONEDRIVE_PERSONAL_PATH)));
        assert!(fs.get_item(Path::new(ONEDRIVE_PERSONAL_PATH)).is_err());
        assert!(collect_directory(&fs, Path::new("https://onedrive.live.com")).is_err());
    }
}
