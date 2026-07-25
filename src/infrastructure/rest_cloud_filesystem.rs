//! 簡易REST三種（Dropbox / Box / Google Drive）共通の汎用ファイルシステム基盤。
//!
//! これらのクラウドは delete/copy/move が「1件1リクエストの件数ベース逐次ループ」で、
//! 全ページ収集ループや `ProgressInfo` 構築まで一致する（親 #689 の調査で確定）。
//! その共通ボディを [`RestCloudFileSystem`] に集約し、provider 固有点だけを
//! [`CloudProvider`] トレイトへ切り出す。
//!
//! - 静的ディスパッチ（ジェネリック `P: CloudProvider`）。`Arc<dyn FileSystem>` へは
//!   最終的に型消去されるため、配線（`scheme_provider` の `make_fs`）は不変。
//! - 件数ベースの cancel/progress ループ・全ページ収集・基底フィールド
//!   （`auth_service` / `client` / `base_url`）と `get_token()` を汎用側が担う。
//! - reader/writer は各 provider が[`open_read`](CloudProvider::open_read) /
//!   [`open_write`](CloudProvider::open_write) で持ち込む（薄い橋渡しで共通プリミティブ
//!   [`spawn_streaming_download`](crate::infrastructure::cloud_primitives::spawn_streaming_download)
//!   を再利用）。

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, ListingSink, ProgressInfo, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// provider の各 API メソッドへ 1 操作分だけ引き回す HTTP コンテキスト。
///
/// トークンは 1 操作につき 1 回だけ取得してホットループ（delete/copy/move の各件）へ
/// 使い回す。`base_url` は API のベース URL（Dropbox の content 側など追加 URL は
/// provider 自身が保持する）。
pub struct CloudHttp<'a> {
    pub client: &'a reqwest::Client,
    pub base_url: &'a str,
    pub token: &'a str,
}

/// 簡易REST三種で共通化できる provider 固有点の最小インターフェース。
///
/// 全ページ収集ループ・件数ベースの cancel/progress ループ・trait ブリッジは
/// [`RestCloudFileSystem`] が実装するため、provider は「1 ページ / 1 件」の単位操作と、
/// わずかなポリシー（表示名・複製先導出・一覧整形など）だけを実装すればよい。
pub trait CloudProvider: Send + Sync + Sized + 'static {
    /// 既定の provider インスタンスを生成する（provider 固有の設定を内包する）。
    fn create() -> Self;

    /// API のベース URL（[`RestCloudFileSystem`] の基底フィールドになる）。
    fn base_url(&self) -> String;

    // ─── データ面（1 ページ / 1 件の単位操作）─────────────────────────────

    /// 親フォルダーの子アイテムを 1 ページ取得する。
    ///
    /// `cursor` が `None` なら最初のページ、`Some` なら継続取得。返り値の第 2 要素が
    /// `Some(cursor)` の間、汎用側が続きを取りに来る（`None` で打ち切り）。
    /// cursor+has_more / offset+total_count / pageToken の差異を provider 内に吸収する。
    fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a;

    /// 単一アイテムのメタデータを取得する。
    fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<FileItem, AppError>> + Send + 'a;

    /// フォルダーを作成し、**実パス / 実 id** を返す（クロス FS コピーの親に使う）。
    fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// 空ファイルを作成し、その実パス / 実 id を返す。
    fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// アイテムをリネームする。
    fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// [`delete_one`](Self::delete_one) がサーバー側のごみ箱を経由せず完全に削除するか（#862）。
    ///
    /// 既定は `false`（＝ごみ箱送りかもしれない）。`true` にできるのは Google Drive の
    /// `DELETE /files/{id}`（trash をバイパスする）のみで、Box の `DELETE /files|folders/{id}`
    /// と Dropbox の `files/delete_v2` はいずれも trash 行きのため既定のままにすること。
    /// この宣言は [`WritableFileSystem::supports_permanent_delete`] としてそのまま UI へ伝わる。
    ///
    /// [`WritableFileSystem::supports_permanent_delete`]:
    ///     crate::domain::file_system::WritableFileSystem::supports_permanent_delete
    fn deletes_permanently(&self) -> bool {
        false
    }

    /// 単一アイテムを削除する。
    fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// 単一アイテムを `dest_parent` 配下へコピーする（`new_name` があれば改名）。
    fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// 単一アイテムを `dest_parent` 配下へ移動する。
    fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// 修正時刻を更新する（未対応の provider は `Ok(())` を返す）。
    fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    // ─── I/O（provider の薄い reader/writer へ橋渡し）─────────────────────

    /// ダウンロード用のストリーミングリーダーを返す。
    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// アップロード用のライターを返す。
    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError>;

    // ─── ポリシー hook（既定値は Dropbox 系＝階層パスの挙動）─────────────

    /// 進捗ダイアログ用の表示名。階層パス系は `path` から、フラット id 系は
    /// 呼び出し元が引き回した `names[index]`（無ければ id）を使う（#467）。
    fn progress_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String;

    /// 複製（`duplicate_item`）の複製先フォルダー。階層パスは `src.parent()`、
    /// フラット id は呼び出し元が渡す `dest_dir` を使う。
    fn duplicate_parent<'a>(&self, src: &'a Path, dest_dir: &'a Path) -> &'a Path;

    /// 全ページ収集後の一覧整形（既定は無整形）。Dropbox はフォルダー優先＋名前順に
    /// クライアント側ソートする。
    fn finalize_listing(&self, _items: &mut Vec<FileItem>) {}

    /// 書き込み前に実体（実 id）の作成が必要か（既定 `false`）。Box が `true`。
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// 属性設定（既定 `Ok(())`＝無視）。対応しない provider は `Err` を返す。
    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Ok(())
    }

    /// タイムスタンプ変更の対応範囲（#939）。既定は [`TimestampSupport::None`]（非対応）。
    /// Google Drive は `update_modified_time` の PATCH に対応するため `ModifiedOnly` を返す。
    /// 一括タイムスタンプ変更ダイアログの日時フィールド活性制御に使う。
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        crate::domain::file_system::TimestampSupport::None
    }

    /// 上書き対象の実 id 解決（既定 `Ok(None)`）。フラット id 系（Box / GD）が
    /// `fs` の一覧 API を使って override する。
    fn resolve_existing(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _dir: &Path,
        _name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// `VirtualPath` の親情報補完（既定は素通し）。Box / GD が `fs` 経由で override する。
    fn resolve_virtual_path(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        path
    }

    /// 項目を既定ブラウザで表示するための Web URL（#858）。
    ///
    /// 既定は「開く先が無い」。簡易REST三種はいずれもこれを実装し、Enter / ダブルクリック
    /// での実行をブラウザ表示へつなげる。デスクトップ Office 用の直リンクは 3 者とも
    /// 持たないため、[`WebOpenableFileSystem::document_url`](crate::domain::file_system::WebOpenableFileSystem::document_url)
    /// は既定（`Err`）のままで、実行は必ずこちらへ落ちる。
    ///
    /// `resolve_existing` 同様、API 往復が要る provider は `fs` から HTTP コンテキストを
    /// 組んで `block_on_async` する。
    fn browser_url(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _path: &Path,
    ) -> Result<String, AppError> {
        Err(AppError::ExternalOpenUnavailable)
    }
}

/// 簡易REST三種共通の汎用ファイルシステム。provider 固有点を [`CloudProvider`] に委ね、
/// ページ収集ループ・件数ベースの cancel/progress ループ・trait ブリッジを一手に担う。
pub struct RestCloudFileSystem<P: CloudProvider> {
    provider: P,
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    base_url: String,
}

impl<P: CloudProvider> RestCloudFileSystem<P> {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        let provider = P::create();
        let base_url = provider.base_url();
        Self {
            provider,
            auth_service,
            client: crate::infrastructure::http_client::new_client(),
            base_url,
        }
    }

    /// テスト用にベース URL を差し替える（モックサーバー向け）。
    /// フラット id 系 provider（Box / GD）の FS レベルテストで使う。
    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    pub(crate) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// テスト用: provider へ可変アクセスし、固有フィールド（Dropbox の content URL 等）を
    /// モックサーバーへ差し替える。
    #[cfg(test)]
    pub(crate) fn provider_mut(&mut self) -> &mut P {
        &mut self.provider
    }

    /// 1 操作分の [`CloudHttp`] を組み立てる。`token` は呼び出し側が保持し、その借用が
    /// http より長生きすること。`resolve_existing` / `resolve_virtual_path` を override する
    /// provider が `fs` からコンテキストを組むためにも使う。
    pub(crate) fn http<'a>(&'a self, token: &'a str) -> CloudHttp<'a> {
        CloudHttp {
            client: &self.client,
            base_url: &self.base_url,
            token,
        }
    }

    /// 全ページを収集して 1 つの一覧にまとめ、provider の整形を適用する。
    async fn list_all(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let mut all: Vec<FileItem> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let (items, next) = self.provider.list_page(&http, path, cursor.take()).await?;
            all.extend(items);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        self.provider.finalize_listing(&mut all);
        Ok(all)
    }

    /// [`ProgressInfo`] を組み立てて進捗コールバックへ渡す（件数ベース、バイトは 0）。
    fn emit_progress(
        &self,
        callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        path: &Path,
        names: Option<&[String]>,
        index: usize,
        total: usize,
    ) {
        if let Some(cb) = callback {
            cb(ProgressInfo {
                total_items: total,
                processed_items: index + 1,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: self.provider.progress_name(path, names, index),
            });
        }
    }

    fn is_cancelled(token: Option<&AtomicBool>) -> bool {
        token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
    }

    async fn delete_all(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let total = paths.len();
        for (i, path) in paths.iter().enumerate() {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            self.provider.delete_one(&http, path).await?;
            self.emit_progress(progress_callback, path, names, i, total);
        }
        Ok(())
    }

    async fn copy_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            self.provider.copy_one(&http, src, dest, None).await?;
            self.emit_progress(progress_callback, src, names, i, total);
        }
        Ok(())
    }

    async fn move_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            self.provider.move_one(&http, src, dest).await?;
            self.emit_progress(progress_callback, src, names, i, total);
        }
        Ok(())
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl<P: CloudProvider> FileSystem for RestCloudFileSystem<P> {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let items = block_on_async(self.list_all(path))??;
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })
        .ok()
        .and_then(|r| r.ok())
        .is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_read(&http, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// OS シェルで直接実行できない代わりに、ブラウザ経由の外部オープンに対応する（#858）。
    /// 実際に URL を出せるかは provider の [`CloudProvider::browser_url`] 次第で、
    /// 出せない場合は実行時に「開く先が無い」旨が通知される。
    fn as_web_openable(&self) -> Option<&dyn crate::domain::file_system::WebOpenableFileSystem> {
        Some(self)
    }

    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        self.provider.resolve_virtual_path(self, path)
    }
}

// ─── WebOpenableFileSystem トレイト実装（#858）────────────────────────────

impl<P: CloudProvider> crate::domain::file_system::WebOpenableFileSystem
    for RestCloudFileSystem<P>
{
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.browser_url(self, path)
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl<P: CloudProvider> WritableFileSystem for RestCloudFileSystem<P> {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.create_dir(&http, parent_path).await
        })?
    }

    fn requires_create_before_write(&self) -> bool {
        self.provider.requires_create_before_write()
    }

    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        self.provider.resolve_existing(self, dir, name)
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider
                .create_file(&http, parent_path, base_name)
                .await
        })?
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.rename(&http, target, new_name).await
        })?
    }

    /// 恒久削除の可否は provider の削除 API 次第（#862）。宣言は provider へ委譲する。
    fn supports_permanent_delete(&self) -> bool {
        self.provider.deletes_permanently()
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // クラウドはごみ箱内パスを捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.delete_all(paths, names, progress_callback, cancellation_token))?
            .map(|()| Vec::new())
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.copy_all(srcs, names, dest, progress_callback, cancellation_token))?
            .map(|()| Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.move_all(srcs, names, dest, progress_callback, cancellation_token))?
            .map(|()| Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let parent = self.provider.duplicate_parent(src, dest_dir);
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider
                .copy_one(&http, src, parent, Some(new_name))
                .await
        })?
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        if let Some(mtime) = modified {
            block_on_async(async {
                let token = self.get_token()?;
                let http = self.http(&token);
                self.provider.update_modified_time(&http, path, mtime).await
            })??;
        }
        Ok(())
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.provider.set_attributes(path, attributes)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // provider 固有（GD=ModifiedOnly、その他=None, #939）。
        self.provider.timestamp_change_support()
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_write(
            &http,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }
}

/// `finalize_listing` などで使う共通ソート: フォルダー優先、次に名前順（大文字小文字区別）。
pub fn sort_folders_first(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        let a_dir = a.file_type == FileType::Directory;
        let b_dir = b.file_type == FileType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
}
