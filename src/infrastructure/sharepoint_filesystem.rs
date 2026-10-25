//! SharePoint（ドキュメントライブラリ）の [`GraphProvider`] 実装。
//!
//! Graph 双子の汎用 body は [`crate::infrastructure::graph_filesystem`] に集約され、
//! ここは SharePoint 固有の差分だけを担う。OneDrive との最大の違いは、全操作の前に
//! **site → drive の解決という追加状態と非同期 I/O** を要する点で、これを
//! [`GraphProvider::resolve_context`] に吸収し、解決結果の [`SharePointCtx`] に
//! `drive_id` まで含める。`drive_id` の解決キャッシュ（`drive_id_cache`）は
//! provider 内状態として保持する（汎用 body は provider 非依存フィールドのみ）。
//!
//! そのほかの固有点は URL 基底（`/drives/{drive_id}`）・parentReference の
//! `{driveId, id}`・ドライブ跨ぎコピー/移動の禁止・401 再試行・共有リンク解決で、
//! いずれも [`GraphProvider`] の最小フックへ切り出す。`SharePointFileSystem` は
//! `GraphFileSystem<SharePointProvider>` の型エイリアスで、既存の呼び出し元は不変。

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::graph_filesystem::{GraphFileSystem, GraphProvider};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub mod models;
pub mod sharing;

#[cfg(test)]
#[path = "sharepoint_filesystem/tests.rs"]
mod tests;

/// SharePoint の [`GraphProvider`]。site/drive 解決キャッシュを保持する。
///
/// キー `(site_url, library_name_or_drive_id)` → 解決済み `drive_id`。
/// 汎用 body の `GraphFileSystem<P>` は provider 非依存のフィールドのみを持つため、
/// SharePoint 固有の状態はここに集約する。
#[derive(Default)]
pub struct SharePointProvider {
    drive_id_cache: RwLock<HashMap<(String, String), String>>,
}

/// SharePoint のパス解決コンテキスト。`parse_drive_path` の結果に `drive_id` の
/// 解決結果を加えたもの。`build_sharepoint_url` 用に元の `drive_id_or_name` も保持する。
pub struct SharePointCtx {
    site_url: String,
    /// パスに現れるライブラリ名または drive_id（結果 URL 構築用）。
    drive_id_or_name: String,
    /// site/drive 解決後の実 drive_id（`/drives/{drive_id}` 用）。
    drive_id: String,
    item_path: String,
}

/// `SharePointFileSystem` は Graph 双子汎用 body を SharePoint で単特殊化したもの。
pub type SharePointFileSystem = GraphFileSystem<SharePointProvider>;

// ─── SharePoint 固有の具象メソッド ───────────────────────────────────────

impl GraphFileSystem<SharePointProvider> {
    /// 認証サービスから SharePoint FS を構築する。
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        GraphFileSystem::with_provider(auth_service, SharePointProvider::default())
    }
}

// ─── GraphProvider 実装 ──────────────────────────────────────────────────

impl GraphProvider for SharePointProvider {
    type Ctx = SharePointCtx;

    const SERVICE_NAME: &'static str = "SharePoint";

    fn make_error(msg: String) -> AppError {
        AppError::SharePointError(msg)
    }

    fn should_refresh_on_unauthorized() -> bool {
        true
    }

    fn is_sharing_url(url: &str) -> bool {
        sharing::is_sharing_url(url)
    }

    // trait は `block_on_async` の Send 制約のため `-> impl Future + Send` で宣言する。
    // impl 側は `async fn` で書けば Send は自動検証され、記述も簡潔になる。
    async fn resolve_context_impl(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
    ) -> Result<Self::Ctx, AppError> {
        let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
        // drive_id は provider 内キャッシュ（`fs.provider.drive_id_cache`）付きで解決する。
        let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;
        Ok(SharePointCtx {
            site_url,
            drive_id_or_name,
            drive_id,
            item_path,
        })
    }

    fn item_path(ctx: &Self::Ctx) -> &str {
        &ctx.item_path
    }

    /// サイトの recycleBin（beta）で戻す（#2750。`items/{id}/restore` は 400 `notSupported`）。
    fn trashes_restorably(&self) -> bool {
        true
    }

    fn restores_via_site_recycle_bin(&self) -> bool {
        true
    }

    fn content_root(fs: &GraphFileSystem<Self>, ctx: &Self::Ctx) -> String {
        format!("{}/drives/{}", fs.base_url, ctx.drive_id)
    }

    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf {
        // Graph から来る item_path は `/` 連結表記なので、URL を組む前にセグメント列へ戻す
        // （#1794）。こちらは Graph の応答から組む向きで、名前はサーバー由来＝`/` を含まない
        // ため分解は忠実（逆向きの入口は `reject_name_containing_a_separator` が守る）。
        PathBuf::from(VirtualPath::build_sharepoint_url(
            &ctx.site_url,
            &ctx.drive_id_or_name,
            &VirtualPath::split_sharepoint_item_path(item_path),
        ))
    }

    // copy/move のリクエストボディ。parentReference は `{driveId, id}` で、
    // ドライブ跨ぎ（`src_drive_id != dest_drive_id`）は SharePoint API 側でも
    // 不可のためここで拒否する。
    async fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> Result<serde_json::Value, AppError> {
        if src_ctx.drive_id != dest_ctx.drive_id {
            return Err(AppError::SharePointError(
                "Cross-drive copy/move is not supported".to_string(),
            ));
        }
        let dest_content_root = Self::content_root(fs, dest_ctx);
        let dest_id = fs
            .resolve_item_id(&dest_content_root, &dest_ctx.item_path)
            .await?;
        Ok(serde_json::json!({
            "parentReference": { "driveId": dest_ctx.drive_id, "id": dest_id }
        }))
    }

    fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
    ) -> impl Future<Output = Result<Vec<FileItem>, AppError>> + Send {
        sharing::list_sharing_url_async(fs, url)
    }
}
