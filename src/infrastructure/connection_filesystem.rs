//! 接続型（非HTTP）プロトコル FS の共通基盤（#890）。
//!
//! クラウド基盤（`RestCloudFileSystem<P>` / `GraphFileSystem<P>`）と対をなす**第 3 の基盤**。
//! ステートフルな接続型プロトコル（SFTP #539 / FTP #871）の接続ライフサイクル
//! （確立・プール・再利用・切断検出＋再接続・タイムアウト）を
//! [`ConnectionPool`] へ、`FileSystem` /
//! [`WritableFileSystem`] への橋渡し（列挙ストリーミング・`open_read`/`open_write`・件数ベース
//! 進捗・cancel）を [`ConnectionFileSystem`] へ集約し、プロトコル固有点だけを
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) trait へ
//! 切り出す。
//!
//! 新しい接続型プロトコルの追加は「[`ConnectionProvider`] の実装 1 つ + スキーム登録」に還元される
//! （`docs/dev/development/filesystem_requirements.md` を参照）。
//!
//! [`ConnectionProvider`]: crate::domain::connection_provider::ConnectionProvider
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

pub mod pool;

#[cfg(test)]
pub(crate) mod mock;

pub use pool::ConnectionPool;

use crate::domain::connection_provider::ConnectionProvider;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, FileItem, FileSystem, ListingSink,
    NameEquivalence, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
    exists_from_lookup,
};
use crate::domain::virtual_path::VirtualPath;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// キャッシュ済みインスタンスを作った登録内容（#2877）。
///
/// 接続ホルダーの `register` は、同じエンドポイントの再登録でこれが前回と等しければ、
/// 新しいインスタンスを作らず配布済みのものを返す。置き換えて `retire` すると、資格情報を
/// 何も変えない繋ぎ直しでも、そのインスタンスを握って実行中のジョブが次のファイルで
/// `FileSystemRetired` になって途中で落ちるため。ユーザー名と資格情報（匿名なら `None`）が
/// インスタンスの通信相手と権限を決めるので、この 2 つで「同じ登録か」を判定する。
///
/// MEGA はログインのたびに別のセッションになるので、これを使わずログイン名（キー）だけで
/// 判定する（`MegaConnections::register`、#2885）。
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub username: Option<String>,
    pub credential: Option<Credential>,
}

/// 接続ホルダーのキャッシュの値: 配布するインスタンスと、それを作った登録内容。
pub type CachedFileSystem<F> = (Arc<F>, Registration);

/// 接続型プロトコル共通の汎用ファイルシステム。プロトコル固有点を
/// [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) に委ね、接続プール
/// 経由の単位操作・件数ベースの進捗／cancel ループ・`FileSystem` /
/// [`WritableFileSystem`] ブリッジを一手に担う。
pub struct ConnectionFileSystem<P: ConnectionProvider> {
    pool: ConnectionPool<P>,
}

impl<P: ConnectionProvider> ConnectionFileSystem<P> {
    /// 構築済みの接続プールからファイルシステムを構築する。
    /// プールは遅延接続のため、この時点ではまだ接続しない。
    pub fn new(pool: ConnectionPool<P>) -> Self {
        Self { pool }
    }

    /// 内包する接続プールを借用する。
    pub fn pool(&self) -> &ConnectionPool<P> {
        &self.pool
    }

    /// [`ProgressInfo`] を組み立てて進捗コールバックへ渡す（件数ベース、バイトは 0）。
    fn emit_progress(
        &self,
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
                current_item_name: self.pool.provider().progress_name(path),
                byte_scope: ByteProgressScope::Item,
            });
        }
    }
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl<P: ConnectionProvider> FileSystem for ConnectionFileSystem<P> {
    /// プロファイルの scheme から SFTP / FTP(S) の `VirtualPath` を組む（#2714）。既定ポートと
    /// scheme は各ホルダーの `endpoint_profile` と対（`VirtualPath` → profile の逆写像）。
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        let profile = self.pool.profile();
        let port = profile.port;
        let user = profile.username.clone().unwrap_or_default();
        let path = path.to_string_lossy().into_owned();
        match profile.scheme.as_str() {
            "sftp" => Some(VirtualPath::Sftp {
                host: profile.host.clone(),
                port: port.unwrap_or(crate::infrastructure::sftp_filesystem::SFTP_DEFAULT_PORT),
                user,
                path,
            }),
            scheme @ ("ftp" | "ftps") => Some(VirtualPath::Ftp {
                host: profile.host.clone(),
                port: port.unwrap_or(crate::infrastructure::ftp_filesystem::FTP_DEFAULT_PORT),
                user,
                path,
                secure: scheme == "ftps",
            }),
            // WPD デバイス（#1401）。ホストはデバイス名、パスはデバイス内パス（`/` 始まり）。
            "wpd" => Some(VirtualPath::Wpd {
                device: profile.host.clone(),
                path: if path.starts_with('/') {
                    path
                } else {
                    format!("/{path}")
                },
            }),
            _ => None,
        }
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
        // 列挙は冪等な読み取り → 切断時は再接続リトライ可。
        let mut items = self
            .pool
            .with_session_read(|s| self.pool.provider().list_dir(s, path))?;
        self.pool.provider().finalize_listing(&mut items);
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `stat` の失敗を「無い」に畳まない（#2139）。SFTP の `NoSuchFile` と、FTP の 550 のうち
    /// 不在の慣用句に一致したもの・親の `LIST` が全行解析できて名前が無いもの（`stat_from_listing`、
    /// #2162）だけを provider が `PathNotFound` に写しているのでそれだけ `Ok(false)`。接続拒否・
    /// 切断（再接続 1 回でも回復せず）・権限・判別できない 550・解析できない `LIST` 行の混在は
    /// `Err` のまま上げ、タグ掃除が瞬断で「実体なし」に数えないようにする。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(
            self.pool
                .with_session_read(|s| self.pool.provider().stat(s, path)),
        )
    }

    /// 大小区別はプロトコル固有点なので provider の宣言をそのまま公開する（#970）。
    fn name_equivalence(&self) -> NameEquivalence {
        self.pool.provider().name_equivalence()
    }

    /// 大小だけ違う綴りが同じ項目を指すかを、親の列挙が返す実表記で確かめる（#2804）。
    ///
    /// 宣言は区別あり（[`NameEquivalence::Exact`]）でも、Windows ホストの SFTP / FTP サーバーは
    /// 大小だけ違う綴りを同じ項目へ解決する。`realpath` は入力どおりの綴りを返すので使えない
    /// （OpenSSH + drvfs で実測）。食い違う段ごとに親を列挙し、**両方の綴りが別々の項目として
    /// 並ぶ**ときだけ別物とする。どちらかが並ばないのに両方が解決されているなら、サーバーが
    /// 大小を畳んでいる。
    ///
    /// 大小を無視しても違う段があれば列挙せずに `false`。列挙の失敗はそのまま上げる——黙って
    /// `false` に倒すと、出所自身への上書きへ進む。
    ///
    /// 列挙が読めなかった行を黙って捨てる provider（FTP の `LIST`）では、実在の綴りが「並ばない」に
    /// 数えられうる。その誤りは「同じ項目」側（＝上書きせず Skip）に倒れ、出所を失う側には倒れない。
    ///
    /// 列挙は衝突した項目ごとに払い、覚えておかない（大小だけ違う綴りの衝突は稀で、覚えると
    /// 他のクライアントの変更で古くなる）。大小を区別しないサーバーで大きなフォルダーを大小違いの
    /// 宛先へ畳むと、配下の衝突の数だけ親を列挙する。
    fn aliases_same_entry(&self, a: &Path, b: &Path) -> Result<bool, AppError> {
        let (a, b) = (NameEquivalence::Exact.key(a), NameEquivalence::Exact.key(b));
        let split = |s: &str| -> Vec<String> {
            s.split('/')
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .collect()
        };
        let (ca, cb) = (split(&a), split(&b));
        if ca.len() != cb.len() {
            return Ok(false);
        }
        let fold = NameEquivalence::IgnoreCase;
        if ca
            .iter()
            .zip(&cb)
            .any(|(x, y)| fold.name_key(x) != fold.name_key(y))
        {
            return Ok(false);
        }
        for (i, (x, y)) in ca.iter().zip(&cb).enumerate() {
            if x == y {
                continue;
            }
            // 親は `a` の綴りで引く（サーバーはそれを解決できる——`a` は実在する）。
            let parent = PathBuf::from(format!("/{}", ca[..i].join("/")));
            let names = self
                .pool
                .with_session_read(|s| self.pool.provider().list_dir(s, &parent))?;
            let listed = |n: &str| names.iter().any(|item| item.name == n);
            if listed(x) && listed(y) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.pool
            .with_session_read(|s| self.pool.provider().stat(s, path))
    }

    /// provider が実パス（シンボリックリンク解決後）を返せるならそれを、返せない・接続できない
    /// ときは入力のまま返す（#2805: シンボリックリンク越しの別名を出所自身と判定するため）。
    /// 呼ぶのは衝突した項目だけ（`copy_one_item`）。1 往復かかるので UI スレッドから呼ばない。
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        self.pool
            .with_session_read(|s| self.pool.provider().canonicalize(s, path))
            .ok()
            .flatten()
            .unwrap_or_else(|| path.to_path_buf())
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        // 転送は 1 本の接続を占有する。健全終了時はリースがセッションをプールへ返す。
        let lease = self.pool.acquire_lease()?;
        self.pool.provider().open_read(lease, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// プールごと無効化する（#1593）。以後この FS 経由の操作はすべて
    /// [`AppError::FileSystemRetired`] になる。詳細は [`ConnectionPool::retire`]。
    fn retire(&self) {
        self.pool.retire();
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl<P: ConnectionProvider> WritableFileSystem for ConnectionFileSystem<P> {
    /// 連結はここで行い、[`ConnectionProvider::create_dir`] へは従来どおりフルパスを渡す
    /// （#1855）。接続型はいずれもパスベースで `/` が本物の区切りなので、名前を provider まで
    /// 運んでも各実装が連結し直すだけになる——SFTP の `mkdir` も FTP の `MKD` も引数はパス 1 本。
    /// 名前と親を分けて渡す必要があるのは、**区切りを名前に持てるフラット id 系**だけ。
    ///
    /// [`ConnectionProvider::create_dir`]: crate::domain::connection_provider::ConnectionProvider::create_dir
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let target = crate::domain::fs_boundary_path::join_child(parent_path, name);
        self.pool
            .with_session_write(|s| self.pool.provider().create_dir(s, &target))
    }

    fn requires_create_before_write(&self) -> bool {
        self.pool.provider().requires_create_before_write()
    }

    fn supports_exclusive_create(&self) -> bool {
        self.pool.provider().supports_exclusive_create()
    }

    fn supports_native_transfer(&self) -> bool {
        self.pool.provider().supports_native_transfer()
    }

    fn needs_source_closed_before_write(&self) -> bool {
        self.pool.provider().needs_source_closed_before_write()
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().create_file(s, parent_path, base_name))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().rename(s, target, new_name))
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().remove_empty_dir(s, path))
    }

    /// 接続型 FS（SFTP / FTP）はごみ箱を持たず、削除は常に恒久（#862）。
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
        // 接続型 FS はごみ箱を持たない（恒久削除）→ 空 Vec を返し非可逆（Undo 対象外）とする。
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// 失敗しても消せた分の実績を返す（#1764）。1 件ずつ消していくので**途中で落ちても
    /// そこまでは消えている**——恒久削除なので、履歴から落とすと戻せないまま `Z` が
    /// 一つ前の無関係な操作を取り消す。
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
                self.pool
                    .with_session_write(|s| self.pool.provider().delete_one(s, path))?;
                deleted.push(path.clone());
                self.emit_progress(progress_callback, path, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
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

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // 宛先で名乗る名前（#1479）。出所の名前と同じなら `None` ＝ 従来の要求のまま。
            // 判定は `dest_rename_at` へ寄せる——ここで 2 段の `Option` を書き下ろすと、
            // 「出所と同じなら `None`」という比較がこの 1 か所だけ抜ける。
            let new_name = crate::domain::file_system::dest_rename_at(
                dest_names,
                i,
                &self.pool.provider().progress_name(src),
            );
            self.pool.with_session_write(|s| {
                self.pool
                    .provider()
                    .copy_one(s, src, dest, new_name.as_deref())
            })?;
            self.emit_progress(progress_callback, src, i, total);
        }
        // 実宛先（競合時の自動リネーム）を捕捉しない → 空 Vec（非可逆、Undo 対象外）。
        Ok(Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // 宛先で名乗る名前（#1479）。コピーと同じ扱い。
            let new_name = crate::domain::file_system::dest_rename_at(
                dest_names,
                i,
                &self.pool.provider().progress_name(src),
            );
            self.pool.with_session_write(|s| {
                self.pool
                    .provider()
                    .move_one(s, src, dest, new_name.as_deref())
            })?;
            self.emit_progress(progress_callback, src, i, total);
        }
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // 複製は provider の 1 呼び出し（COPY 1 本）で終わるので、途中で旗を見る場が無い（#2066）。
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        // 1 往復で終わるので部分生成物は無い。成功なら宛先、失敗なら何も作っていない。
        let res = self.pool.with_session_write(|s| {
            self.pool
                .provider()
                .copy_one(s, src, dest_dir, Some(new_name))
        });
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_dir, new_name));
        (made, res)
    }

    /// 更新日時だけを書き換える（`created` / `accessed` は握り潰す）。
    ///
    /// 受け付けるかは provider 側の宣言で決まる
    /// （[`Self::timestamp_change_support`]）。宣言が `None` の provider では
    /// [`ConnectionProvider::update_modified_time`] の既定が
    /// [`AppError::Unsupported`] を返すため、呼び出し口の門番を抜けて届いても
    /// **黙って成功したことにはならない**（#1828）。
    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        match modified {
            Some(mtime) => self
                .pool
                .with_session_write(|s| self.pool.provider().update_modified_time(s, path, mtime)),
            None => Ok(()),
        }
    }

    /// タイムスタンプ変更の対応範囲は provider の宣言をそのまま返す（#1828）。
    ///
    /// 接続型はプロトコルごとに機構が別々なので、共通層で一律に決められない
    /// （[`ConnectionProvider::timestamp_change_support`] に理由がある）。
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        self.pool.provider().timestamp_change_support()
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // 接続型 FS は Windows 属性ビットを持たない → 無視（既定）。
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        // 転送は 1 本の接続を占有する。健全終了時はリースがセッションをプールへ返す。
        let lease = self.pool.acquire_lease()?;
        self.pool.provider().open_write(
            lease,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{TimestampSupport, VecSink, collect_directory};
    use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
    use crate::infrastructure::connection_filesystem::mock::{MockConnectionProvider, MockRemote};
    use std::sync::atomic::AtomicBool;

    fn profile() -> crate::domain::connection_profile::ConnectionProfile {
        crate::domain::connection_profile::ConnectionProfile {
            scheme: "mock".to_string(),
            host: "host".to_string(),
            port: None,
            path: None,
            username: Some("u".to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn fs_with(remote: MockRemote) -> ConnectionFileSystem<MockConnectionProvider> {
        ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(remote),
            profile(),
            None,
        ))
    }

    /// `Registration` の `Debug`（`assert_eq!` の失敗メッセージにも出る）は、埋め込んだ
    /// 資格情報のパスワードを伏せる（#2888）。
    #[test]
    fn test_registration_debug_redacts_password() {
        let reg = Registration {
            username: Some("alice".to_string()),
            credential: Some(Credential::UsernamePassword {
                username: "alice".to_string(),
                domain: None,
                password: "pw-secret".to_string(),
            }),
        };
        for out in [format!("{reg:?}"), format!("{reg:#?}")] {
            assert!(!out.contains("pw-secret"), "{out}");
            assert!(out.contains("alice"), "{out}");
        }
    }

    /// `canonicalize_path` は provider の実パスを使い、解決できない（`None`）・接続できない
    /// ときは入力のまま返す。
    ///
    /// 落ちる条件: provider の結果を使わない、または失敗が空パス等に化けて別物どうしが同一視される。
    #[test]
    fn canonicalize_path_uses_the_provider_and_falls_back_to_the_input() {
        let remote = MockRemote::with_dirs(&["/"]);
        let provider = MockConnectionProvider::new(remote.clone())
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")))
            .with_canonical("/failed/a.txt", None);
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));

        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/real/a.txt"),
            "provider が返した実パスを使う"
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/failed/a.txt")),
            PathBuf::from("/failed/a.txt"),
            "解決できない（None）なら入力のまま"
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/unregistered/a.txt")),
            PathBuf::from("/unregistered/a.txt"),
            "未登録も入力のまま"
        );

        remote.refuse_connections();
        let provider = MockConnectionProvider::new(remote)
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")));
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));
        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/link/a.txt"),
            "接続できないときも入力のまま（空パスにならない）"
        );
    }

    /// プールに入ったセッションが切れていても、`canonicalize_path` は再接続して provider の
    /// 実パスを返す（切断を `Ok(None)` に畳むと再接続されず入力のまま返る）。
    ///
    /// 落ちる条件: provider の通信失敗が `with_session_read` に `Err` として届かず、再接続・再試行しない。
    #[test]
    fn canonicalize_path_reconnects_after_a_dropped_session() {
        let remote = MockRemote::with_dirs(&["/"]);
        let provider = MockConnectionProvider::new(remote.clone())
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")));
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));
        fs.pool()
            .with_session_read(|s| {
                remote.kill_session(s);
                Ok(())
            })
            .unwrap();

        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/real/a.txt"),
            "切れたセッションは再接続して実パスを引く"
        );
    }

    /// SFTP / FTP / FTPS の `item_location` は、各ホルダーの `endpoint_profile` に通すと FS 構築に
    /// 使った profile と一致する（再起動後に同じ接続先へ解決できる identity）。ポート未指定は
    /// 各プロトコルの既定へ、未対応 scheme は `None`。
    #[test]
    fn item_location_matches_resolver_identity() {
        use crate::infrastructure::{ftp_filesystem, sftp_filesystem};
        let fs_of = |p: crate::domain::connection_profile::ConnectionProfile| {
            ConnectionFileSystem::new(ConnectionPool::new(
                MockConnectionProvider::new(MockRemote::with_dirs(&["/"])),
                p,
                None,
            ))
        };

        let sftp = sftp_filesystem::endpoint_profile("h", 2222, "alice");
        let loc = fs_of(sftp.clone())
            .item_location(Path::new("/home/alice/a.txt"))
            .unwrap();
        let VirtualPath::Sftp {
            host,
            port,
            user,
            path,
        } = loc
        else {
            panic!("sftp は VirtualPath::Sftp");
        };
        assert_eq!(sftp_filesystem::endpoint_profile(&host, port, &user), sftp);
        assert_eq!(path, "/home/alice/a.txt");

        for secure in [false, true] {
            let ftp = ftp_filesystem::endpoint_profile("h", 2121, "bob", secure);
            let loc = fs_of(ftp.clone())
                .item_location(Path::new("/pub/a.txt"))
                .unwrap();
            let VirtualPath::Ftp {
                host,
                port,
                user,
                path,
                secure: loc_secure,
            } = loc
            else {
                panic!("ftp/ftps は VirtualPath::Ftp");
            };
            assert_eq!(loc_secure, secure);
            assert_eq!(
                ftp_filesystem::endpoint_profile(&host, port, &user, loc_secure),
                ftp
            );
            assert_eq!(path, "/pub/a.txt");
        }

        // ポート未指定の profile は各プロトコルの既定ポート。
        let mut no_port = sftp_filesystem::endpoint_profile("h", 1, "");
        no_port.port = None;
        assert!(matches!(
            fs_of(no_port.clone()).item_location(Path::new("/x")),
            Some(VirtualPath::Sftp { port: 22, ref user, .. }) if user.is_empty()
        ));
        let mut ftp_no_port = ftp_filesystem::endpoint_profile("h", 1, "u", true);
        ftp_no_port.port = None;
        assert!(matches!(
            fs_of(ftp_no_port).item_location(Path::new("/x")),
            Some(VirtualPath::Ftp {
                port: 21,
                secure: true,
                ..
            })
        ));

        // WPD（#1401）はホストがデバイス名、パスがデバイス内パス。
        let mut wpd = sftp.clone();
        wpd.scheme = "wpd".to_string();
        wpd.host = "Pixel 8 (2)".to_string();
        assert_eq!(
            fs_of(wpd).item_location(Path::new("/内部共有ストレージ/DCIM")),
            Some(VirtualPath::Wpd {
                device: "Pixel 8 (2)".to_string(),
                path: "/内部共有ストレージ/DCIM".to_string(),
            })
        );

        // 未対応 scheme（テスト用の "mock"）は場所を表さない。
        assert_eq!(
            fs_with(MockRemote::with_dirs(&["/"])).item_location(Path::new("/x")),
            None
        );
    }

    #[test]
    fn test_list_directory_streams_children() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"aaa");
        remote.put_dir("/sub");
        let fs = fs_with(remote);

        let mut sink = VecSink::default();
        fs.list_directory(Path::new("/"), &mut sink, None).unwrap();
        let mut names: Vec<_> = sink.items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "sub"]);
    }

    /// #970: 接続型プロトコルは既定で大小を区別する。ここがずれると一括リネームの
    /// 衝突検出が `readme.txt` → `README.TXT` を「自分自身」と誤認する。
    #[test]
    fn test_name_equivalence_follows_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    }

    /// 能力宣言は provider から素通しする（#1828）。宣言していない provider は
    /// [`TimestampSupport::None`]。
    #[test]
    fn test_timestamp_change_support_follows_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert_eq!(fs.timestamp_change_support(), TimestampSupport::None);
    }

    /// 宣言していない provider へ更新日時が届いたら**エラーにする**（#1828）。
    ///
    /// 呼び出し口（#939 のダイアログ / #1486 のフォルダー日時保持）は宣言で門番されるので
    /// 通常は届かない。ここが `Ok(())` だと、門番を足し忘れた新しい経路が
    /// 「変更しました」と言いながら値を変えない——最も気付きにくい壊れ方になる。
    #[test]
    fn test_update_timestamps_fails_when_provider_does_not_declare_support() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        let result = fs.update_timestamps(
            Path::new("/a.txt"),
            None,
            Some(std::time::UNIX_EPOCH),
            None,
            None,
        );
        assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    }

    /// 更新日時を伴わない呼び出しは何もしない（作成日時・アクセス日時は接続型に無い）。
    /// 非対応の provider でも**エラーにはしない**——書くものが無いだけで、失敗ではない。
    #[test]
    fn test_update_timestamps_without_modified_is_a_no_op() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        let result = fs.update_timestamps(
            Path::new("/a.txt"),
            Some(std::time::UNIX_EPOCH),
            None,
            Some(std::time::UNIX_EPOCH),
            None,
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn test_list_directory_honors_precheck_cancel() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote);
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new("/"), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_exists_and_get_item() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        assert!(fs.exists(Path::new("/a.txt")));
        assert!(!fs.exists(Path::new("/missing")));
        let item = fs.get_item(Path::new("/a.txt")).unwrap();
        assert_eq!(item.name, "a.txt");
        assert_eq!(item.size, 5);
    }

    /// #2139: `PathNotFound` だけが「確かに無い」。
    #[test]
    fn test_try_exists_reports_a_missing_path_as_false() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        assert!(fs.try_exists(Path::new("/a.txt")).unwrap());
        assert!(!fs.try_exists(Path::new("/missing")).unwrap());
    }

    /// #2139: 接続できない（サーバー停止・瞬断）は「分からない」であって「無い」ではない。
    /// 上書きを落として既定（`Ok(exists)`）へ戻すと `Ok(false)` になり、タグ掃除が
    /// `sftp://` のキーを実体なしに数える。`bool` の `exists` は従来どおり `false` に畳む。
    #[test]
    fn test_try_exists_propagates_a_connection_failure_and_exists_folds_it() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        remote.refuse_connections();
        let fs = fs_with(remote);

        let result = fs.try_exists(Path::new("/a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused),
            "接続拒否は理由ごと上げる: {result:?}"
        );
        assert!(!fs.exists(Path::new("/a.txt")));
    }

    /// #2139 の変種: 生きていたセッションが落ち、プールの 1 回だけの再接続も拒否される枝
    /// （`with_session_read` の 2 周目の `checkout` 失敗）。最初から接続できない枝とは
    /// 通る場所が違うので別に固定する。
    #[test]
    fn test_try_exists_propagates_a_disconnect_that_does_not_recover() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote.clone());
        // 接続を確立してからそのセッションを殺し、再接続も拒否する。
        fs.pool()
            .with_session_read(|s| {
                remote.kill_session(s);
                Ok(())
            })
            .unwrap();
        remote.refuse_connections();

        let result = fs.try_exists(Path::new("/a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused),
            "再接続の失敗も理由ごと上げる: {result:?}"
        );
        assert!(!fs.exists(Path::new("/a.txt")));
    }

    #[test]
    fn test_open_read_streams_bytes() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/data.bin", b"payload-bytes");
        let fs = fs_with(remote);

        let mut reader = fs.open_read(Path::new("/data.bin")).unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
        assert_eq!(buf, b"payload-bytes");
    }

    #[test]
    fn test_open_write_commits_bytes() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote.clone());

        {
            let mut writer = fs
                .open_write(Path::new("/out.txt"), None, None, None)
                .unwrap();
            writer.write_all(b"written").unwrap();
            writer.flush().unwrap();
        }
        assert_eq!(
            remote.read_file("/out.txt").as_deref(),
            Some(&b"written"[..])
        );
    }

    #[test]
    fn test_create_dir_and_file() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote.clone());

        fs.create_dir(Path::new("/"), "newdir", None).unwrap();
        assert!(fs.exists(Path::new("/newdir")));

        let created = fs.create_file(Path::new("/newdir"), "f.txt", None).unwrap();
        assert_eq!(created, PathBuf::from("/newdir/f.txt"));
        assert!(fs.exists(Path::new("/newdir/f.txt")));
    }

    /// 宣言は provider へ委譲される。既定の mock は false、`with_exclusive_create` の mock は true。
    /// 委譲の override を消す（trait 既定の false に戻る）か、固定値を返すと落ちる。
    /// 宣言した provider は `create_file` も既存を拒否し、中身を変えない。
    #[test]
    fn exclusive_create_is_delegated_to_the_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert!(!fs.supports_exclusive_create());

        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"keep");
        let fs = ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(remote.clone()).with_exclusive_create(),
            profile(),
            None,
        ));
        assert!(fs.supports_exclusive_create());
        let err = fs.create_file(Path::new("/"), "a.txt", None).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        assert_eq!(remote.read_file("/a.txt").unwrap(), b"keep");
    }

    /// `needs_source_closed_before_write` は provider へ委譲される（#2796）。既定の mock は false、
    /// 宣言した mock は true。委譲の override を消す（trait 既定の false に戻る）か、固定値を返すと落ちる。
    #[test]
    fn needs_source_closed_before_write_is_delegated_to_the_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert!(!fs.needs_source_closed_before_write());

        let fs = ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(MockRemote::with_dirs(&["/"]))
                .with_needs_source_closed_before_write(),
            profile(),
            None,
        ));
        assert!(fs.needs_source_closed_before_write());
    }

    #[test]
    fn test_rename() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/old.txt", b"x");
        let fs = fs_with(remote);

        fs.rename(Path::new("/old.txt"), "new.txt", None).unwrap();
        assert!(!fs.exists(Path::new("/old.txt")));
        assert!(fs.exists(Path::new("/new.txt")));
    }

    #[test]
    fn test_delete_items_reports_progress() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a", b"1");
        remote.put_file("/b", b"2");
        let fs = fs_with(remote);

        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: ProgressInfo| seen.lock().unwrap().push(p.processed_items);
        let trashed = fs
            .delete_items(
                &[PathBuf::from("/a"), PathBuf::from("/b")],
                None,
                None,
                Some(&cb),
                None,
            )
            .unwrap();
        assert!(trashed.is_empty(), "接続型 FS は非可逆（空 Vec）");
        assert!(!fs.exists(Path::new("/a")));
        assert!(!fs.exists(Path::new("/b")));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    }

    #[test]
    fn test_move_items_uses_native_rename() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote);

        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        fs.move_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
        assert!(!fs.exists(Path::new("/a.txt")));
        assert!(fs.exists(Path::new("/dst/a.txt")));
    }

    #[test]
    fn test_copy_items_duplicates_bytes() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote.clone());

        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        fs.copy_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
        assert!(fs.exists(Path::new("/a.txt")), "コピー元は残る");
        assert_eq!(
            remote.read_file("/dst/a.txt").as_deref(),
            Some(&b"data"[..])
        );
    }

    #[test]
    fn test_copy_items_cancel_before_first_item() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote);

        let cancel = AtomicBool::new(true);
        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        let result = fs.copy_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            Some(&cancel),
        );
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_transfers_reuse_session_via_lease() {
        // P2: open_read の転送が終わるとセッションがプールへ返り、次の転送で再利用される。
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.bin", b"xy");
        let connects = remote.connect_count();
        let fs = fs_with(remote);

        for _ in 0..3 {
            let mut reader = fs.open_read(Path::new("/a.bin")).unwrap();
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
            drop(reader); // リースが drop → セッションをプールへ返却
        }
        // 3 回の転送で接続は 1 回だけ（リース返却により再利用）。
        assert_eq!(connects.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn test_as_writable_capability() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote);
        assert!(fs.as_writable().is_some());
    }

    #[test]
    fn test_collect_directory_helper_bridges() {
        // FileSystem の汎用ヘルパー（collect_directory）越しにも列挙できる。
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/x", b"1");
        let fs = fs_with(remote);
        let items = collect_directory(&fs, Path::new("/")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "x");
    }

    /// `remove_empty_dir`（#2029）は provider へ委譲される。空のディレクトリは消え、ツリーから
    /// 消えたことは一覧で確認する。
    #[test]
    fn test_remove_empty_dir_removes_an_empty_directory() {
        let remote = MockRemote::with_dirs(&["/", "/empty"]);
        let fs = fs_with(remote);

        let outcome = fs
            .remove_empty_dir(Path::new("/empty"))
            .expect("空のディレクトリは消せること");
        assert_eq!(outcome, EmptyDirRemoval::Removed);

        let items = collect_directory(&fs, Path::new("/")).unwrap();
        assert!(!items.iter().any(|i| i.name == "empty"));
    }

    /// 子を持つディレクトリは `remove_empty_dir` が拒み、子は残る（#2029）。
    #[test]
    fn test_remove_empty_dir_refuses_a_directory_with_children() {
        let remote = MockRemote::with_dirs(&["/", "/sub"]);
        remote.put_file("/sub/a.txt", b"x");
        let fs = fs_with(remote);

        let result = fs.remove_empty_dir(Path::new("/sub"));
        assert!(result.is_err(), "空でないディレクトリを消せてはならない");
        assert!(fs.exists(Path::new("/sub/a.txt")), "子が消えてしまった");
    }

    /// 大小を区別しないサーバーでは、大小だけ違う綴りを同じ項目と判定する（#2804）。
    /// 落ちる条件: 判定がパスの文字列比較のまま（`realpath` 相当の入力どおりの綴りでは揃わない）。
    #[test]
    fn aliases_same_entry_folds_case_on_insensitive_remote() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub"]);
        remote.put_file("/upload/sub/a.txt", b"self");
        remote.make_case_insensitive();
        let fs = fs_with(remote);

        assert!(
            fs.exists(Path::new("/upload/SUB/a.txt")),
            "前提: 大小違いでも解決される"
        );
        assert!(
            fs.aliases_same_entry(
                Path::new("/upload/SUB/a.txt"),
                Path::new("/upload/sub/a.txt")
            )
            .unwrap()
        );
        // 実在しない綴りどうし（どちらも列挙に並ばない）でも、解決されている以上は同じ項目。
        assert!(
            fs.aliases_same_entry(
                Path::new("/upload/SUB/A.TXT"),
                Path::new("/upload/Sub/a.txt")
            )
            .unwrap()
        );
    }

    /// 大小を区別するサーバーで大小違いの 2 項目が実在するなら、別物と判定する（#2804）。
    /// 落ちる条件: 判定が単に大小を無視した比較で、実在する別ファイルを出所自身と取り違える
    /// （利用者が頼んだ上書きを黙って飛ばす）。
    #[test]
    fn aliases_same_entry_keeps_case_variants_apart_on_sensitive_remote() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub", "/upload/SUB"]);
        remote.put_file("/upload/sub/a.txt", b"lower");
        remote.put_file("/upload/SUB/a.txt", b"upper");
        let fs = fs_with(remote);

        assert!(
            !fs.aliases_same_entry(
                Path::new("/upload/SUB/a.txt"),
                Path::new("/upload/sub/a.txt")
            )
            .unwrap()
        );
        // 大小を無視しても違う名前は、列挙するまでもなく別物。
        assert!(
            !fs.aliases_same_entry(
                Path::new("/upload/sub/a.txt"),
                Path::new("/upload/sub/b.txt")
            )
            .unwrap()
        );
    }

    /// `src` を `dest_dir` へ［上書き］で運び、結果の種別を返す（同じインスタンスの中の転送）。
    fn copy_overwriting(
        fs: ConnectionFileSystem<MockConnectionProvider>,
        src: &str,
        dest_dir: &str,
    ) -> crate::application::job_manager::ItemOutcomeKind {
        use crate::application::job_manager::cross_fs_copy_items;
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        use crate::tests::mocks::FixedChoiceDelegate;

        let fs: Arc<dyn FileSystem> = Arc::new(fs);
        let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&delegate, false);
        let progress = |_p: ProgressInfo| {};
        let (mut outcomes, _unfinished, result) = cross_fs_copy_items(
            vec![PathBuf::from(src)],
            None,
            None,
            fs.clone(),
            PathBuf::from(dest_dir),
            fs,
            &progress,
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("the transfer itself must not fail");
        assert_eq!(outcomes.len(), 1);
        outcomes.remove(0).kind
    }

    /// 大小を区別しないサーバーで、宛先を大小だけ違う綴りで開いて［上書き］で運んでも、衝突の
    /// 相手は出所自身なので飛ばす（#2804）。実サーバーの `open_write` は CREATE|TRUNCATE なので、
    /// 上書きへ進むと読む前に出所が 0 バイトになり、移動はその後に出所を消す。
    /// 落ちる条件: `copy_one_item` の「出所自身」判定が `aliases_same_entry` を問わない。
    #[test]
    fn copy_within_case_insensitive_remote_skips_the_source_itself() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub"]);
        remote.put_file("/upload/sub/a.txt", b"self");
        remote.make_case_insensitive();
        let kind = copy_overwriting(fs_with(remote.clone()), "/upload/sub/a.txt", "/upload/SUB");

        assert!(
            matches!(
                kind,
                crate::application::job_manager::ItemOutcomeKind::Skipped
            ),
            "Skipped で返る（移動はこれで出所を消さない）: {kind:?}"
        );
        assert_eq!(
            remote.read_file("/upload/sub/a.txt").as_deref(),
            Some(&b"self"[..])
        );
    }

    /// 大小を区別するサーバーで、大小だけ違う別ファイルへの［上書き］は従来どおり上書きする（#2804）。
    /// 落ちる条件: 出所自身の判定が大小を無視して広がり、別ファイルへの上書きを飛ばす。
    #[test]
    fn copy_within_case_sensitive_remote_overwrites_a_case_variant() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub", "/upload/SUB"]);
        remote.put_file("/upload/sub/a.txt", b"lower");
        remote.put_file("/upload/SUB/a.txt", b"upper");
        let kind = copy_overwriting(fs_with(remote.clone()), "/upload/sub/a.txt", "/upload/SUB");

        assert!(
            !matches!(
                kind,
                crate::application::job_manager::ItemOutcomeKind::Skipped
            ),
            "別ファイルなので上書きする: {kind:?}"
        );
        assert_eq!(
            remote.read_file("/upload/SUB/a.txt").as_deref(),
            Some(&b"lower"[..])
        );
        assert_eq!(
            remote.read_file("/upload/sub/a.txt").as_deref(),
            Some(&b"lower"[..])
        );
    }
}
