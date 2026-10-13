//! `FileSystem` / [`WritableFileSystem`] の Seafile 実装（#2537）。
//!
//! 非同期 reqwest（[`SeafileClient`]）を [`block_on_async`] で同期契約へ橋渡しする
//! （S3 / WebDAV と同じ async→sync 方式）。
//!
//! # 階層の見せ方
//!
//! ルート（`/`）は**ライブラリ一覧**で、ライブラリがフォルダーに見える。ライブラリは名前でなく
//! repo_id で識別する（`/<repo_id>/<パス>`。同名ライブラリが並ぶため。実測）。ライブラリの
//! 情報（名前・暗号化・権限）は一覧取得時に FS 内へ控え、未控えなら `repo_info` で引く。
//!
//! # 暗号化ライブラリは拒否する
//!
//! 未解錠の暗号化ライブラリの `dir` は **200 で空配列**を返す（実測）。素通しすると「空の
//! フォルダー」に化けて、利用者は中身が消えたと誤解する。配下の列挙・読み書き・作成・転送は
//! [`ENCRYPTED_LIBRARY_KEY`] を載せたエラーで拒否する（ライブラリ自身の列挙・`get_item` は通す）。
//!
//! # 衝突でサーバーが黙って改名する（実測）
//!
//! 作成・改名・コピー・移動は同名が在っても失敗せず `x (1)` で成功する。API の成否では衝突を
//! 検知できないので、**事前に宛先の存在を確かめ**（確認できなければ止める）、送信後に返った
//! `obj_name` が要求と違えば（競争で自動改名された）**黙って成功にせず**エラーで報告する。
//!
//! # ネイティブ転送
//!
//! `fileops/copy|move` でサーバー側に転送する（ライブラリ跨ぎ可）。衝突解決は本 FS の責務
//! （[`ConflictResolver`]）。上書きは「**別名で着地 → 古い宛先を削除 → 着地物を目的名へ改名**」の
//! 順で、どこで失敗しても内容を失わない（着地より前に消さない）。

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem, exists_from_lookup,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::seafile_filesystem::client::{
    SeafileClient, SeafileDirent, SeafileItemKind, SeafileRepo,
};
use crate::infrastructure::seafile_filesystem::path::{
    SeafileLocation, join_inner, parent_and_name, parse_location, reject_library_level, to_fs_path,
};
use crate::infrastructure::seafile_filesystem::transfer::{SeafileWriter, open_reader};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_READONLY};

/// 暗号化ライブラリを拒否するエラーに載せる i18n キー（引数 `name` ＝ライブラリ名）。
/// カタログへの追加は表示層の仕事（本モジュールはキーだけを運ぶ）。
pub const ENCRYPTED_LIBRARY_KEY: &str = "seafile-error-encrypted-library";

/// 「両方残す」で試す候補名の上限（暴走止め。S3 と同じ）。
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// 控えておくライブラリ情報。
#[derive(Debug, Clone)]
struct RepoMeta {
    name: String,
    encrypted: bool,
    /// permission が `r`（読み取り専用の共有）。
    readonly: bool,
}

/// 転送・複製の出所 1 件。
struct Source {
    repo_id: String,
    /// 出所の親（ライブラリ内の絶対パス）。
    parent: String,
    name: String,
    /// 出所自身（ライブラリ内の絶対パス）。
    inner: String,
    item: FileItem,
}

impl Source {
    fn is_dir(&self) -> bool {
        self.item.is_dir()
    }

    fn kind(&self) -> SeafileItemKind {
        if self.is_dir() {
            SeafileItemKind::Dir
        } else {
            SeafileItemKind::File
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Copy,
    Move,
}

/// Seafile サーバー 1 つ（＋API トークン 1 つ）を表すファイルシステム。
pub struct SeafileFileSystem {
    client: Arc<SeafileClient>,
    /// 表示・ルートの名前用のエンドポイント名。
    label: String,
    /// repo_id → ライブラリ情報。
    repos: RwLock<HashMap<String, RepoMeta>>,
}

impl SeafileFileSystem {
    pub fn new(client: Arc<SeafileClient>, label: String) -> Self {
        Self {
            client,
            label,
            repos: RwLock::new(HashMap::new()),
        }
    }

    pub fn client(&self) -> &Arc<SeafileClient> {
        &self.client
    }

    // ─── ライブラリ情報 ──────────────────────────────────────────────

    fn remember(&self, repo_id: &str, meta: RepoMeta) {
        self.repos
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(repo_id.to_string(), meta);
    }

    fn cached(&self, repo_id: &str) -> Option<RepoMeta> {
        self.repos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(repo_id)
            .cloned()
    }

    /// 控えがあればそれを、無ければ `repo_info` で引いて控える。
    fn repo_meta(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        if let Some(meta) = self.cached(repo_id) {
            return Ok(meta);
        }
        self.fetch_repo_meta(repo_id)
    }

    /// 控えを使わず `repo_info` で引き直して控える。
    fn fetch_repo_meta(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        let repo = block_on_async(self.client.repo_info(repo_id))??;
        let meta = meta_of(&repo);
        self.remember(repo_id, meta.clone());
        Ok(meta)
    }

    /// 配下を操作してよいライブラリか確かめる。**暗号化ライブラリは拒否**（モジュール doc）。
    fn ensure_open(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        let meta = self.repo_meta(repo_id)?;
        if meta.encrypted {
            return Err(encrypted_error(&meta.name));
        }
        Ok(meta)
    }

    // ─── 照会 ────────────────────────────────────────────────────────

    /// 単一項目のメタデータ。配下は file detail → 404 なら dir detail（最大 2 往復）。
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        match parse_location(path) {
            SeafileLocation::Root => Ok(FileItem::new(
                self.label.clone(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            )),
            SeafileLocation::Library { repo_id } => {
                // 存在確認を兼ねるので控えを使わず引き直す。
                let repo = block_on_async(self.client.repo_info(&repo_id))??;
                let meta = meta_of(&repo);
                self.remember(&repo_id, meta.clone());
                Ok(library_item(&repo_id, &meta, repo.mtime))
            }
            SeafileLocation::Item { repo_id, path } => self.stat_inner(&repo_id, &path),
        }
    }

    fn stat_inner(&self, repo_id: &str, inner: &str) -> Result<FileItem, AppError> {
        self.ensure_open(repo_id)?;
        let dirent = match block_on_async(self.client.file_detail(repo_id, inner))? {
            Ok(d) => d,
            // ファイルとしては無い＝フォルダーかもしれないので続ける。
            Err(AppError::PathNotFound(_)) => {
                block_on_async(self.client.dir_detail(repo_id, inner))??
            }
            // 権限・通信の失敗は潰さない（`try_exists` が「無い」と読み、無確認の転送へ進む）。
            Err(e) => return Err(e),
        };
        let (parent, _) = parent_and_name(inner);
        Ok(dirent_item(repo_id, &parent, dirent))
    }

    /// 項目が在れば `Some`。**確認できなかった（403・通信断）は `Err` のまま**。
    fn lookup(&self, repo_id: &str, inner: &str) -> Result<Option<FileItem>, AppError> {
        match self.stat_inner(repo_id, inner) {
            Ok(item) => Ok(Some(item)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn dest_exists(&self, repo_id: &str, inner: &str) -> Result<bool, AppError> {
        Ok(self.lookup(repo_id, inner)?.is_some())
    }

    // ─── 作成・改名の共通部 ──────────────────────────────────────────

    /// 作成・改名の宛先が空いていることを確かめる。在れば `AlreadyExists`、確認できなければ `Err`。
    fn ensure_free(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        if self.dest_exists(repo_id, inner)? {
            return Err(AppError::AlreadyExists(to_fs_path(repo_id, inner)));
        }
        Ok(())
    }

    // ─── 転送 ────────────────────────────────────────────────────────

    fn fileops(
        &self,
        verb: Verb,
        source: &Source,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        let call = match verb {
            Verb::Copy => block_on_async(self.client.fileops_copy(
                &source.repo_id,
                &source.parent,
                &source.name,
                dst_repo,
                dst_dir,
            )),
            Verb::Move => block_on_async(self.client.fileops_move(
                &source.repo_id,
                &source.parent,
                &source.name,
                dst_repo,
                dst_dir,
            )),
        };
        call?
    }

    fn rename_kind(
        &self,
        repo_id: &str,
        inner: &str,
        kind: SeafileItemKind,
        new_name: &str,
    ) -> Result<String, AppError> {
        match kind {
            SeafileItemKind::File => {
                block_on_async(self.client.rename_file(repo_id, inner, new_name))?
            }
            SeafileItemKind::Dir => {
                block_on_async(self.client.rename_dir(repo_id, inner, new_name))?
            }
        }
    }

    /// 出所を引いて [`Source`] にする。無ければ `PathNotFound`（fileops は出所が無くても成功を
    /// 返しうるので、事前に確かめる）。
    fn source_of(&self, repo_id: &str, inner: &str) -> Result<Source, AppError> {
        let item = self.stat_inner(repo_id, inner)?;
        let (parent, name) = parent_and_name(inner);
        Ok(Source {
            repo_id: repo_id.to_string(),
            parent,
            name,
            inner: inner.to_string(),
            item,
        })
    }

    /// 競合ダイアログへ渡す比較材料。取れなかった側は空のまま渡す。
    fn conflict_info(&self, source: &Source, existing: &FileItem, name: &str) -> ConflictInfo {
        ConflictInfo::new(
            name,
            ConflictSide::of(&source.item),
            ConflictSide::of(existing),
        )
        .with_dest_name(existing.name.clone())
    }

    /// 「両方残す」で使う空き名を探す（`foo.txt` → `foo~1.txt`）。大小は区別する（`Exact`）。
    fn pick_free_name(&self, repo_id: &str, dir: &str, name: &str) -> Result<String, AppError> {
        let mut taken = vec![name.to_string()];
        for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
            let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
            if !self.dest_exists(repo_id, &join_inner(dir, &candidate))? {
                return Ok(candidate);
            }
            taken.push(candidate);
        }
        Err(AppError::AlreadyExists(join_inner(dir, name)))
    }

    /// 1 項目を転送する。`Ok(false)` は Skip。着地後の段階が失敗したときは、着地物の実際の
    /// 名前をエラー詳細に含める（実宛先は捕捉しない＝Undo 対象外。他のクラウド FS と同じ）。
    #[allow(clippy::too_many_arguments)]
    fn transfer_one(
        &self,
        conflict: &mut ConflictResolver,
        verb: Verb,
        source: &Source,
        dst_repo: &str,
        dst_dir: &str,
        name: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let target_inner = join_inner(dst_dir, name);

        // **自分自身・自分の配下への転送を弾く。衝突確認より前で。** 自分自身への移動を
        // 上書きと読むと出所を消し、配下へのコピーは自分の中へ増殖し、配下への移動は
        // sync-batch-move なら 500、fileops なら 520 になる（実測）。S3 と同じ判定。
        if source.repo_id == dst_repo {
            if target_inner == source.inner {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} onto itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
            let own_prefix = format!("{}/", source.inner.trim_end_matches('/'));
            if source.is_dir() && (dst_dir == source.inner || dst_dir.starts_with(&own_prefix)) {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} into itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
        }

        let mut target = name.to_string();
        let mut overwriting = false;
        if let Some(existing) = self.lookup(dst_repo, &target_inner)? {
            let info = if conflict.needs_conflict_info() {
                self.conflict_info(source, &existing, name)
            } else {
                ConflictInfo::named(name)
            };
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // フォルダーが絡む上書きは、既存の中身ごと消すことになり Explorer の
                    // 「マージして 1 件ずつ尋ねる」と結果が別物になる（S3 と同じ判断）。
                    if source.is_dir() || existing.is_dir() {
                        return Err(AppError::OverwriteUnsupported(name.to_string()));
                    }
                    overwriting = true;
                }
                ConflictResolution::KeepBoth => {
                    target = self.pick_free_name(dst_repo, dst_dir, name)?;
                }
            }
        }
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // **同じ親フォルダー内の移動は fileops/move を使えない**: 実測で 400
        // `The destination directory is the same as the source.`（`dest_names` による別名への
        // 移動＝実質は改名）。改名として扱う。上書きも他経路と同じ「着地 → 古い宛先を削除 →
        // 目的名へ改名」の順（宛先が在れば改名はサーバーが `target (1)` 等へ自動改名して
        // 成功する＝実測。改名が失敗しても古い宛先は無傷。消した古い宛先はサーバーの
        // ごみ箱に残る）。
        if verb == Verb::Move && source.repo_id == dst_repo && source.parent == dst_dir {
            let actual = self.rename_kind(dst_repo, &source.inner, source.kind(), &target)?;
            if !overwriting {
                if actual != target {
                    return Err(server_renamed_error(&target, &actual));
                }
                return Ok(true);
            }
            if actual == target {
                // 改名の間に既存が消えていた（競争）。消す物は無い。
                return Ok(true);
            }
            block_on_async(self.client.delete_file(dst_repo, &target_inner))
                .and_then(|r| r)
                .map_err(|e| {
                    landed_remains(&actual, "deleting the existing file to overwrite it", &e)
                })?;
            let landed_inner = join_inner(dst_dir, &actual);
            let renamed = self
                .rename_kind(dst_repo, &landed_inner, source.kind(), &target)
                .map_err(|e| landed_remains(&actual, "renaming it to the target name", &e))?;
            if renamed != target {
                return Err(server_renamed_error(&target, &renamed));
            }
            return Ok(true);
        }

        // 着地。宛先に同名が在ればサーバーが自動で別名にする（実測）ので、上書きでも既存は
        // まだ無傷。
        let landed_name = self.fileops(verb, source, dst_repo, dst_dir)?;

        if overwriting {
            if landed_name == target {
                // 着地の間に既存が消えていた（競争）。着地物がそのまま目的名で、消す物は無い。
                return Ok(true);
            }
            // 着地物が無事に在る**今**初めて古い宛先を消す。
            block_on_async(self.client.delete_file(dst_repo, &target_inner))
                .and_then(|r| r)
                .map_err(|e| {
                    landed_remains(
                        &landed_name,
                        "deleting the existing file to overwrite it",
                        &e,
                    )
                })?;
        }

        if landed_name != target {
            let landed_inner = join_inner(dst_dir, &landed_name);
            let actual = self
                .rename_kind(dst_repo, &landed_inner, source.kind(), &target)
                .map_err(|e| landed_remains(&landed_name, "renaming it to the target name", &e))?;
            if actual != target {
                return Err(server_renamed_error(&target, &actual));
            }
        }
        Ok(true)
    }

    /// copy / move の共通ボディ。実宛先は捕捉しない（呼び出し側は空の実績を返す）。
    #[allow(clippy::too_many_arguments)]
    fn transfer_items(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut ConflictResolver,
        verb: Verb,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<(), AppError> {
        (|| -> Result<(), AppError> {
            let (dst_repo, dst_dir) = match parse_location(dest) {
                SeafileLocation::Root => {
                    return Err(reject_library_level("copy or move into the library list"));
                }
                SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
                SeafileLocation::Item { repo_id, path } => (repo_id, path),
            };
            self.ensure_open(&dst_repo)?;

            let total = srcs.len();
            for (i, src) in srcs.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let SeafileLocation::Item { repo_id, path } = parse_location(src) else {
                    return Err(reject_library_level("copy or move a library"));
                };
                self.ensure_open(&repo_id)?;
                let source = self.source_of(&repo_id, &path)?;
                // 宛先で名乗る名前（#1479）。衝突検出・「両方残す」・自己転送のガードがすべて
                // これで決まる。
                let name = crate::domain::file_system::dest_name_at(dest_names, i, &source.name);

                let outcome = self.transfer_one(
                    conflict,
                    verb,
                    &source,
                    &dst_repo,
                    &dst_dir,
                    &name,
                    cancellation_token,
                );
                if outcome? {
                    // 実際に送った項目だけ控える（スキップは入らない。#1387）。
                    sent.push(src.clone());
                    emit_progress(progress_callback, &name, i, total);
                }
            }
            Ok(())
        })()
    }

    /// 1 項目を削除する（種別に応じて file / dir エンドポイント）。
    fn delete_one(&self, path: &Path) -> Result<(), AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(reject_library_level("delete"));
        };
        // 実測: file エンドポイントは無いものでも 200 を返す。種別の判定を兼ねて存在を確かめる。
        let item = self.stat_inner(&repo_id, &path)?;
        if item.is_dir() {
            block_on_async(self.client.delete_dir(&repo_id, &path))?
        } else {
            block_on_async(self.client.delete_file(&repo_id, &path))?
        }
    }
}

// ─── 部品 ────────────────────────────────────────────────────────────────

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// 暗号化ライブラリの拒否。`InvalidPath` を選ぶのは、`ErrorDetail`（キー＋引数を表示時に解決）を
/// 運べて「この場所では操作できない」の意味に最も近いため（`PermissionDenied` は `String` で
/// 翻訳できない）。
fn encrypted_error(library_name: &str) -> AppError {
    AppError::InvalidPath(ErrorDetail::key_with(
        ENCRYPTED_LIBRARY_KEY,
        vec![("name", library_name.to_string())],
    ))
}

/// 競争でサーバーが要求と違う名前を付けたことの報告。**サーバー上には自動改名の項目が残る**。
fn server_renamed_error(requested: &str, actual: &str) -> AppError {
    AppError::AlreadyExists(format!(
        "{requested}: the name was taken concurrently, so the server named it '{actual}' \
         instead; the item remains on the server as '{actual}'"
    ))
}

/// 着地後の段階（古い宛先の削除・改名）が失敗したときの報告。着地物の実際の名前を残す。
fn landed_remains(landed_name: &str, step: &str, cause: &AppError) -> AppError {
    AppError::Io(std::io::Error::other(format!(
        "{step} failed: {cause}; the transferred item remains on the server as '{landed_name}'"
    )))
}

fn attributes_of(encrypted: bool, readonly: bool) -> u32 {
    let mut attributes = 0;
    if encrypted {
        attributes |= FILE_ATTRIBUTE_ENCRYPTED.0;
    }
    if readonly {
        attributes |= FILE_ATTRIBUTE_READONLY.0;
    }
    attributes
}

fn meta_of(repo: &SeafileRepo) -> RepoMeta {
    RepoMeta {
        name: repo.name.clone(),
        encrypted: repo.encrypted,
        readonly: repo.permission == "r",
    }
}

fn library_item(repo_id: &str, meta: &RepoMeta, mtime: Option<SystemTime>) -> FileItem {
    FileItem::new(
        meta.name.clone(),
        PathBuf::from(to_fs_path(repo_id, "/")),
        FileType::Directory,
        0,
        mtime,
        attributes_of(meta.encrypted, meta.readonly),
    )
}

fn dirent_item(repo_id: &str, parent_inner: &str, dirent: SeafileDirent) -> FileItem {
    let inner = join_inner(parent_inner, &dirent.name);
    let (file_type, size) = match dirent.kind {
        SeafileItemKind::Dir => (FileType::Directory, 0),
        SeafileItemKind::File => (FileType::File, dirent.size.unwrap_or(0)),
    };
    FileItem::new(
        dirent.name,
        PathBuf::from(to_fs_path(repo_id, &inner)),
        file_type,
        size,
        dirent.mtime,
        attributes_of(false, dirent.permission == "r"),
    )
}

/// 件数ベースの進捗を通知する（fileops はバイト進捗を返さないため 0 を入れる）。
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    name: &str,
    index: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

fn unsupported(message: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        message.to_string(),
    ))
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for SeafileFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let (repo_id, inner) = match parse_location(path) {
            // ルートはライブラリ一覧。同名のライブラリは別の path（repo_id）で別行に出す。
            SeafileLocation::Root => {
                let repos = block_on_async(self.client.list_repos())??;
                let mut items = Vec::with_capacity(repos.len());
                for repo in repos {
                    let meta = meta_of(&repo);
                    items.push(library_item(&repo.id, &meta, repo.mtime));
                    self.remember(&repo.id, meta);
                }
                sink.push_batch(items);
                return Ok(());
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };

        // 暗号化ライブラリの dir は 200 の空配列（実測）。空フォルダーに化けさせない。
        self.ensure_open(&repo_id)?;
        let dirents = block_on_async(self.client.list_dir(&repo_id, &inner))??;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let items: Vec<FileItem> = dirents
            .into_iter()
            .map(|d| dirent_item(&repo_id, &inner, d))
            .collect();
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `stat` の失敗を「無い」に畳まない（#2139）。404 は `PathNotFound` に写っているので
    /// それだけ `Ok(false)`。403・タイムアウトは `Err` のまま上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// Seafile は大小を区別する（`a.txt` と `A.txt` が共存する。実測）。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    /// ライブラリ（`/<repo_id>`）はライブラリ名。それ以外は `None`（既定の表示へ落とす）。
    /// 表示のたびに通信しないよう**控え済みのときだけ**答える（一覧・`get_item` で控える）。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        match parse_location(path) {
            SeafileLocation::Library { repo_id } => self.cached(&repo_id).map(|m| m.name),
            _ => None,
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(AppError::InvalidPath(
                "cannot read a library or the library list as a file"
                    .to_string()
                    .into(),
            ));
        };
        self.ensure_open(&repo_id)?;
        open_reader(&self.client, &repo_id, &path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    /// クライアントごと無効化する（#1593）。API トークンをクライアントが保持しているので、
    /// ここを塞がないと、キャッシュから外したあともタブや実行中ジョブが掴んだ `Arc` で操作を
    /// 続けられてしまう。
    fn retire(&self) {
        self.client.retire();
    }
}

// ─── Web で開く ──────────────────────────────────────────────────────────

/// URL のパス部のセグメントをパーセントエンコードして `/` で連結する（先頭にも `/`）。
fn encode_path(inner: &str) -> String {
    inner
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{}", urlencoding::encode(s)))
        .collect()
}

impl WebOpenableFileSystem for SeafileFileSystem {
    /// ファイル `{origin}/lib/{repo_id}/file{path}`、フォルダー `{origin}/library/{repo_id}/{名前}{path}`、
    /// ライブラリ `{origin}/library/{repo_id}/{名前}/`、ルート `{origin}/`（未ログインならログイン画面へ）。
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        let origin = self.client.endpoint().origin();
        match parse_location(path) {
            SeafileLocation::Root => Ok(format!("{origin}/")),
            SeafileLocation::Library { repo_id } => {
                let meta = self.repo_meta(&repo_id)?;
                Ok(format!(
                    "{origin}/library/{}/{}/",
                    urlencoding::encode(&repo_id),
                    urlencoding::encode(&meta.name)
                ))
            }
            SeafileLocation::Item { repo_id, path } => {
                let item = self.stat_inner(&repo_id, &path)?;
                let meta = self.repo_meta(&repo_id)?;
                if item.is_dir() {
                    Ok(format!(
                        "{origin}/library/{}/{}{}",
                        urlencoding::encode(&repo_id),
                        urlencoding::encode(&meta.name),
                        encode_path(&path)
                    ))
                } else {
                    Ok(format!(
                        "{origin}/lib/{}/file{}",
                        urlencoding::encode(&repo_id),
                        encode_path(&path)
                    ))
                }
            }
        }
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for SeafileFileSystem {
    /// `parent_path` の直下に `name` のフォルダーを作る。
    ///
    /// 実測: mkdir は同名が在っても失敗せず `name (1)` で成功する。事前に宛先を確かめ、返った
    /// `obj_name` が要求と違えば（競争）黙って成功にせず `AlreadyExists` で報告する。
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let (repo_id, parent_inner) = match parse_location(parent_path) {
            SeafileLocation::Root => {
                return Err(reject_library_level("create a folder here"));
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        self.ensure_open(&repo_id)?;
        let inner = join_inner(&parent_inner, name);
        self.ensure_free(&repo_id, &inner)?;
        let actual = block_on_async(self.client.mkdir(&repo_id, &inner))??;
        if actual != name {
            return Err(server_renamed_error(name, &actual));
        }
        Ok(PathBuf::from(to_fs_path(&repo_id, &inner)))
    }

    fn supports_native_transfer(&self) -> bool {
        // fileops/copy|move でサーバー側に転送できる。
        true
    }

    /// 事前確認（`ensure_free`）で既存を避け、競争で同名が現れてサーバーが自動改名した場合も、
    /// 今作ったばかりの空ファイルを削除して `AlreadyExists` を返す＝既存を変えず、改名された
    /// 実体も残さない（#2627）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let (repo_id, parent_inner) = match parse_location(parent_path) {
            SeafileLocation::Root => {
                return Err(reject_library_level("create a file here"));
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        self.ensure_open(&repo_id)?;
        let inner = join_inner(&parent_inner, base_name);
        self.ensure_free(&repo_id, &inner)?;
        let actual = block_on_async(self.client.create_file(&repo_id, &inner))??;
        if actual != base_name {
            // サーバーが `x (1).ext` として作ってしまった空ファイルを取り消す。取り消せなければ、
            // 残った名前を伝える従来のエラーにする。
            let renamed_inner = join_inner(&parent_inner, &actual);
            return Err(
                match block_on_async(self.client.delete_file(&repo_id, &renamed_inner)) {
                    Ok(Ok(())) => AppError::AlreadyExists(to_fs_path(&repo_id, &inner)),
                    _ => server_renamed_error(base_name, &actual),
                },
            );
        }
        Ok(PathBuf::from(to_fs_path(&repo_id, &inner)))
    }

    /// 改名。ファイルとフォルダーでエンドポイントが別（種別は `get_item` で判定）。
    ///
    /// 実測: 既存名への改名は失敗せず自動改名で成功するので、事前に宛先を確かめる。大小だけの
    /// 改名（`a.txt` → `A.txt`）は `Exact` の比較で別名なので、`A.txt` の存在だけを見る（現名の
    /// `a.txt` に自分自身でヒットしない。サーバーは大小を区別する）。現名と完全に同じ名前への
    /// 改名は何もしない（送ると自動改名される）。
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(target) else {
            return Err(reject_library_level("rename"));
        };
        let source = self.source_of(&repo_id, &path)?;
        if source.name == new_name {
            return Ok(());
        }
        self.ensure_free(&repo_id, &join_inner(&source.parent, new_name))?;
        let actual = self.rename_kind(&repo_id, &path, source.kind(), new_name)?;
        if actual != new_name {
            return Err(server_renamed_error(new_name, &actual));
        }
        Ok(())
    }

    /// 削除物はサーバー側のライブラリのごみ箱へ入る。**単一項目の恒久削除 API は無い**ので、
    /// 「ごみ箱を経由しない恒久削除」を宣言しない（[`supports_permanent_delete`] は既定の偽。
    /// UI は恒久削除を要求せず通常削除へ倒す）。
    ///
    /// [`supports_permanent_delete`]: WritableFileSystem::supports_permanent_delete
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // ごみ箱内パスは捕捉できない → 空 Vec を返し非可逆（Undo 対象外）とする。
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// 失敗しても消せた分の実績を返す（#1764）。1 件ずつ消すので途中で落ちてもそこまでは消えている。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                self.delete_one(path)?;
                deleted.push(path.clone());
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                emit_progress(progress_callback, &name, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// 恒久削除は持たない（`supports_permanent_delete` は偽。削除はライブラリのごみ箱へ入り、
    /// 単一項目を恒久削除する API が無い）。`delete_items_partial` と対で override しておく
    /// （#1764 の対の規約）——既定の非 partial 版への委譲に任せず、何も消していないことを
    /// 実績つきで明示する。
    fn delete_items_permanently_partial(
        &self,
        _paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        (
            DeleteOutcome::none(),
            Err(crate::domain::file_system::unsupported_permanent_delete_err()),
        )
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Copy,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        result.map(|()| Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        result.map(|()| Vec::new())
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let mut server_copied = Vec::new();
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Copy,
            progress_callback,
            cancellation_token,
            &mut server_copied,
        );
        // サーバー内コピーなので着地は名指せない。実際に送った項目だけを報せる（#1387）。
        (
            NativeCopyOutcome {
                server_copied: Some(server_copied),
                ..NativeCopyOutcome::default()
            },
            result,
        )
    }

    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        (NativeCopyOutcome::default(), result)
    }

    /// `dest_dir` の直下に `new_name` で複製する。fileops で着地させ、サーバーが付けた名前
    /// （同じ親なら `x (1)`）が `new_name` と違えば `new_name` へ改名する（呼び出し規約どおりの名前）。
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let SeafileLocation::Item { repo_id, path } = parse_location(src) else {
            return (None, Err(reject_library_level("duplicate")));
        };
        let (dst_repo, dst_dir) = match parse_location(dest_dir) {
            SeafileLocation::Root => {
                return (
                    None,
                    Err(reject_library_level("duplicate into the library list")),
                );
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        let prepare = || -> Result<Source, AppError> {
            self.ensure_open(&repo_id)?;
            self.ensure_open(&dst_repo)?;
            let source = self.source_of(&repo_id, &path)?;
            let own_prefix = format!("{}/", source.inner.trim_end_matches('/'));
            if source.is_dir()
                && repo_id == dst_repo
                && (dst_dir == source.inner || dst_dir.starts_with(&own_prefix))
            {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot duplicate {} into itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
            self.ensure_free(&dst_repo, &join_inner(&dst_dir, new_name))?;
            Ok(source)
        };
        let source = match prepare() {
            Ok(s) => s,
            Err(e) => return (None, Err(e)),
        };
        if is_cancelled(cancellation_token) {
            return (None, Err(AppError::OperationCancelled));
        }
        let landed_name = match self.fileops(Verb::Copy, &source, &dst_repo, &dst_dir) {
            Ok(n) => n,
            Err(e) => return (None, Err(e)),
        };
        let at = |name: &str| PathBuf::from(to_fs_path(&dst_repo, &join_inner(&dst_dir, name)));
        if landed_name == new_name {
            return (Some(at(&landed_name)), Ok(()));
        }
        let landed_inner = join_inner(&dst_dir, &landed_name);
        match self.rename_kind(&dst_repo, &landed_inner, source.kind(), new_name) {
            Ok(actual) if actual == new_name => (Some(at(new_name)), Ok(())),
            Ok(actual) => (
                Some(at(&actual)),
                Err(server_renamed_error(new_name, &actual)),
            ),
            Err(e) => (
                Some(at(&landed_name)),
                Err(landed_remains(
                    &landed_name,
                    "renaming it to the requested name",
                    &e,
                )),
            ),
        }
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(unsupported(
            "Seafile does not allow the modification time of an item to be set",
        ))
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(unsupported(
            "Seafile does not support changing file attributes",
        ))
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(reject_library_level("write here"));
        };
        self.ensure_open(&repo_id)?;
        let (parent, name) = parent_and_name(&path);
        Ok(Box::new(SeafileWriter::start(
            &self.client,
            &repo_id,
            &parent,
            &name,
            size_hint,
            progress_callback,
            cancellation_token,
        )?))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
