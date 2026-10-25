//! WPD（MTP/PTP）プロバイダー（#1401）。接続型 FS 基盤（#890）の [`ConnectionProvider`] を
//! WPD COM API で実装する。
//!
//! 1 プロバイダー＝1 デバイス。セッションは `IPortableDevice` を開いたもの（[`WpdSession`]）で、
//! 資格情報は使わない。デバイス内のパスはオブジェクト ID へ [`ObjectIdCache`] で引く
//! （ID の引き方と古い ID の扱いは [`super::object_tree`]）。
//!
//! # ネイティブ転送を opt-in しない理由
//!
//! WPD の `Copy` / `Move`（`IPortableDeviceContent::Copy`/`Move`）は対応するデバイスが少なく、
//! Android の MTP は受け付けない。既定（`false`）のまま、同一デバイス内の copy/move も共通層の
//! クロス FS ストリーミング（copy=download+upload、move=copy+delete）へ任せる。
//!
//! 同一デバイス内のストリーミングは、出所のダウンロードを開いたまま `begin_upload` や上書きの
//! 退避改名をすると `ERROR_BUSY` で拒まれる。そのため
//! [`needs_source_closed_before_write`](ConnectionProvider::needs_source_closed_before_write) を
//! `true` にし、共通層に出所を一時ファイルへ読み切って閉じさせてから書かせる（#2796）。

use super::com::WpdSession;
use super::object_tree::{
    ObjectIdCache, ObjectSource, Resolved, WpdObject, WpdObjectKind, segments,
};
use super::transfer::{
    UploadTarget, WpdReader, WpdWriter, finish_replacement, set_aside, undo_replacement,
};
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `wpd://` のスキーム名。
pub const WPD_SCHEME: &str = "wpd";

/// [`ConnectionProvider`] の WPD 実装（1 デバイスぶん）。
pub(crate) struct WpdProvider {
    /// 開くデバイスの PnP ID。
    pnp_id: String,
    /// 利用者向けのデバイス名（エラー文言用）。
    display_name: String,
    /// パス → オブジェクト ID。セッション（同じデバイスを開いた複数本）で共有する。
    cache: Arc<Mutex<ObjectIdCache>>,
}

impl WpdProvider {
    pub(crate) fn new(pnp_id: String, display_name: String) -> Self {
        Self {
            pnp_id,
            display_name,
            cache: Arc::new(Mutex::new(ObjectIdCache::default())),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, ObjectIdCache> {
        // 毒化は「解決の途中で panic した」だけで、記録は ID の対応表なので続けて使ってよい。
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn resolve(&self, session: &WpdSession, path: &Path) -> Result<Resolved, AppError> {
        self.cache().resolve(session, path)
    }

    /// `path` の ID で `op` を実行する。キャッシュの ID が古くて `PathNotFound` になったら、
    /// 引き直して 1 回だけやり直す（不在で失敗した操作は何も起こしていないので、書き込みでも
    /// 繰り返してよい）。
    fn with_object<T>(
        &self,
        session: &WpdSession,
        path: &Path,
        op: impl Fn(&str) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let resolved = self.resolve(session, path)?;
        match op(&resolved.id) {
            Err(AppError::PathNotFound(_)) if resolved.from_cache => {
                let fresh = self.cache().resolve_fresh(session, path)?;
                op(&fresh.id)
            }
            other => other,
        }
    }

    /// 親のパスと末尾の名前に分ける。ルートは分けられない（ストレージは作れない）。
    fn split(path: &Path) -> Result<(PathBuf, String), AppError> {
        let mut segs = segments(path);
        let name = segs
            .pop()
            .ok_or_else(|| AppError::InvalidPath(path.to_string_lossy().into_owned().into()))?;
        Ok((PathBuf::from(device_path(&segs)), name))
    }

    /// ルート直下（ストレージの並び）には作れない。
    fn ensure_inside_storage(parent: &Path) -> Result<(), AppError> {
        if segments(parent).is_empty() {
            return Err(AppError::Unsupported);
        }
        Ok(())
    }

    /// 既存の同名オブジェクトの ID（無ければ `None`）。
    fn existing(&self, session: &WpdSession, path: &Path) -> Result<Option<String>, AppError> {
        match self.resolve(session, path) {
            Ok(r) => Ok(Some(r.id)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// ファイルで置き換えてよい既存オブジェクトの ID（無ければ `None`）。
    ///
    /// 置き換えは「新しいファイルを確定してから古いものを消す」で、消すのは再帰削除。同名が
    /// フォルダーなら、ファイルを書いた後に**フォルダーを中身ごと**消してしまう（SFTP・ローカルは
    /// ディレクトリを書き込みで開く時点で失敗して止まる）。書く前に種別を見て止める。
    fn existing_file(&self, session: &WpdSession, path: &Path) -> Result<Option<String>, AppError> {
        let Some(id) = self.existing(session, path)? else {
            return Ok(None);
        };
        ensure_replaceable(&session.object(&id)?, path)?;
        Ok(Some(id))
    }
}

/// ファイルの書き込みで置き換えてよいオブジェクトか（フォルダー・ストレージは不可）。
fn ensure_replaceable(existing: &WpdObject, path: &Path) -> Result<(), AppError> {
    if existing.kind.is_container() {
        return Err(AppError::AlreadyExists(path.to_string_lossy().into_owned()));
    }
    Ok(())
}

/// 名前の列から `/a/b` 形式のデバイス内パスを作る（一覧の `FileItem::path` と同じ表記）。
fn device_path(segs: &[String]) -> String {
    format!("/{}", segs.join("/"))
}

fn to_file_item(parent: &Path, object: &WpdObject) -> FileItem {
    let mut segs = segments(parent);
    segs.push(object.name.clone());
    let file_type = if object.kind.is_container() {
        FileType::Directory
    } else {
        FileType::File
    };
    FileItem::new(
        object.name.clone(),
        PathBuf::from(device_path(&segs)),
        file_type,
        object.size,
        object.modified,
        0,
    )
}

impl ConnectionProvider for WpdProvider {
    type Session = WpdSession;

    /// 端末は 1 本ずつしか要求を受けず、ダウンロードを開いたままの書き込み開始・改名を
    /// `ERROR_BUSY` で拒む（#2796）。
    fn needs_source_closed_before_write(&self) -> bool {
        true
    }

    fn scheme(&self) -> &str {
        WPD_SCHEME
    }

    fn default_port(&self) -> u16 {
        0
    }

    /// デバイスを開く。プロファイル・資格情報は使わない（デバイスは PnP ID で決まる）。
    ///
    /// 開けないとき、不在系（抜かれた後の PnP ID）は [`AppError::DeviceNotConnected`] へ寄せる
    /// ——`PathNotFound` のまま返すと、`try_exists` が「その場所は無い」と表明してしまう。
    /// 占有中・応答なし（`ERROR_BUSY` など）は
    /// [`AppError::DeviceUnresponsive`]（#2760。写像は `WpdSession::open`）。
    ///
    /// 開けたらパス → ID の記録を捨てる。MTP のオブジェクトハンドルはセッションをまたいで保たれる
    /// 保証が無く（Android は接続ごとに振り直す）、抜き差し前の ID が**実在する別のオブジェクト**を
    /// 指しうる。その場合は操作が成功してしまい、`PathNotFound` による引き直しの合図が出ない。
    /// 抜き差しで古いセッションは切断エラーになり、プールが新しく開き直すのでここを必ず通る。
    fn connect(
        &self,
        _profile: &ConnectionProfile,
        _credential: Option<&Credential>,
        _timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let session = WpdSession::open(&self.pnp_id, &self.display_name)?;
        self.cache().clear();
        Ok(session)
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        // 一覧は常に列挙し直し、記録を差し替える（端末側の変化を F5 で拾う）。
        let fetch = |id: &str| session.children(id);
        let children = self.with_object(session, path, fetch)?;
        self.cache().record_children(path, &children);
        // 名前の読めない項目は並べない（`WpdObjectKind::Unreadable`。名前の代わりに ID が出る）。
        Ok(children
            .iter()
            .filter(|c| c.kind != WpdObjectKind::Unreadable)
            .map(|c| to_file_item(path, c))
            .collect())
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        let segs = segments(path);
        if segs.is_empty() {
            return Ok(FileItem::new(
                "/".to_string(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let object = self.with_object(session, path, |id| session.object(id))?;
        let (parent, _) = Self::split(path)?;
        Ok(to_file_item(&parent, &object))
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let (parent, name) = Self::split(path)?;
        Self::ensure_inside_storage(&parent)?;
        if self.existing(session, path)?.is_some() {
            return Err(AppError::AlreadyExists(path.to_string_lossy().into_owned()));
        }
        let id = self.with_object(session, &parent, |pid| session.create_folder(pid, &name))?;
        self.cache().insert(path, id);
        Ok(path.to_path_buf())
    }

    /// 空ファイルを作る。既存なら空のものに置き換える（他の接続型の `create_file` と同じ）。
    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        Self::ensure_inside_storage(parent)?;
        let mut segs = segments(parent);
        segs.push(base_name.to_string());
        let path = PathBuf::from(device_path(&segs));
        let replaces = self.existing_file(session, &path)?;
        // 置き換えは上書きと同じ順序（`transfer` のモジュール doc）: 古いほうを退避してから作り、
        // 確定したら退避を消す。失敗したら退避を元の名前へ戻す。
        let replacement = match &replaces {
            Some(old) => {
                let r = set_aside(session, old, base_name)?;
                self.cache().invalidate(&path);
                Some(r)
            }
            None => None,
        };
        let created = self.with_object(session, parent, |pid| {
            session.begin_upload(pid, base_name, 0)?.commit()
        });
        let new_id = match created {
            Ok(id) => {
                if let Some(r) = replacement {
                    finish_replacement(session, r);
                }
                id
            }
            Err(e) => {
                if let Some(r) = replacement {
                    undo_replacement(session, r, base_name, &self.cache, &path);
                }
                return Err(e);
            }
        };
        self.cache().insert(&path, new_id);
        Ok(path)
    }

    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError> {
        let (parent, _) = Self::split(target)?;
        let mut segs = segments(&parent);
        segs.push(new_name.to_string());
        let renamed = PathBuf::from(device_path(&segs));
        // MTP は同名のオブジェクトを並べて作れるので、デバイスに任せると同名が 2 つでき、
        // パスで引けるのは片方だけになる。`create_dir` と同じく先に止める。
        if renamed != target && self.existing(session, &renamed)?.is_some() {
            return Err(AppError::AlreadyExists(
                renamed.to_string_lossy().into_owned(),
            ));
        }
        let id = self.with_object(session, target, |id| {
            session.rename(id, new_name).map(|()| id.to_string())
        })?;
        let mut cache = self.cache();
        cache.invalidate(target);
        cache.insert(&renamed, id);
        Ok(())
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        if segments(path).len() <= 1 {
            // ストレージそのものは消せない。
            return Err(AppError::Unsupported);
        }
        self.with_object(session, path, |id| session.delete(id))?;
        self.cache().invalidate(path);
        Ok(())
    }

    /// 子が 1 つでもあれば消さない（`WritableFileSystem::remove_empty_dir` の契約）。
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        if segments(path).len() <= 1 {
            return Err(AppError::Unsupported);
        }
        self.with_object(session, path, |id| {
            if !session.children(id)?.is_empty() {
                return Err(AppError::Io(io::Error::new(
                    io::ErrorKind::DirectoryNotEmpty,
                    "WPD folder is not empty",
                )));
            }
            session.delete_single(id)
        })?;
        self.cache().invalidate(path);
        Ok(EmptyDirRemoval::Removed)
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let download = {
            let session = lease.get();
            self.with_object(session, path, |id| session.open_download(id))?
        };
        Ok(Box::new(WpdReader::new(download, lease)))
    }

    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let (parent, name) = Self::split(path)?;
        Self::ensure_inside_storage(&parent)?;
        let (parent_id, replaces) = {
            let session = lease.get();
            let parent_id = self.with_object(session, &parent, |id| Ok(id.to_string()))?;
            (parent_id, self.existing_file(session, path)?)
        };
        let target = UploadTarget {
            path: path.to_path_buf(),
            parent_id,
            name,
            replaces,
        };
        let writer = WpdWriter::new(
            lease,
            target,
            size_hint,
            self.cache.clone(),
            progress_callback,
            cancellation_token,
        )?;
        Ok(Box::new(writer))
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // フォルダー優先＋名前昇順（大文字小文字無視）。他の接続型と同じ。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::wpd_filesystem::object_tree::WpdObjectKind;

    fn object(kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: "o1".into(),
            name: "Camera".into(),
            kind,
            size: 0,
            modified: None,
        }
    }

    /// 同名がフォルダー（・ストレージ）ならファイルで置き換えない。置き換えは確定後に古い側を
    /// 再帰削除するので、通すとフォルダーの中身ごと恒久に消える。
    #[test]
    fn folder_is_not_replaceable_by_file() {
        let path = Path::new("/S/DCIM/Camera");
        for kind in [WpdObjectKind::Folder, WpdObjectKind::Storage] {
            let err = ensure_replaceable(&object(kind), path).unwrap_err();
            assert!(
                matches!(err, AppError::AlreadyExists(_)),
                "{kind:?}: {err:?}"
            );
        }
        assert!(ensure_replaceable(&object(WpdObjectKind::File), path).is_ok());
    }
}
