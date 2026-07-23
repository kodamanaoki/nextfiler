//! `FileSystem` / [`WritableFileSystem`] の WebDAV 実装（#870）。
//!
//! 非同期 reqwest（[`WebDavClient`]）を
//! [`block_on_async`] で同期契約へ橋渡しする（クラウド基盤と同じ async→sync 方式）。
//! 接続プールを持たないのは、HTTP 接続の再利用を reqwest の内部プールが担うため。
//!
//! # サーバーサイド COPY / MOVE
//!
//! 素の WebDAV は `COPY` / `MOVE`（RFC 4918 §9.8 / §9.9）を持つため、同一サーバー内の
//! コピー・移動をダウンロード＋アップロードなしに完結できる。両方を実装したうえで
//! [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) を `true` にし、
//! 共通層のクロス FS ストリーミング経路へ落ちないようにする（FTP はサーバーサイド copy が
//! 無いため `false` のままだった点が対照的）。
//!
//! その代償として、**同一サーバー内 copy/move の衝突解決は本 FS の責務**になる。ジョブ層
//! （`job_manager::jobs`）はネイティブ転送経路では自ら解決せず `ConflictResolver` を
//! `copy_items` / `move_items` へ渡すだけなので、ここで宛先の存在を確かめて
//! `Overwrite` / `Skip` / `Cancel` を尊重しないと既存ファイルを無確認で上書きしてしまう
//! （`GraphFileSystem` と同じ責務分担）。
//!
//! [`block_on_async`]: crate::infrastructure::async_utils::block_on_async

use crate::domain::error::AppError;
use crate::domain::file_system::{
    CaseSensitivity, FileItem, FileSystem, FileType, ListingSink, ProgressInfo, TransferDest,
    TrashedItem, WritableFileSystem,
};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::webdav_filesystem::client::{
    WebDavClient, href_to_server_path, normalize_server_path,
};
use crate::infrastructure::webdav_filesystem::propfind::DavEntry;
use crate::infrastructure::webdav_filesystem::transfer::{WebDavWriter, open_read};
use reqwest::Method;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// WebDAV サーバー 1 台を表すファイルシステム。
pub struct WebDavFileSystem {
    client: WebDavClient,
    /// 表示・エラーメッセージ用のホスト名（`host:port`）。
    endpoint: String,
}

impl WebDavFileSystem {
    /// 構築済みクライアントからファイルシステムを作る。この時点では接続しない。
    pub fn new(client: WebDavClient, endpoint: String) -> Self {
        Self { client, endpoint }
    }

    /// 内包するクライアントを借用する（接続検証などで使う）。
    pub fn client(&self) -> &WebDavClient {
        &self.client
    }

    /// 単一項目のメタデータを取得する（`PROPFIND Depth: 0`）。
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        let server_path = to_server_path(path);
        let entries = block_on_async(self.client.propfind(&server_path, 0))??;
        let entry = entries
            .into_iter()
            .next()
            .ok_or_else(|| AppError::PathNotFound(format!("{}{}", self.endpoint, server_path)))?;
        Ok(to_file_item(&entry, &server_path))
    }

    /// 対象がコレクション（ディレクトリ）かを調べる。判定できなければ `false`
    /// （ファイルとして扱う。`DELETE` / `COPY` の末尾 `/` 付与にのみ影響する）。
    fn is_collection(&self, path: &Path) -> bool {
        self.stat(path).map(|item| item.is_dir()).unwrap_or(false)
    }

    /// 転送先が既存なら [`ConflictResolver`] に判断を仰ぎ、`COPY` / `MOVE` の `Overwrite`
    /// ヘッダーに渡す真偽値を返す。`Skip` なら `Ok(None)`（この項目を飛ばす）。
    ///
    /// 本 FS は [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) が
    /// `true` のため、同一サーバー内の copy/move は共通層のストリーミング経路を通らず
    /// **ここが唯一の衝突判定点**になる。ここを省くと既存ファイルを無確認で上書きしてしまう
    /// （`GraphFileSystem` の copy_items / move_items と同じ責務分担）。
    ///
    /// [`ConflictResolver`]: crate::domain::job_ui::ConflictResolver
    fn resolve_overwrite(
        &self,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        target: &str,
        name: &str,
    ) -> Result<Option<bool>, AppError> {
        // 宛先の存在確認（PROPFIND）だけをここで行い、判断そのものは純粋関数へ委ねる
        // （ネットワーク無しで単体テストできるようにするため）。
        decide_overwrite(conflict, self.exists(Path::new(target)), name)
    }
}

/// [`Path`] をサーバー上の絶対パス（`/` 区切り）へ変換する。
///
/// # 呼び出し規約
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のサーバー絶対パス**（`/dav/docs`）であって、
/// 正規 URL（`webdav://user@host:port/dav/docs`）ではない。
///
/// この区別は実際に事故になった: コントローラが `to_path_buf()`（接続型では正規 URL を返す）を
/// 渡していたため `MKCOL /webdav://alice@host:8080/new` が送られ、症状がサーバーの 409 としてしか
/// 出ず、原因特定にアクセスログが必要だった。本関数は先頭に `/` を足すだけなので、URL を渡されても
/// **それらしいサーバーパスに化けてしまう**。そこで規約違反をここで検出して鳴らす。
fn to_server_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    // スキーム付き URL が紛れ込んだら呼び出し側のパス取り違え。開発・テスト時は落として即座に
    // 気づけるようにし、リリースではログに残して続行する（黙って 409 になるより原因を追える）。
    debug_assert!(
        !raw.contains("://"),
        "WebDAV FS へ正規 URL が渡された（fs_boundary_path() を使うこと）: {raw}"
    );
    if raw.contains("://") {
        log::warn!("WebDAV FS received a URL instead of a server path: {raw}");
    }
    if raw.is_empty() {
        return "/".to_string();
    }
    if raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    }
}

/// `parent` の下に `name` を連ねたサーバーパスを作る。
fn join_server_path(parent: &str, name: &str) -> String {
    let base = parent.trim_end_matches('/');
    format!("{base}/{name}")
}

/// サーバーパスの末尾要素（表示名）を返す。ルートは空文字。
fn base_name(server_path: &str) -> String {
    server_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// [`DavEntry`] を [`FileItem`] へ変換する。
///
/// 名前は `displayname` ではなく **href から導く**。`displayname` を返さないサーバーがあり、
/// また返す場合でも実際のパス要素と食い違うことがあるため（パスの一貫性を優先する）。
fn to_file_item(entry: &DavEntry, server_path: &str) -> FileItem {
    let file_type = if entry.is_collection {
        FileType::Directory
    } else {
        FileType::File
    };
    let name = {
        let from_path = base_name(server_path);
        if from_path.is_empty() {
            // サーバールート。表示名にはエンドポイントではなく `/` を使う。
            "/".to_string()
        } else {
            from_path
        }
    };
    FileItem::new(
        name,
        PathBuf::from(server_path),
        file_type,
        if entry.is_collection {
            0
        } else {
            entry.content_length
        },
        entry.last_modified,
        0,
    )
}

/// 宛先の存在有無から `COPY` / `MOVE` の `Overwrite` ヘッダー値を決める（純粋関数）。
///
/// - 宛先が無い → `Ok(Some(false))`（`Overwrite: F` で送る。競合しない）
/// - 宛先あり + `Overwrite` → `Ok(Some(true))`
/// - 宛先あり + `Skip` → `Ok(None)`（この項目を飛ばす）
/// - 宛先あり + `Cancel` → `Err(OperationCancelled)`
fn decide_overwrite(
    conflict: &mut crate::domain::job_ui::ConflictResolver,
    dest_exists: bool,
    name: &str,
) -> Result<Option<bool>, AppError> {
    use crate::domain::job_ui::ConflictResolution;
    if !dest_exists {
        return Ok(Some(false));
    }
    match conflict.resolve(name) {
        ConflictResolution::Overwrite => Ok(Some(true)),
        ConflictResolution::Skip => Ok(None),
        ConflictResolution::Cancel => Err(AppError::OperationCancelled),
    }
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// 件数ベースの進捗を通知する（WebDAV の単位操作はバイト進捗を返さないため 0 を入れる）。
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    path: &Path,
    index: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: base_name(&to_server_path(path)),
        });
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for WebDavFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let dir = to_server_path(path);
        let entries = block_on_async(self.client.propfind(&dir, 1))??;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // `dir` は既にデコード済みのサーバーパスなので、デコードせず末尾 `/` だけを揃える
        // （`href_to_server_path` を通すと二重デコードになり、名前に `%` を含む項目で一致しない）。
        let dir_normalized = normalize_server_path(&dir);
        let mut items = Vec::with_capacity(entries.len());
        for entry in &entries {
            let child = href_to_server_path(&entry.href);
            // `Depth: 1` は対象コレクション自身も含む（RFC 4918 §9.1）。自分自身は除く。
            if child == dir_normalized {
                continue;
            }
            items.push(to_file_item(entry, &child));
        }
        // フォルダー優先＋名前順（大文字小文字を無視）に整える。サーバーの返却順は
        // 規定が無く実装依存のため、クライアント側で安定させる。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.stat(path).is_ok()
    }

    /// WebDAV のリソースパスは大小を区別する（#970）。サーバー実装によっては非区別のことも
    /// あるが、区別する側を既定にして「大小のみ変える改名が既存リソースを上書きする」経路を
    /// 塞ぐ（`MOVE` は `Overwrite: F` で 412 になるが、衝突は実行前に検出したい）。
    fn case_sensitivity(&self) -> CaseSensitivity {
        CaseSensitivity::Sensitive
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // ストリーミングは 401 を受けても再送できない。Digest 利用時のみ nonce を取り直す
        // （匿名・Basic では往復ゼロ）。
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::GET, &url);
        Ok(open_read(request, format!("GET {server_path}")))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for WebDavFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<PathBuf, AppError> {
        let server_path = to_server_path(parent_path);
        block_on_async(self.client.mkcol(&server_path))??;
        Ok(PathBuf::from(server_path))
    }

    fn requires_create_before_write(&self) -> bool {
        false
    }

    fn supports_native_transfer(&self) -> bool {
        // COPY / MOVE の双方をサーバーサイドで実装済み（モジュールドキュメント参照）。
        true
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        let full = join_server_path(&to_server_path(parent_path), base_name);
        block_on_async(self.client.put_empty(&full))??;
        Ok(PathBuf::from(full))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let src = to_server_path(target);
        let parent = match src.trim_end_matches('/').rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(pos) => src.trim_end_matches('/')[..pos].to_string(),
        };
        let dest = join_server_path(&parent, new_name);
        let is_collection = self.is_collection(target);
        // 改名は既存を上書きしない（衝突は呼び出し側が解決する）。
        block_on_async(self.client.mv(&src, &dest, is_collection, false))?
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let total = paths.len();
        for (i, path) in paths.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let server_path = to_server_path(path);
            let is_collection = self.is_collection(path);
            // コレクションの DELETE は配下ごと削除される（RFC 4918 §9.6）。
            block_on_async(self.client.delete(&server_path, is_collection))??;
            emit_progress(progress_callback, path, i, total);
        }
        // WebDAV にごみ箱の標準は無い（恒久削除）→ 空 Vec を返し非可逆（Undo 対象外）とする。
        Ok(Vec::new())
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            let name = base_name(&src_path);
            let target = join_server_path(&dest_dir, &name);
            let Some(overwrite) = self.resolve_overwrite(conflict, &target, &name)? else {
                continue; // Skip
            };
            let is_collection = self.is_collection(src);
            block_on_async(
                self.client
                    .copy(&src_path, &target, is_collection, overwrite),
            )??;
            emit_progress(progress_callback, src, i, total);
        }
        // 実宛先（競合時の自動リネーム）を捕捉しない → 空 Vec（非可逆、Undo 対象外）。
        Ok(Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            let name = base_name(&src_path);
            let target = join_server_path(&dest_dir, &name);
            let Some(overwrite) = self.resolve_overwrite(conflict, &target, &name)? else {
                continue; // Skip
            };
            let is_collection = self.is_collection(src);
            block_on_async(self.client.mv(&src_path, &target, is_collection, overwrite))??;
            emit_progress(progress_callback, src, i, total);
        }
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let src_path = to_server_path(src);
        let target = join_server_path(&to_server_path(dest_dir), new_name);
        let is_collection = self.is_collection(src);
        // 複製先は新規名のため上書きしない。
        block_on_async(self.client.copy(&src_path, &target, is_collection, false))?
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        // WebDAV の `getlastmodified` は保護プロパティ（RFC 4918 §15.7）で、PROPPATCH での
        // 更新はサーバー依存かつ多くが拒否する。無視して成功扱いにする（FTP の
        // `update_modified_time` 既定と同じ扱い）。
        Ok(())
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // WebDAV は Windows の属性ビットを持たない → 無視（既定）。
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // `open_read` と同じ理由（Digest 利用時のみ nonce を取り直す）。アップロードは
        // 送り終えてからの 401 が特に高くつく。
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::PUT, &url);
        Ok(Box::new(WebDavWriter::start(
            request,
            size_hint,
            progress_callback,
            cancellation_token,
            format!("PUT {server_path}"),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_server_path_normalizes_separators_and_root() {
        // Windows の `\` 区切りで渡ってきても `/` 区切りへ直す。
        assert_eq!(to_server_path(Path::new("/dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("\\dav\\docs")), "/dav/docs");
        // 先頭 `/` を保証する。
        assert_eq!(to_server_path(Path::new("dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("")), "/");
        assert_eq!(to_server_path(Path::new("/")), "/");
    }

    /// #970: WebDAV のリソースパスは大小を区別する。一括リネームの衝突検出はこの宣言を見て
    /// 「大小のみ変わる新名」を既存リソースと突き合わせる。
    #[tokio::test]
    async fn test_case_sensitivity_is_sensitive() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert_eq!(fs.case_sensitivity(), CaseSensitivity::Sensitive);
    }

    #[test]
    fn test_join_server_path_avoids_double_slash() {
        assert_eq!(join_server_path("/dav", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/dav/", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/", "a.txt"), "/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/dav/docs/a.txt"), "a.txt");
        // コレクションの末尾 `/` は無視する。
        assert_eq!(base_name("/dav/docs/"), "docs");
        assert_eq!(base_name("/"), "");
    }

    #[test]
    fn test_to_file_item_directory_has_zero_size() {
        let entry = DavEntry {
            href: "/dav/docs/".to_string(),
            display_name: Some("docs".to_string()),
            is_collection: true,
            // サーバーがコレクションに長さを返しても表示は 0 にする。
            content_length: 4096,
            last_modified: None,
        };
        let item = to_file_item(&entry, "/dav/docs");
        assert_eq!(item.name, "docs");
        assert_eq!(item.path, PathBuf::from("/dav/docs"));
        assert!(item.is_dir());
        assert_eq!(item.size, 0);
    }

    #[test]
    fn test_to_file_item_file_keeps_size_and_mtime() {
        let mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_751_364_000);
        let entry = DavEntry {
            href: "/dav/report.pdf".to_string(),
            display_name: None,
            is_collection: false,
            content_length: 52428,
            last_modified: Some(mtime),
        };
        let item = to_file_item(&entry, "/dav/report.pdf");
        assert_eq!(item.name, "report.pdf");
        assert!(!item.is_dir());
        assert_eq!(item.size, 52428);
        assert_eq!(item.last_modified, Some(mtime));
    }

    #[test]
    fn test_to_file_item_name_comes_from_path_not_displayname() {
        // displayname がパス要素と食い違う場合はパス側を採用する（パスの一貫性を優先）。
        let entry = DavEntry {
            href: "/dav/a.txt".to_string(),
            display_name: Some("まったく別の名前".to_string()),
            is_collection: false,
            content_length: 1,
            last_modified: None,
        };
        assert_eq!(to_file_item(&entry, "/dav/a.txt").name, "a.txt");
    }

    #[test]
    fn test_to_file_item_server_root_name() {
        let entry = DavEntry {
            href: "/".to_string(),
            display_name: None,
            is_collection: true,
            content_length: 0,
            last_modified: None,
        };
        assert_eq!(to_file_item(&entry, "/").name, "/");
    }

    #[test]
    fn test_emit_progress_reports_counts_and_name() {
        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: ProgressInfo| {
            seen.lock()
                .unwrap()
                .push((p.processed_items, p.total_items, p.current_item_name))
        };
        emit_progress(Some(&cb), Path::new("/dav/a.txt"), 0, 3);
        assert_eq!(*seen.lock().unwrap(), vec![(1, 3, "a.txt".to_string())]);
    }

    /// 指定した選択を返すだけの `JobUiDelegate`（衝突解決の分岐を固定するため）。
    struct StubUi(crate::domain::job_ui::OverwriteChoice);

    impl crate::domain::job_ui::JobUiDelegate for StubUi {
        fn ask_overwrite(
            &self,
            _file_name: &str,
            _multiple: bool,
        ) -> crate::domain::job_ui::OverwriteChoice {
            self.0
        }
    }

    #[test]
    fn test_decide_overwrite_no_conflict_does_not_ask() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 宛先が無ければ UI に尋ねず Overwrite: F で送る。
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_overwrite(&mut conflict, false, "a.txt").unwrap(),
            Some(false)
        );
        assert!(
            !conflict.overwrote(),
            "尋ねていないので上書き記録も立たない"
        );
    }

    #[test]
    fn test_decide_overwrite_honors_overwrite_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_overwrite(&mut conflict, true, "a.txt").unwrap(),
            Some(true)
        );
        assert!(conflict.overwrote(), "上書きしたことが記録される");
    }

    #[test]
    fn test_decide_overwrite_honors_skip_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // Skip は「この項目を飛ばす」= Ok(None)。上書きしてはならない。
        let ui = StubUi(OverwriteChoice::Skip);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_overwrite(&mut conflict, true, "a.txt").unwrap(),
            None
        );
        assert!(!conflict.overwrote());
    }

    #[test]
    fn test_decide_overwrite_honors_cancel_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert!(matches!(
            decide_overwrite(&mut conflict, true, "a.txt"),
            Err(AppError::OperationCancelled)
        ));
    }

    #[test]
    fn test_decide_overwrite_never_silently_overwrites() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 回帰防止: 既存の宛先に対して、UI が Skip/Cancel を返したのに true（上書き）を
        // 返してはならない（#870 レビュー指摘。以前は overwrite=true 固定だった）。
        for choice in [OverwriteChoice::Skip, OverwriteChoice::Cancel] {
            let ui = StubUi(choice);
            let mut conflict = ConflictResolver::new(&ui, false);
            let decided = decide_overwrite(&mut conflict, true, "a.txt");
            assert_ne!(
                decided.ok().flatten(),
                Some(true),
                "{choice:?} で上書きしてはならない"
            );
        }
    }

    #[test]
    fn test_decide_overwrite_applies_all_choice_across_items() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 「すべてスキップ」は 2 件目以降も UI に尋ねず維持される。
        let ui = StubUi(OverwriteChoice::SkipAll);
        let mut conflict = ConflictResolver::new(&ui, true);
        assert_eq!(
            decide_overwrite(&mut conflict, true, "a.txt").unwrap(),
            None
        );
        assert_eq!(
            decide_overwrite(&mut conflict, true, "b.txt").unwrap(),
            None
        );
    }

    #[test]
    fn test_is_cancelled_reads_token() {
        assert!(!is_cancelled(None));
        assert!(!is_cancelled(Some(&AtomicBool::new(false))));
        assert!(is_cancelled(Some(&AtomicBool::new(true))));
    }
}
