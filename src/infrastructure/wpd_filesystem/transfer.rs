//! WPD の転送ストリームを同期 `Read` / `Write` へ橋渡しする（#1401）。
//!
//! # 書き込みは `flush` で確定する
//!
//! WPD のオブジェクトは作成時にサイズを申告し、データを書き切ってから `Commit` で確定する。
//! 共通層は転送後に必ず `flush` を呼ぶので、そこで確定してデバイス側のエラーを返す。
//! **`flush` されずに drop されたら確定しない**（キャンセル・途中失敗。FTP の
//! `FtpWriter` が drop でも確定を試みるのと逆）——確定すれば、申告より短いデータで半端な
//! オブジェクトができるか、デバイスが拒んで終わるだけで、利用者が得るものが無い。
//!
//! サイズが分からない書き込み（`size_hint = None`、エクスポート経路）は、いったん一時ファイルに
//! 溜めて `flush` の時点で長さを確定させてから送る。
//!
//! # 上書きは古いほうを退避してから書く
//!
//! MTP に「既存オブジェクトの中身を差し替える」操作は無い。しかも端末によっては**同じフォルダーに
//! 同名のオブジェクトを作らせない**（実機 A208SH = Android の MTP で実測: 同名で作り始めると
//! データの書き込みが `E_FAIL` で拒まれ、元のファイルだけが残る）。そこで上書きは
//! （[`Replacement`]）
//!
//! 1. 古いオブジェクトを退避名（[`aside_name`]）へ改名する——**ここまでに何も消さない**
//! 2. 空いた本来の名前で書いて確定する
//! 3. 退避したほうを消す
//!
//! の順にする。2 が失敗・キャンセルされたら退避名を元へ戻す（元のファイルが元の名前で残る）。
//! 3 で退避を消せなければ警告ログだけ残して成功を返す（新しい中身は正しい名前で確定している）。
//!
//! 1 の改名を端末が受け付けない（`Unsupported`）なら、同名を許す端末とみなして従来の
//! 「同名で作って確定してから古いほうを消す」に降りる（[`Replacement::Alongside`]）。どちらの
//! 道でも、新しい中身が確定する前に元のファイルを消すことはない。

use super::com::{WpdDownload, WpdSession, WpdUpload};
use super::object_tree::ObjectIdCache;
use crate::domain::connection_provider::SessionLease;
use crate::domain::error::AppError;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// ダウンロード（`open_read`）。読み終わりか drop でセッションをプールへ返す。
pub(crate) struct WpdReader {
    download: WpdDownload,
    lease: SessionLease<WpdSession>,
}

impl WpdReader {
    pub(crate) fn new(download: WpdDownload, lease: SessionLease<WpdSession>) -> Self {
        Self { download, lease }
    }
}

impl Read for WpdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.download.read(buf).inspect_err(|e| {
            if e.kind() == ErrorKind::NotConnected {
                // 抜かれたデバイスのセッションをプールへ戻さない。
                self.lease.poison();
            }
        })
    }
}

/// アップロードに要るデバイス側の操作（実装は [`WpdSession`]、テストは偽物）。
pub(crate) trait UploadDevice: Send + 'static {
    type Upload: UploadStream;
    fn begin_upload(
        &self,
        parent_id: &str,
        name: &str,
        size: u64,
    ) -> Result<Self::Upload, AppError>;
    fn delete(&self, object_id: &str) -> Result<(), AppError>;
    fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError>;
}

/// 上書きのとき、古いほうを一時的に退避する名前。同じフォルダーの他の名前と重ならないよう、
/// 本来の名前にプロセス ID を足す（落ちて残っても、名前から元が分かる）。
pub(crate) fn aside_name(name: &str) -> String {
    format!("{name}.nextfiler-{}.bak", std::process::id())
}

/// 上書きで古いオブジェクトをどう扱っているか（モジュール doc）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Replacement {
    /// 古いほうを退避名へ改名済み。確定したら消し、失敗したら元の名前へ戻す。
    Aside(String),
    /// 改名できない端末。同名で作って確定してから古いほうを消す。
    Alongside(String),
}

/// 上書きの前段: 古いオブジェクト `old_id` を退避名へ改名する。改名を受け付けない端末では
/// [`Replacement::Alongside`] を返す（その他の失敗はそのまま返し、何も変えない）。
pub(crate) fn set_aside<S: UploadDevice + ?Sized>(
    device: &S,
    old_id: &str,
    name: &str,
) -> Result<Replacement, AppError> {
    match device.rename(old_id, &aside_name(name)) {
        Ok(()) => Ok(Replacement::Aside(old_id.to_string())),
        Err(AppError::Unsupported) => Ok(Replacement::Alongside(old_id.to_string())),
        Err(e) => Err(e),
    }
}

/// 上書きの後段（確定に成功した後）: 古いほうを消す。消せなくても新しい中身は確定しているので、
/// 警告ログに留めて成功扱いにする。
pub(crate) fn finish_replacement<S: UploadDevice + ?Sized>(device: &S, replacement: Replacement) {
    let (Replacement::Aside(old) | Replacement::Alongside(old)) = replacement;
    if let Err(e) = device.delete(&old) {
        log::warn!("WPD: the new content is in place but the old object {old} remains: {e}");
    }
}

/// 上書きを取りやめたとき: 退避していたら元の名前へ戻し、`path` の記録を元のオブジェクトへ
/// 戻す。
///
/// 退避の時点で `path` の記録は消してあるが、親は「列挙済み」のまま残る。記録を戻さないと、
/// 次の解決が「列挙済みの親に名前が無い」で `PathNotFound` を返し、元の名前へ戻した実在の
/// ファイルを不在と答える（PR #2753 のレビュー）。戻せなかったら親の「列挙済み」も外して、
/// 次の解決で列挙し直させる。
pub(crate) fn undo_replacement<S: UploadDevice + ?Sized>(
    device: &S,
    replacement: Replacement,
    name: &str,
    cache: &Mutex<ObjectIdCache>,
    path: &Path,
) {
    let old = match replacement {
        Replacement::Aside(old) => match device.rename(&old, name) {
            Ok(()) => old,
            Err(e) => {
                log::warn!(
                    "WPD: could not restore {old} from {:?} to {name:?}: {e}",
                    aside_name(name)
                );
                if let Ok(mut cache) = cache.lock() {
                    cache.forget_listing_of_parent(path);
                }
                return;
            }
        },
        // 改名していないので、古いほうは元の名前のまま居る。
        Replacement::Alongside(old) => old,
    };
    if let Ok(mut cache) = cache.lock() {
        cache.insert(path, old);
    }
}

/// 書きかけのアップロード（実装は [`WpdUpload`]）。
pub(crate) trait UploadStream: Send {
    fn buffer_size(&self) -> usize;
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()>;
    fn commit(self) -> Result<String, AppError>;
    fn cancel(self);
}

impl UploadDevice for WpdSession {
    type Upload = WpdUpload;
    fn begin_upload(&self, parent_id: &str, name: &str, size: u64) -> Result<WpdUpload, AppError> {
        WpdSession::begin_upload(self, parent_id, name, size)
    }
    fn delete(&self, object_id: &str) -> Result<(), AppError> {
        WpdSession::delete(self, object_id)
    }
    fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
        WpdSession::rename(self, object_id, new_name)
    }
}

impl UploadStream for WpdUpload {
    fn buffer_size(&self) -> usize {
        WpdUpload::buffer_size(self)
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        WpdUpload::write_all(self, buf)
    }
    fn commit(self) -> Result<String, AppError> {
        WpdUpload::commit(self)
    }
    fn cancel(self) {
        WpdUpload::cancel(self)
    }
}

/// 書き込み先の確定に要る情報。
pub(crate) struct UploadTarget {
    /// 宛先のデバイス内パス（キャッシュの記録に使う）。
    pub path: PathBuf,
    pub parent_id: String,
    pub name: String,
    /// 上書きなら、置き換える既存オブジェクトの ID。
    pub replaces: Option<String>,
}

enum Body<U> {
    /// サイズ申告済みでデバイスへ直接書いている。
    Direct { upload: U, remaining: u64 },
    /// サイズが分からないので一時ファイルへ溜めている。
    Spool(File),
    /// 確定済み・破棄済み。
    Done,
}

/// アップロード（`open_write`）。`flush` で確定し、drop だけなら破棄する。
pub(crate) struct WpdWriter<S: UploadDevice = WpdSession> {
    body: Body<S::Upload>,
    target: UploadTarget,
    /// 上書き中の古いオブジェクトの扱い（確定・取りやめで 1 度だけ消費する）。
    replacement: Option<Replacement>,
    lease: SessionLease<S>,
    cache: Arc<Mutex<ObjectIdCache>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl<S: UploadDevice> WpdWriter<S> {
    /// `size_hint` があればその長さで作成を始め、無ければ一時ファイルへ溜める。
    pub(crate) fn new(
        lease: SessionLease<S>,
        target: UploadTarget,
        size_hint: Option<u64>,
        cache: Arc<Mutex<ObjectIdCache>>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let replacement = match &target.replaces {
            Some(old) => Some(set_aside(lease.get(), old, &target.name)?),
            None => None,
        };
        // 古いほうを退避した名前で記録を残さない（以後その名前を引くと別物になる）。
        if replacement.is_some()
            && let Ok(mut cache) = cache.lock()
        {
            cache.invalidate(&target.path);
        }
        let body = match size_hint {
            Some(size) => match lease
                .get()
                .begin_upload(&target.parent_id, &target.name, size)
            {
                Ok(upload) => Body::Direct {
                    upload,
                    remaining: size,
                },
                Err(e) => {
                    if let Some(r) = replacement {
                        undo_replacement(lease.get(), r, &target.name, &cache, &target.path);
                    }
                    return Err(e);
                }
            },
            None => Body::Spool(tempfile::tempfile().map_err(AppError::Io)?),
        };
        Ok(Self {
            body,
            target,
            replacement,
            lease,
            cache,
            written: 0,
            progress,
            cancel,
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// 書きかけを捨てる。上書き中なら退避した古いほうを元の名前へ戻す。
    fn abort(&mut self) {
        if let Body::Direct { upload, .. } = std::mem::replace(&mut self.body, Body::Done) {
            upload.cancel();
        }
        self.restore();
    }

    /// 上書きを取りやめる（退避していれば元の名前へ戻す）。
    fn restore(&mut self) {
        if let Some(r) = self.replacement.take() {
            undo_replacement(
                self.lease.get(),
                r,
                &self.target.name,
                &self.cache,
                &self.target.path,
            );
        }
    }

    /// 確定する（溜めていたなら送ってから）。上書きなら確定後に古いオブジェクトを消し、
    /// 失敗したら退避した古いほうを元の名前へ戻す。
    fn finish(&mut self) -> io::Result<()> {
        let result = self.commit_body();
        match &result {
            Ok(()) => {
                if let Some(r) = self.replacement.take() {
                    finish_replacement(self.lease.get(), r);
                }
            }
            Err(_) => self.restore(),
        }
        result
    }

    fn commit_body(&mut self) -> io::Result<()> {
        let upload = match std::mem::replace(&mut self.body, Body::Done) {
            Body::Done => return Ok(()),
            Body::Direct { upload, remaining } => {
                if remaining != 0 {
                    upload.cancel();
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        format!("WPD upload ended {remaining} bytes short of the declared size"),
                    ));
                }
                upload
            }
            Body::Spool(mut file) => self.send_spooled(&mut file)?,
        };
        let new_id = upload.commit().map_err(to_io)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(&self.target.path, new_id);
        }
        Ok(())
    }

    fn send_spooled(&mut self, file: &mut File) -> io::Result<S::Upload> {
        let size = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(0))?;
        let mut upload = self
            .lease
            .get()
            .begin_upload(&self.target.parent_id, &self.target.name, size)
            .map_err(to_io)?;
        let mut buf = vec![0u8; upload.buffer_size()];
        loop {
            if self.is_cancelled() {
                upload.cancel();
                return Err(io::Error::other("WPD upload cancelled"));
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Err(e) = upload.write_all(&buf[..n]) {
                upload.cancel();
                self.poison_if_disconnected(&e);
                return Err(e);
            }
        }
        Ok(upload)
    }

    fn poison_if_disconnected(&mut self, e: &io::Error) {
        if e.kind() == ErrorKind::NotConnected {
            self.lease.poison();
        }
    }
}

impl<S: UploadDevice> Write for WpdWriter<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `Interrupted` は `write_all` が再試行して無限ループになるので使わない。
            return Err(io::Error::other("WPD upload cancelled"));
        }
        let result = match &mut self.body {
            Body::Done => Err(io::Error::other("WPD upload already finished")),
            Body::Spool(file) => file.write_all(buf),
            Body::Direct { upload, remaining } => {
                if buf.len() as u64 > *remaining {
                    Err(io::Error::new(
                        ErrorKind::InvalidInput,
                        "WPD upload exceeds the declared size",
                    ))
                } else {
                    upload
                        .write_all(buf)
                        .map(|()| *remaining -= buf.len() as u64)
                }
            }
        };
        if let Err(e) = result {
            self.poison_if_disconnected(&e);
            self.abort();
            return Err(e);
        }
        self.written += buf.len() as u64;
        if matches!(self.body, Body::Direct { .. })
            && let Some(cb) = &self.progress
        {
            cb(self.written);
        }
        Ok(buf.len())
    }

    /// 共通層は転送後に必ずここを呼ぶ。確定してデバイス側のエラーを返す。
    fn flush(&mut self) -> io::Result<()> {
        self.finish()
    }
}

impl<S: UploadDevice> Drop for WpdWriter<S> {
    fn drop(&mut self) {
        // flush されずに落ちた＝キャンセルか途中失敗。確定せずに捨てる（モジュール doc）。
        self.abort();
    }
}

fn to_io(e: AppError) -> io::Error {
    match e {
        AppError::Io(e) => e,
        other => io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::object_tree::{ObjectSource, WpdObject};
    use super::*;

    /// デバイスで起きたことの記録。
    #[derive(Default)]
    struct Log {
        events: Mutex<Vec<String>>,
    }

    impl Log {
        fn push(&self, e: impl Into<String>) {
            self.events.lock().unwrap().push(e.into());
        }
        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    /// 失敗させる段。
    #[derive(Clone, Copy, Default)]
    struct Faults {
        commit: bool,
        delete_old: bool,
        /// 改名を受け付けない端末（`Unsupported`）。
        no_rename: bool,
    }

    struct FakeDevice {
        log: Arc<Log>,
        faults: Faults,
    }

    struct FakeUpload {
        log: Arc<Log>,
        faults: Faults,
    }

    impl UploadDevice for FakeDevice {
        type Upload = FakeUpload;
        fn begin_upload(&self, _p: &str, name: &str, size: u64) -> Result<FakeUpload, AppError> {
            self.log.push(format!("begin {name} {size}"));
            Ok(FakeUpload {
                log: self.log.clone(),
                faults: self.faults,
            })
        }
        fn delete(&self, object_id: &str) -> Result<(), AppError> {
            self.log.push(format!("delete {object_id}"));
            if self.faults.delete_old && object_id == "old-id" {
                return Err(AppError::PermissionDenied("old".into()));
            }
            Ok(())
        }
        fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
            if self.faults.no_rename {
                self.log.push(format!("rename refused {object_id}"));
                return Err(AppError::Unsupported);
            }
            self.log.push(format!("rename {object_id} {new_name}"));
            Ok(())
        }
    }

    impl UploadStream for FakeUpload {
        fn buffer_size(&self) -> usize {
            4
        }
        fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
            self.log.push(format!("write {}", buf.len()));
            Ok(())
        }
        fn commit(self) -> Result<String, AppError> {
            if self.faults.commit {
                self.log.push("commit failed");
                return Err(AppError::Io(io::Error::other("device refused")));
            }
            self.log.push("commit");
            Ok("new-id".into())
        }
        fn cancel(self) {
            self.log.push("cancel");
        }
    }

    /// 列挙されたら落ちる列挙元（キャッシュだけで答えられることの確認用）。
    struct NoSource;

    impl ObjectSource for NoSource {
        fn children(&self, _: &str) -> Result<Vec<WpdObject>, AppError> {
            panic!("must not enumerate");
        }
    }

    type Fixture = (WpdWriter<FakeDevice>, Arc<Log>, Arc<Mutex<ObjectIdCache>>);

    fn writer(faults: Faults, size_hint: Option<u64>, replaces: Option<&str>) -> Fixture {
        let log = Arc::new(Log::default());
        let device = FakeDevice {
            log: log.clone(),
            faults,
        };
        let cache = Arc::new(Mutex::new(ObjectIdCache::default()));
        let target = UploadTarget {
            path: PathBuf::from("/S/a.jpg"),
            parent_id: "parent".into(),
            name: "a.jpg".into(),
            replaces: replaces.map(String::from),
        };
        let w = WpdWriter::new(
            SessionLease::detached(device),
            target,
            size_hint,
            cache.clone(),
            None,
            None,
        )
        .unwrap();
        (w, log, cache)
    }

    fn aside() -> String {
        format!("rename old-id {}", aside_name("a.jpg"))
    }

    /// 新規は本来の名前で作るだけ（退避も改名も使わない）。
    #[test]
    fn new_file_is_written_under_its_name() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), None);
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(log.events(), vec!["begin a.jpg 3", "write 3", "commit"]);
    }

    /// 上書きは古いほうを退避してから本来の名前で書き、確定したら退避を消す。同名で作り始めると
    /// 端末が拒む（実機 A208SH）ので、退避より前に作り始めてはいけない。
    #[test]
    fn overwrite_sets_old_aside_then_writes() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                aside(),
                "begin a.jpg 3".into(),
                "write 3".into(),
                "commit".into(),
                "delete old-id".into(),
            ]
        );
    }

    /// 取りやめて元の名前へ戻したら、記録も元のオブジェクトへ戻す（親が列挙済みのままでも
    /// 元のファイルを「無い」と答えない）。
    #[test]
    fn restored_object_is_recorded_again() {
        let (mut w, _, cache) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"ab").unwrap();
        drop(w);
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "old-id");
    }

    /// 確定に失敗したら古いほうを消さず、元の名前へ戻す（元のファイルが元の名前で残る）。
    #[test]
    fn failed_commit_restores_old_object() {
        let faults = Faults {
            commit: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        drop(w);
        let events = log.events();
        assert!(
            !events.iter().any(|e| e.starts_with("delete")),
            "{events:?}"
        );
        assert_eq!(events.last().unwrap(), "rename old-id a.jpg");
    }

    /// 改名を受け付けない端末では、旧の方式（同名で作って確定してから古いほうを消す）に降りる。
    /// **元のファイルを先に消してはいけない**——改名に失敗した時点で何も消えていない。
    #[test]
    fn device_without_rename_falls_back_to_writing_alongside() {
        let faults = Faults {
            no_rename: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                "rename refused old-id",
                "begin a.jpg 3",
                "write 3",
                "commit",
                "delete old-id",
            ]
        );
    }

    /// 改名を受け付けない端末で確定に失敗しても、古いほうは消えない。
    #[test]
    fn device_without_rename_keeps_old_on_failure() {
        let faults = Faults {
            no_rename: true,
            commit: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        drop(w);
        let events = log.events();
        assert!(
            !events.iter().any(|e| e.starts_with("delete")),
            "{events:?}"
        );
    }

    /// 退避を消せなくても、新しい中身は確定しているので成功を返す（退避が残るだけ）。
    #[test]
    fn undeletable_aside_is_only_a_warning() {
        let faults = Faults {
            delete_old: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(log.events().last().unwrap(), "delete old-id");
    }

    /// flush されずに落ちた（キャンセル・途中失敗）書き込みは確定せず破棄し、退避を元へ戻す。
    #[test]
    fn drop_without_flush_cancels_and_restores() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"ab").unwrap();
        drop(w);
        assert_eq!(
            log.events(),
            vec![
                aside(),
                "begin a.jpg 3".into(),
                "write 2".into(),
                "cancel".into(),
                "rename old-id a.jpg".into(),
            ]
        );
    }

    /// 申告より短いまま flush したら確定しない（半端なオブジェクトを作らない）。
    #[test]
    fn short_upload_is_not_committed() {
        let (mut w, log, _) = writer(Faults::default(), Some(5), None);
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        let events = log.events();
        assert!(!events.iter().any(|e| e == "commit"), "{events:?}");
    }

    /// サイズ不明の書き込みは溜めておき、flush で実際の長さを申告して送る。確定した ID は
    /// キャッシュに記録し、次の解決で列挙し直さない。
    #[test]
    fn unknown_size_is_spooled_then_sent() {
        let (mut w, log, cache) = writer(Faults::default(), None, Some("old-id"));
        w.write_all(b"hello").unwrap();
        assert_eq!(log.events(), vec![aside()]);
        w.flush().unwrap();
        let events = log.events();
        assert_eq!(events[1], "begin a.jpg 5");
        assert_eq!(events.last().unwrap(), "delete old-id");
        drop(w);
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "new-id");
    }
}
