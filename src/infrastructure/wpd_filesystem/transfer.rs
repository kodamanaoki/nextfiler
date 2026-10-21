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
//! # 上書きは一時名で書き終えてから入れ替える
//!
//! MTP に「既存オブジェクトの中身を差し替える」操作は無い。しかも端末によっては**同じフォルダーに
//! 同名のオブジェクトを作らせない**（実機 A208SH = Android の MTP で実測: 同名で作り始めると
//! データの書き込みが `E_FAIL` で拒まれ、元のファイルだけが残る）。そこで上書きは
//!
//! 1. 一時名（[`staging_name`]）で書いて確定する
//! 2. 古いオブジェクトを消す
//! 3. 一時名を本来の名前へ改名する
//!
//! の順にする。転送が失敗しても元のファイルは残る（クラウドの上書きと同じ「書き終えてから消す」）。
//! 2 で古いほうを消せなければ、書いた一時オブジェクトを消して失敗を返す（元のファイルはそのまま）。
//! 3 の改名を端末が受け付けなければ失敗を返し、中身は一時名のまま残る（元のファイルは既に無い）。

use super::com::{WpdDownload, WpdSession, WpdUpload};
use super::object_tree::ObjectIdCache;
use crate::domain::connection_provider::SessionLease;
use crate::domain::error::AppError;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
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

/// 上書きのとき、いったん書き込む一時名。同じフォルダーの他の名前と重ならないよう、本来の名前に
/// プロセス ID を足す。
pub(crate) fn staging_name(name: &str) -> String {
    format!("{name}.nextfiler-{}.tmp", std::process::id())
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
    /// 上書きなら、確定後に消す既存オブジェクトの ID。
    pub replaces: Option<String>,
}

impl UploadTarget {
    /// 実際に作るときの名前（上書きなら一時名、モジュール doc）。
    fn upload_name(&self) -> String {
        match self.replaces {
            Some(_) => staging_name(&self.name),
            None => self.name.clone(),
        }
    }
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
        let body = match size_hint {
            Some(size) => Body::Direct {
                upload: lease
                    .get()
                    .begin_upload(&target.parent_id, &target.upload_name(), size)?,
                remaining: size,
            },
            None => Body::Spool(tempfile::tempfile().map_err(AppError::Io)?),
        };
        Ok(Self {
            body,
            target,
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

    /// 書きかけを捨てる。
    fn abort(&mut self) {
        if let Body::Direct { upload, .. } = std::mem::replace(&mut self.body, Body::Done) {
            upload.cancel();
        }
    }

    /// 確定する（溜めていたなら送ってから）。上書きなら古いオブジェクトと入れ替える。
    fn finish(&mut self) -> io::Result<()> {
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
        if let Some(old) = self.target.replaces.take() {
            let session = self.lease.get();
            if let Err(e) = session.delete(&old) {
                // 元のファイルを残し、書いた一時オブジェクトを片付けて失敗を返す。
                if let Err(cleanup) = session.delete(&new_id) {
                    log::warn!("WPD: could not remove staging object {new_id}: {cleanup}");
                }
                return Err(to_io(e));
            }
            if let Err(e) = session.rename(&new_id, &self.target.name) {
                return Err(io::Error::other(format!(
                    "WPD: wrote the new content as {:?} but could not rename it to {:?}: {e}",
                    staging_name(&self.target.name),
                    self.target.name
                )));
            }
        }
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
            .begin_upload(&self.target.parent_id, &self.target.upload_name(), size)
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
    use std::path::Path;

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
        rename: bool,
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
            self.log.push(format!("rename {object_id} {new_name}"));
            if self.faults.rename {
                return Err(AppError::Unsupported);
            }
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

    fn staged() -> String {
        staging_name("a.jpg")
    }

    /// 新規は本来の名前で作るだけ（一時名も改名も使わない）。
    #[test]
    fn new_file_is_written_under_its_name() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), None);
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(log.events(), vec!["begin a.jpg 3", "write 3", "commit"]);
    }

    /// 上書きは一時名で書いて確定し、古いものを消してから本来の名前へ改名する。同名で作り始めると
    /// 端末が拒む（実機 A208SH）ので、本来の名前で作り始めてはいけない。
    #[test]
    fn overwrite_stages_then_swaps() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                format!("begin {} 3", staged()),
                "write 3".into(),
                "commit".into(),
                "delete old-id".into(),
                "rename new-id a.jpg".into(),
            ]
        );
    }

    /// 確定に失敗したら古いオブジェクトは消さない（元のファイルが残る）。
    #[test]
    fn failed_commit_keeps_old_object() {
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
    }

    /// 古いものを消せなければ、書いた一時オブジェクトを片付けて失敗を返す（元のファイルはそのまま）。
    #[test]
    fn undeletable_old_object_rolls_back_staging() {
        let faults = Faults {
            delete_old: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        let events = log.events();
        assert_eq!(
            events[events.len() - 2..],
            ["delete old-id", "delete new-id"]
        );
        assert!(
            !events.iter().any(|e| e.starts_with("rename")),
            "{events:?}"
        );
    }

    /// 改名を拒む端末では失敗を返す（中身は一時名で残る）。成功と取り違えさせない。
    #[test]
    fn refused_rename_is_reported() {
        let faults = Faults {
            rename: true,
            ..Faults::default()
        };
        let (mut w, _, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        let err = w.flush().unwrap_err();
        assert!(err.to_string().contains(&staged()), "{err}");
    }

    /// flush されずに落ちた（キャンセル・途中失敗）書き込みは確定せず破棄し、古いものも消さない。
    #[test]
    fn drop_without_flush_cancels() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"ab").unwrap();
        drop(w);
        assert_eq!(
            log.events(),
            vec![
                format!("begin {} 3", staged()),
                "write 2".into(),
                "cancel".into()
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
        assert!(log.events().is_empty());
        w.flush().unwrap();
        let events = log.events();
        assert_eq!(events[0], format!("begin {} 5", staged()));
        assert_eq!(events.last().unwrap(), "rename new-id a.jpg");
        drop(w);
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "new-id");
    }
}
