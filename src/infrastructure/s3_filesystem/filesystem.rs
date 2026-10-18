//! `FileSystem` / [`WritableFileSystem`] の S3 実装（#407）。
//!
//! 非同期 reqwest（[`S3Client`]）を [`block_on_async`] で同期契約へ橋渡しする
//! （WebDAV / クラウド基盤と同じ async→sync 方式）。
//!
//! # 階層の見せ方
//!
//! S3 のキー空間はフラットなので、`ListObjectsV2` の `delimiter=/` が返す
//! `CommonPrefixes` をフォルダーとして見せる（詳細は [`path`](super::path) のモジュール
//! ドキュメント）。ルート（`/`）は**バケット一覧**で、バケットがフォルダーに見える。
//!
//! # サーバーサイド copy と、その代償
//!
//! `CopyObject` があるため同一エンドポイント内のコピーはダウンロード＋アップロードなしに
//! 完結する。[`supports_native_transfer`](WritableFileSystem::supports_native_transfer) を
//! `true` にするので、**衝突解決は本 FS の責務**になる（#1153 と同じ責務分担）。
//!
//! ただし WebDAV の `Overwrite: F` に当たる仕組みが S3 には無い——`PutObject` も
//! `CopyObject` も**無条件に上書きする**。したがって「投げて 412 で気付く」形は取れず、
//! **転送の前に宛先の存在を確かめる**（1 往復増える）。ここを省くと既存を無確認で壊す。
//!
//! # 再帰操作
//!
//! S3 にはフォルダーの再帰コピー・再帰削除が無い。フォルダーが対象のときは
//! `delimiter` 無しの `ListObjectsV2` で配下のキーを全部集め、1 件ずつ処理する。
//! 途中でキャンセルを見るのはこのループの中。
//!
//! [`block_on_async`]: crate::infrastructure::async_utils::block_on_async

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    WritableFileSystem, exists_from_lookup, split_transfer_result,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::s3_filesystem::client::S3Client;
use crate::infrastructure::s3_filesystem::path::{
    S3Location, join_key, key_base_name, parse_location, prefix_display_name, reject_bucket_level,
    to_fs_path,
};
use crate::infrastructure::s3_filesystem::transfer::{S3Writer, open_read, part_size_for};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// 「両方残す」で試す候補名の上限（暴走止め。WebDAV と同じ）。
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// S3 エンドポイント 1 つ（＋アクセスキー 1 組）を表すファイルシステム。
pub struct S3FileSystem {
    client: Arc<S3Client>,
    /// 表示・エラーメッセージ用のエンドポイント名。
    endpoint_label: String,
}

impl S3FileSystem {
    pub fn new(client: Arc<S3Client>, endpoint_label: String) -> Self {
        Self {
            client,
            endpoint_label,
        }
    }

    pub fn client(&self) -> &Arc<S3Client> {
        &self.client
    }

    /// 単一項目のメタデータ。
    ///
    /// オブジェクトかフォルダーかを **最大 2 往復**で判定する:
    ///
    /// 1. `HeadObject` が通ればファイル。
    /// 2. 通らなければ `prefix={key}/` で 1 件だけ列挙し、何か返ればフォルダー
    ///    （明示フォルダーのマーカー `key/` もここに現れるので、マーカー用の
    ///    `HeadObject` を別に投げる必要は無い）。
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        let location = parse_location(path);
        match &location {
            S3Location::Root => Ok(FileItem::new(
                self.endpoint_label.clone(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            )),
            S3Location::Bucket { bucket } => {
                block_on_async(self.client.head_bucket(bucket))??;
                Ok(dir_item(bucket, &to_fs_path(bucket, "")))
            }
            S3Location::Object { bucket, key } => {
                match block_on_async(self.client.head_object(bucket, key))? {
                    Ok(meta) => {
                        return Ok(FileItem::new(
                            key_base_name(key),
                            PathBuf::from(to_fs_path(bucket, key)),
                            FileType::File,
                            meta.size,
                            meta.last_modified,
                            0,
                        ));
                    }
                    // オブジェクトとしては無い＝フォルダーかもしれないので続ける。
                    Err(AppError::PathNotFound(_)) => {}
                    // **権限・通信・署名の失敗は潰さない。** ここで握り潰すと呼び出し側の
                    // `dest_exists` が「無い」と読み、無確認の上書きへ進む。
                    Err(e) => return Err(e),
                }
                let page = block_on_async(self.client.list_objects_v2(
                    bucket,
                    &format!("{}/", key.trim_end_matches('/')),
                    None,
                    None,
                ))??;
                if page.objects.is_empty() && page.common_prefixes.is_empty() {
                    return Err(AppError::PathNotFound(format!(
                        "{}{}",
                        self.endpoint_label,
                        to_fs_path(bucket, key)
                    )));
                }
                Ok(dir_item(&key_base_name(key), &to_fs_path(bucket, key)))
            }
        }
    }

    /// `prefix` 配下のキーを**再帰的に**すべて集める（フォルダーのコピー・削除用）。
    ///
    /// 明示フォルダーのマーカー（キーがちょうど `prefix` のオブジェクト）も**自然に含まれる**
    /// ——`prefix` 自身が `prefix` で始まるため。したがって呼び出し側がマーカーを別途
    /// 消したり作ったりする必要は無い（実測: 別途消すと同じキーへ DELETE が 2 回飛ぶ）。
    fn collect_keys(
        &self,
        bucket: &str,
        prefix: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<(String, u64)>, AppError> {
        let mut keys: Vec<(String, u64)> = Vec::new();
        let mut token: Option<String> = None;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let page = block_on_async(self.client.list_objects_v2(
                bucket,
                prefix,
                None,
                token.as_deref(),
            ))??;
            keys.extend(page.objects.into_iter().map(|o| (o.key, o.size)));
            match page.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(keys)
    }

    /// 対象がフォルダーなら配下の全キー、ファイルならそのキー 1 件を `(キー, サイズ)` で返す。
    ///
    /// 第 2 要素はフォルダーかどうか（宛先キーの組み立て方が変わる）。
    ///
    /// サイズを一緒に返すのは、コピーで **5 GiB 超は単一 `CopyObject` を使えない**ため
    /// （[`S3Client::copy_object_sized`] が分岐に使う）。一覧の応答に元から入っている値なので
    /// 追加の往復は要らない。
    ///
    /// # オブジェクトとプレフィックスは同名で共存できる
    ///
    /// S3 は `foo` というオブジェクトと `foo/bar.txt` を**同時に持てる**。親を一覧すると
    /// ファイル `foo` とフォルダー `foo` の両方が出るが、FS 境界のパスはどちらも
    /// `/バケット/foo` になり区別が付かない。「オブジェクトを優先」で畳むと、**フォルダーを
    /// 削除・移動したつもりでファイルの方が消える**。
    ///
    /// そこで破壊的操作の入口であるここで両方の存在を確かめ、**衝突していたら投げる前に
    /// 止める**。誤った実体を壊すより、扱えないと言うほうがよい。
    /// （表示だけの [`Self::stat`] はオブジェクトを優先したままにしてある——読み取りは
    /// どちらを選んでも実体を壊さないうえ、`get_item` は列挙のたびに走るホットパスなので。）
    fn expand_source(
        &self,
        bucket: &str,
        key: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<(String, u64)>, bool), AppError> {
        let object = match block_on_async(self.client.head_object(bucket, key))? {
            Ok(meta) => Some(meta),
            Err(AppError::PathNotFound(_)) => None,
            // 権限・通信・署名の失敗を「無い」に潰さない（`dest_exists` と同じ判断）。
            Err(e) => return Err(e),
        };
        let prefix = format!("{}/", key.trim_end_matches('/'));
        let children = self.collect_keys(bucket, &prefix, cancel)?;

        match (object, children.is_empty()) {
            // オブジェクトだけ ＝ ファイル。
            (Some(meta), true) => Ok((vec![(key.to_string(), meta.size)], false)),
            // プレフィックスだけ ＝ フォルダー。
            (None, false) => Ok((children, true)),
            // どちらも無い。
            (None, true) => Err(AppError::PathNotFound(format!(
                "{}{}",
                self.endpoint_label,
                to_fs_path(bucket, key)
            ))),
            // **両方ある。** どちらを操作すべきか決められないので手前で止める。
            (Some(_), false) => Err(AppError::InvalidPath(
                format!(
                    "{}{} is both an object and a folder prefix in S3; \
                 rename one of them before copying, moving or deleting it",
                    self.endpoint_label,
                    to_fs_path(bucket, key)
                )
                .into(),
            )),
        }
    }

    /// 宛先に同名の項目があるか（ファイル・フォルダーのどちらでも真）。
    ///
    /// **「確認できなかった」を「存在しない」に潰さない。** `is_ok()` で畳むと
    /// `AccessDenied`・タイムアウト・TLS/署名エラー・XML 解析失敗まで「無い」になり、
    /// その直後の `CopyObject`（S3 は無条件に上書きする）が**既存の宛先を無確認で壊す**。
    /// 判定できたときだけ真偽を返し、それ以外は転送を止めるためエラーを伝播する。
    ///
    /// 判定そのものは `try_exists` と同じ（#2139）。
    fn dest_exists(&self, bucket: &str, key: &str) -> Result<bool, AppError> {
        self.try_exists(Path::new(&to_fs_path(bucket, key)))
    }

    /// 競合ダイアログへ渡す比較材料（#801 / #1186）。取れなかった側は空のまま渡す。
    fn conflict_info(&self, src: &Path, dest: &Path, name: &str) -> ConflictInfo {
        let stat = |p: &Path| self.stat(p).ok();
        let side = |item: Option<&FileItem>| item.map(ConflictSide::of).unwrap_or_default();
        let existing = stat(dest);
        let info = ConflictInfo::new(name, side(stat(src).as_ref()), side(existing.as_ref()));
        match existing {
            Some(item) => info.with_dest_name(item.name),
            None => info,
        }
    }

    /// 1 項目を転送する（コピー or 移動）。戻り値は「実際に転送したか」（`false` は Skip）。
    ///
    /// **S3 には「既存なら失敗する」書き込みが無い**ので、宛先の存在を先に確かめてから
    /// [`ConflictResolver`] に従う。確認を省くと既存を無確認で上書きしてしまう（#1153）。
    #[allow(clippy::too_many_arguments)]
    fn transfer_one(
        &self,
        conflict: &mut ConflictResolver,
        src_bucket: &str,
        src_key: &str,
        dest_bucket: &str,
        dest_parent_key: &str,
        name: &str,
        delete_source: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let (keys, is_dir) = self.expand_source(src_bucket, src_key, cancel)?;
        let mut dest_name = name.to_string();
        let src_prefix = format!("{}/", src_key.trim_end_matches('/'));

        // **自分自身・自分の配下への転送を弾く。衝突確認より前で。**
        //
        // move は「コピーしてから消す」ので、宛先が転送元と同じキーになると
        // *自分自身をコピーしてから消す* ことになり、実体が消える（#1153 で
        // フラット ID 系に同型のデータ損失があった）。フォルダーを自分の配下へ移すと、
        // 先に集めた `keys` の外へ複製が生まれたうえで元が消え、木が壊れる。
        //
        // 衝突確認の**前**に置くのが要点。後ろに置くと、宛先がたまたま存在するときに
        // 「どうせ断る転送」の上書き確認を先にユーザーへ見せてしまう（実測して判明）。
        //
        // UI 側にも no-op ガード（`domain::drop_target::is_redundant_transfer`）と
        // 自己/子孫ガードがあるが、それらは入口ごとの防御で、入口が増えるたびに
        // 取りこぼしが再発する（#1274 の教訓）。実体を壊す側の操作は FS でも止める。
        if src_bucket == dest_bucket {
            if join_key(dest_parent_key, name) == src_key {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} onto itself",
                        to_fs_path(src_bucket, src_key)
                    )
                    .into(),
                ));
            }
            if is_dir && (dest_parent_key == src_key || dest_parent_key.starts_with(&src_prefix)) {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} into itself",
                        to_fs_path(src_bucket, src_key)
                    )
                    .into(),
                ));
            }
        }

        if self.dest_exists(dest_bucket, &join_key(dest_parent_key, &dest_name))? {
            let src_path = PathBuf::from(to_fs_path(src_bucket, src_key));
            let dest_path = PathBuf::from(to_fs_path(
                dest_bucket,
                &join_key(dest_parent_key, &dest_name),
            ));
            // 比較材料は尋ねると決まったときだけ集める（「すべて〜」確定後の往復を省く）。
            let info = if conflict.needs_conflict_info() {
                self.conflict_info(&src_path, &dest_path, name)
            } else {
                ConflictInfo::named(name)
            };
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // フォルダー同士の上書きは、既存の中身ごと消すことになり Explorer の
                    // 「マージして 1 件ずつ尋ねる」と結果が別物になる（#1102 / #1124 と
                    // 同じ判断）。投げる前に止める。
                    if is_dir {
                        return Err(AppError::OverwriteUnsupported(dest_name));
                    }
                    // `CopyObject` は無条件に上書きするので、このまま進めればよい。
                }
                ConflictResolution::KeepBoth => {
                    dest_name = self.pick_free_name(dest_bucket, dest_parent_key, name)?;
                }
            }
        }

        let dest_key_base = join_key(dest_parent_key, &dest_name);
        for (key, size) in &keys {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let dest_key = if is_dir {
                // 配下の相対キーを宛先フォルダーの下へ移し替える。
                let relative = key.strip_prefix(&src_prefix).unwrap_or(key);
                format!("{dest_key_base}/{relative}")
            } else {
                dest_key_base.clone()
            };
            block_on_async(self.client.copy_object_sized(
                src_bucket,
                key,
                dest_bucket,
                &dest_key,
                *size,
            ))??;
        }

        if delete_source {
            // 移動は「コピーしてから消す」。**先に消すと失敗時に実体を失う**ため順序は固定
            // （#1153 と同じ判断）。フォルダーマーカーは `keys` に含まれている。
            for (key, _) in &keys {
                block_on_async(self.client.delete_object(src_bucket, key))??;
            }
        }
        Ok(true)
    }

    /// 「両方残す」で使う空き名を探す（`foo.txt` → `foo~1.txt`）。
    fn pick_free_name(
        &self,
        bucket: &str,
        parent_key: &str,
        name: &str,
    ) -> Result<String, AppError> {
        let mut taken = vec![name.to_string()];
        for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
            let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
            if !self.dest_exists(bucket, &join_key(parent_key, &candidate))? {
                return Ok(candidate);
            }
            taken.push(candidate);
        }
        Err(AppError::AlreadyExists(join_key(parent_key, name)))
    }

    /// copy / move の共通ボディ。
    #[allow(clippy::too_many_arguments)]
    fn transfer_items(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut ConflictResolver,
        delete_source: bool,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_location = parse_location(dest);
        let Some(dest_bucket) = dest_location.bucket() else {
            // ルート（バケット一覧）へは置けない＝バケット作成になる。
            return Err(reject_bucket_level("copy or move into the bucket list"));
        };
        let dest_parent_key = dest_location.key().trim_end_matches('/').to_string();

        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_location = parse_location(src);
            let (Some(src_bucket), src_key) = (src_location.bucket(), src_location.key()) else {
                return Err(reject_bucket_level("copy or move the bucket list"));
            };
            if src_key.is_empty() {
                // バケット丸ごとの転送は宛先にバケット作成が要る（スコープ外）。
                return Err(reject_bucket_level("copy or move a whole bucket"));
            }
            // 宛先で名乗る名前（#1479）。[`Self::transfer_one`] は `name` を**宛先側の名前**
            // として使う——衝突検出のキー・「両方残す」の別名・自己転送のガードがすべてこれで
            // 決まる——ので、畳んだ名前はここで差し替えるだけで全部に効く。
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &key_base_name(src_key));
            let transferred = self.transfer_one(
                conflict,
                src_bucket,
                src_key,
                dest_bucket,
                &dest_parent_key,
                &name,
                delete_source,
                cancellation_token,
            )?;
            if transferred {
                // 実際に送った項目の出所（スキップは入らない。#1387）。
                sent.push(src.clone());
                emit_progress(progress_callback, &name, i, total);
            }
        }
        // 実宛先（「両方残す」の別名）を捕捉して返さない → 非可逆（Undo 対象外）。
        Ok(Vec::new())
    }
}

/// フォルダーの [`FileItem`]。
fn dir_item(name: &str, fs_path: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(fs_path),
        FileType::Directory,
        0,
        None,
        0,
    )
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// 件数ベースの進捗を通知する（S3 の単位操作はバイト進捗を返さないため 0 を入れる）。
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

/// フォルダー優先＋名前順（大小無視）に整える。S3 の返却順はキーのバイト順で、
/// フォルダーとファイルが混ざるため、他 FS と揃えてクライアント側で並べ直す。
fn sort_items(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for S3FileSystem {
    /// エンドポイント identity とアクセスキー ID に `/バケット/キー` を載せる（#2714）。
    /// `S3SchemeProvider::resolve` が `(host, port, user, secure)` で同じ FS を引く。
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        let endpoint = self.client.endpoint();
        Some(VirtualPath::S3 {
            host: endpoint.host.clone(),
            port: endpoint.port,
            user: self.client.access_key_id().to_string(),
            path: path.to_string_lossy().into_owned(),
            secure: endpoint.secure,
        })
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let location = parse_location(path);

        // ルートはバケット一覧。
        let Some(bucket) = location.bucket() else {
            let buckets = block_on_async(self.client.list_buckets())??;
            let mut items: Vec<FileItem> = buckets
                .into_iter()
                .map(|b| {
                    FileItem::new(
                        b.name.clone(),
                        PathBuf::from(to_fs_path(&b.name, "")),
                        FileType::Directory,
                        0,
                        b.creation_date,
                        0,
                    )
                })
                .collect();
            sort_items(&mut items);
            sink.push_batch(items);
            return Ok(());
        };

        let prefix = location.listing_prefix();
        let mut token: Option<String> = None;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let page = block_on_async(self.client.list_objects_v2(
                bucket,
                &prefix,
                Some("/"),
                token.as_deref(),
            ))??;

            let mut items: Vec<FileItem> =
                Vec::with_capacity(page.common_prefixes.len() + page.objects.len());
            for child_prefix in &page.common_prefixes {
                items.push(dir_item(
                    &prefix_display_name(child_prefix),
                    &to_fs_path(bucket, child_prefix),
                ));
            }
            for object in page.objects {
                // 明示フォルダーのマーカー（このフォルダー自身）は中身ではないので隠す。
                // 出すと、フォルダーを開くたびに自分自身が子として並ぶ。
                if object.key == prefix {
                    continue;
                }
                items.push(FileItem::new(
                    key_base_name(&object.key),
                    PathBuf::from(to_fs_path(bucket, &object.key)),
                    FileType::File,
                    object.size,
                    object.last_modified,
                    0,
                ));
            }
            sort_items(&mut items);
            sink.push_batch(items);

            match page.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `stat` の失敗を「無い」に畳まない（#2139）。404 相当は `PathNotFound` に写っている
    /// ので、それだけ `Ok(false)`。`AccessDenied`・タイムアウト・署名エラーは `Err` のまま
    /// 上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// S3 のキーはバイト列として比較され、**大小を区別する**（`A.txt` と `a.txt` は共存できる）。
    /// 粗く畳むと別物どうしが衝突と読まれ、上書きの後始末が無関係なオブジェクトを消す（#1162）。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(AppError::InvalidPath(
                "cannot read the bucket list as a file".to_string().into(),
            ));
        };
        if key.is_empty() {
            return Err(AppError::InvalidPath(
                format!("cannot read the bucket {bucket} as a file").into(),
            ));
        }
        let request = self.client.get_object_request(bucket, key)?;
        open_read(request, format!("GET /{bucket}/{key}"))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// クライアントごと無効化する（#1593）。S3 は接続プールを持たない代わりに
    /// **アクセスキーをクライアントが保持している**ため、ここを塞がないと、キャッシュから
    /// 外したあともタブや実行中ジョブが掴んだ `Arc` で操作を続けられてしまう。詳細は
    /// [`S3Client::retire`]。
    fn retire(&self) {
        self.client.retire();
    }

    // `as_web_openable` は実装しない。S3 のオブジェクト URL は既定で非公開のため、
    // ブラウザーに渡しても 403 になる。署名付き URL（有効期限つき）を出す選択肢はあるが、
    // 「NextFiler の資格情報で作った一時 URL を外部アプリへ渡す」判断が要るので別 Issue とする。
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for S3FileSystem {
    /// `parent_path` の直下に `name` のフォルダーを作る。
    ///
    /// S3 にフォルダーは無いので、`key/` という 0 バイトのマーカーを置く
    /// （AWS コンソールと同じ慣習）。
    ///
    /// **空の名前はここへ来ない**（#1871）。来ると `join_key` が空を吸収してマーカーのキーが
    /// バケット直下では `/` だけ・キー配下では**親自身のキー**になり、前者は `/` という名前の
    /// 実体を残し、後者は何も増えないのに成功として報告される。関門は
    /// [`WritableFileSystem::create_dir`] 側の 1 本。
    ///
    /// ここで弾くのは**親がルート**のときだけ（#1855）。バケットの作成はスコープ外（#407）だが、
    /// バケット直下へのフォルダー作成は通す——判定を [`create_file`](Self::create_file) と同じ
    /// `location.bucket()` で行うのはそのため。親自身を見るようになったので、フルパスを受けて
    /// いたころの `S3Location::Object` 決め打ちのままだと、バケット直下（親が
    /// [`S3Location::Bucket`]）を誤って弾く。
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let location = parse_location(parent_path);
        let Some(bucket) = location.bucket() else {
            // ルート直下＝バケット作成。
            return Err(reject_bucket_level("create a folder here"));
        };
        let key = join_key(location.key(), name);
        let marker = format!("{}/", key.trim_end_matches('/'));
        block_on_async(self.client.put_object(bucket, &marker, Vec::new()))??;
        Ok(PathBuf::from(to_fs_path(bucket, &key)))
    }

    fn supports_native_transfer(&self) -> bool {
        // CopyObject でサーバーサイドコピーができる（move は copy + delete）。
        true
    }

    /// `create_file` は `If-None-Match: *` 付きの PUT なので既存を変えない（#2627）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let location = parse_location(parent_path);
        let Some(bucket) = location.bucket() else {
            return Err(reject_bucket_level("create a file here"));
        };
        let key = join_key(location.key(), base_name);
        block_on_async(self.client.put_object_if_absent(bucket, &key))??;
        Ok(PathBuf::from(to_fs_path(bucket, &key)))
    }

    /// 改名は「同じ親の中への移動」。S3 に改名 API は無いのでコピー＋削除になる。
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let location = parse_location(target);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level("rename"));
        };
        if key.is_empty() {
            return Err(reject_bucket_level("rename a bucket"));
        }
        let parent_key = match key.rfind('/') {
            Some(pos) => key[..pos].to_string(),
            None => String::new(),
        };
        let dest_key = join_key(&parent_key, new_name);
        if self.dest_exists(bucket, &dest_key)? {
            return Err(AppError::AlreadyExists(dest_key));
        }

        let (keys, is_dir) = self.expand_source(bucket, key, None)?;
        let src_prefix = format!("{}/", key.trim_end_matches('/'));
        for (source, size) in &keys {
            let target_key = if is_dir {
                let relative = source.strip_prefix(&src_prefix).unwrap_or(source);
                format!("{dest_key}/{relative}")
            } else {
                dest_key.clone()
            };
            block_on_async(self.client.copy_object_sized(
                bucket,
                source,
                bucket,
                &target_key,
                *size,
            ))??;
        }
        // フォルダーマーカーは `keys` に含まれている（[`Self::collect_keys`] 参照）。
        for (source, _) in &keys {
            block_on_async(self.client.delete_object(bucket, source))??;
        }
        Ok(())
    }

    /// S3 にごみ箱の概念は無く、`DeleteObject` は恒久削除（#862）。
    ///
    /// バージョニングを有効にしたバケットでは以前のバージョンが残るが、UI から
    /// 復元する手段を持たない以上「復元できる」と宣言すべきではない。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// プロトコルにごみ箱が無く削除は恒久なので、仮想ごみ箱へ退避できる（#1434）。
    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        true
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // ごみ箱が無い → 空 Vec を返し非可逆（Undo 対象外）とする。
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// 失敗しても消せた分の実績を返す（#1764）。1 件ずつ消していくので**途中で落ちても
    /// そこまでは消えている**——`Err` にすると戻せない削除が履歴から落ち、直後の Undo が
    /// 一つ前の無関係な操作を取り消す。復元の材料（ごみ箱内パス）は持てないので、
    /// 返るのは「消えたか」の印だけ。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // **トップレベルが消え切ったか**と**配下キーだけ消えたか**は別物（#1764）。前者は
        // 履歴とタグ追従が「この項目に触ってよい」と読む同一性、後者は「何かは失われた」の印。
        // 兼ねると、フォルダーの配下だけ消えた状態でそのフォルダーのタグまで落ちる。
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut destroyed = false;
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let location = parse_location(path);
                let (Some(bucket), key) = (location.bucket(), location.key()) else {
                    return Err(reject_bucket_level("delete the bucket list"));
                };
                if key.is_empty() {
                    return Err(reject_bucket_level("delete a bucket"));
                }

                // フォルダーなら配下の全キー（マーカーを含む）、ファイルならそのキー 1 件。
                let (keys, _is_dir) = self.expand_source(bucket, key, cancellation_token)?;
                for (target, _) in &keys {
                    if is_cancelled(cancellation_token) {
                        return Err(AppError::OperationCancelled);
                    }
                    block_on_async(self.client.delete_object(bucket, target))??;
                    // 配下を 1 つでも消したら実体は変わっている（トップレベルが残っていても）。
                    destroyed = true;
                }
                emit_progress(progress_callback, &key_base_name(key), i, total);
                // 配下を消し切ったのでこのトップレベル項目は消えた。
                deleted.push(path.clone());
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, destroyed, &result),
            result,
        )
    }
    /// 通常の削除が元から恒久削除なので、[`Self::delete_items_partial`] と同じ（#1764）。
    ///
    /// 既定実装は非 partial 版へ委譲するため**部分実績を落とす**——`Shift+Delete` で途中まで
    /// 消えたことが履歴に載らず、直後の `Z` が一つ前の無関係な操作を取り消す。恒久削除を
    /// 宣言できているかの門は既定と同じくここで通す。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
    }

    /// 空のディレクトリを 1 つ消す（#2029）。
    ///
    /// S3 にディレクトリは無く、フォルダーはマーカーキー（`key/` の 0 バイト）+
    /// `CommonPrefixes` で表現される。マーカーの `DeleteObject` は子に一切触れないので、
    /// 確認と削除の間に競争が入っても失うものは無い——契約の「空でなければ失敗する」は
    /// 確認の 1 往復（配下の列挙）で満たす。
    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level("remove the bucket list"));
        };
        if key.is_empty() {
            return Err(reject_bucket_level("remove a bucket"));
        }
        let prefix = format!("{}/", key.trim_end_matches('/'));
        let page = block_on_async(self.client.list_objects_v2(bucket, &prefix, None, None))??;
        let has_other_children = page.objects.iter().any(|o| o.key != prefix);
        if has_other_children || page.next_continuation_token.is_some() {
            return Err(AppError::InvalidPath(format!("not empty: {prefix}").into()));
        }
        block_on_async(self.client.delete_object(bucket, &prefix))??;
        Ok(crate::domain::file_system::EmptyDirRemoval::Removed)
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
        self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            false,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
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
        // 既定実装と同じ組み立てに、実際に送った項目の控えを足す（#1387）。
        let mut sent = Vec::new();
        let (dests, result) = split_transfer_result(self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            false,
            progress_callback,
            cancellation_token,
            &mut sent,
        ));
        (
            NativeCopyOutcome {
                server_copied: Some(sent),
                ..NativeCopyOutcome::from_dests(dests)
            },
            result,
        )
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
        self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            true,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let src_location = parse_location(src);
        let dest_location = parse_location(dest_dir);
        let (Some(src_bucket), src_key) = (src_location.bucket(), src_location.key()) else {
            return (None, Err(reject_bucket_level("duplicate")));
        };
        let Some(dest_bucket) = dest_location.bucket() else {
            return (
                None,
                Err(reject_bucket_level("duplicate into the bucket list")),
            );
        };
        if src_key.is_empty() {
            return (None, Err(reject_bucket_level("duplicate a bucket")));
        }
        let dest_key = join_key(dest_location.key(), new_name);
        match self.dest_exists(dest_bucket, &dest_key) {
            Ok(true) => return (None, Err(AppError::AlreadyExists(dest_key))),
            Ok(false) => {}
            Err(e) => return (None, Err(e)),
        }

        let (keys, is_dir) = match self.expand_source(src_bucket, src_key, cancellation_token) {
            Ok(v) => v,
            Err(e) => return (None, Err(e)),
        };
        let src_prefix = format!("{}/", src_key.trim_end_matches('/'));
        // 1 件でも運べていれば、その後の中止・失敗でも宛先キーを部分生成物として返す
        // （#2066 PR#2067 レビュー P1。合成キーでなく実際に運んだ宛先）。
        let mut any_copied = false;
        for (key, size) in &keys {
            if is_cancelled(cancellation_token) {
                return (
                    any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                    Err(AppError::OperationCancelled),
                );
            }
            let target_key = if is_dir {
                let relative = key.strip_prefix(&src_prefix).unwrap_or(key);
                format!("{dest_key}/{relative}")
            } else {
                dest_key.clone()
            };
            match block_on_async(self.client.copy_object_sized(
                src_bucket,
                key,
                dest_bucket,
                &target_key,
                *size,
            )) {
                Ok(Ok(())) => any_copied = true,
                Ok(Err(e)) => {
                    return (
                        any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                        Err(e),
                    );
                }
                Err(e) => {
                    return (
                        any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                        Err(e),
                    );
                }
            }
        }
        (
            Some(PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
            Ok(()),
        )
    }

    /// S3 は `Last-Modified` を書き込めない（オブジェクトを置いた時刻がそのまま入る）。
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::None
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "S3 does not allow the modification time of an object to be set",
        )))
    }

    fn supports_attribute_change(&self) -> bool {
        false
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // S3 は Windows の属性ビットを持たない → 無視（WebDAV と同じ）。
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level("write here"));
        };
        if key.is_empty() {
            return Err(reject_bucket_level("write to a bucket itself"));
        }
        Ok(Box::new(S3Writer::start(
            self.client.clone(),
            bucket.to_string(),
            key.to_string(),
            part_size_for(size_hint),
            progress_callback,
            cancellation_token,
        )))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
