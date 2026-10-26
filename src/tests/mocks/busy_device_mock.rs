//! 読み取りが開いている間は書き込み・改名を BUSY で拒む端末（WPD）を `MockFileSystem` の上に再現する。
//! #2796 / #2800。
//!
//! WPD は同じ端末でダウンロードのストリームが開いていると `begin_upload`・上書きの退避改名を
//! `ERROR_BUSY` で拒む。`BusyDeviceFs` は「出所の reader が生きている間は `open_write` / `rename` を
//! 拒む」端末を再現する（生存数は reader の `Drop` で減る）。`busy_while_writing` を立てると、
//! writer が生きている間の `open_read` も拒む。

use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::tests::mocks::MockFileSystem;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// 生存数を数える reader。最初の `read` でキャンセルを立てる設定もできる。
pub struct CountedReader {
    pub inner: Cursor<Vec<u8>>,
    pub alive: Arc<AtomicUsize>,
    pub cancel_on_read: Option<Arc<AtomicBool>>,
}

impl Read for CountedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(flag) = &self.cancel_on_read {
            flag.store(true, Ordering::SeqCst);
        }
        self.inner.read(buf)
    }
}

impl Drop for CountedReader {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 生存数を数える writer。
pub struct CountedWriter {
    pub inner: Box<dyn std::io::Write + Send>,
    pub alive: Arc<AtomicUsize>,
}

impl std::io::Write for CountedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl Drop for CountedWriter {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `MockFileSystem` に委譲し、端末の「読み取りが開いている間は書けない」制約を足す FS。
pub struct BusyDeviceFs {
    pub inner: MockFileSystem,
    pub needs_closed: bool,
    /// 端末が数える reader の生存数。別インスタンスどうしでも同じ値を渡して共有できる。
    pub alive: Arc<AtomicUsize>,
    /// 真なら、reader が生きている間の `open_write` / `rename` を BUSY 相当で拒む。
    pub busy_while_reading: bool,
    /// `open_write` の時点の reader 生存数。
    pub alive_at_open_write: Arc<Mutex<Vec<usize>>>,
    pub cancel_on_read: Option<Arc<AtomicBool>>,
    /// `open_write` に渡されたサイズヒント。
    pub size_hints: Arc<Mutex<Vec<Option<u64>>>>,
    /// 真なら `get_item` の大きさを 0 と答える（`WPD_OBJECT_SIZE` を返さない端末）。
    pub lists_zero_size: bool,
    /// 生きている writer の数（`open_write` が返した writer の `Drop` で減る）。
    pub writers_alive: Arc<AtomicUsize>,
    /// 真なら、writer が生きている間の `open_read` を BUSY 相当で拒む（アップロードを開いたままの
    /// ダウンロード開始。結合が出力を開いたままパートを読む形、#2800）。既定は偽。
    pub busy_while_writing: bool,
    /// 真なら `canonicalize_path` の 1 回目だけ別の場所へ解決する（片側だけ別の値になる FS。#2805）。
    pub first_canonicalize_elsewhere: bool,
    pub canonicalize_calls: AtomicUsize,
}

impl BusyDeviceFs {
    pub fn new(inner: MockFileSystem, needs_closed: bool, alive: Arc<AtomicUsize>) -> Self {
        Self {
            inner,
            needs_closed,
            alive,
            busy_while_reading: true,
            alive_at_open_write: Arc::new(Mutex::new(Vec::new())),
            cancel_on_read: None,
            size_hints: Arc::new(Mutex::new(Vec::new())),
            lists_zero_size: false,
            writers_alive: Arc::new(AtomicUsize::new(0)),
            busy_while_writing: false,
            first_canonicalize_elsewhere: false,
            canonicalize_calls: AtomicUsize::new(0),
        }
    }

    pub fn busy_error() -> AppError {
        AppError::Io(std::io::Error::other("ERROR_BUSY (mock)"))
    }
}

impl FileSystem for BusyDeviceFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let mut item = self.inner.get_item(path)?;
        if self.lists_zero_size {
            item.size = 0;
        }
        Ok(item)
    }
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        let n = self.canonicalize_calls.fetch_add(1, Ordering::SeqCst);
        if self.first_canonicalize_elsewhere && n == 0 {
            return PathBuf::from("/elsewhere").join(path.file_name().unwrap_or_default());
        }
        path.to_path_buf()
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        if self.busy_while_writing && self.writers_alive.load(Ordering::SeqCst) > 0 {
            return Err(Self::busy_error());
        }
        let mut raw = self.inner.open_read(path)?;
        let mut data = Vec::new();
        raw.read_to_end(&mut data).map_err(AppError::Io)?;
        self.alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(CountedReader {
            inner: Cursor::new(data),
            alive: self.alive.clone(),
            cancel_on_read: self.cancel_on_read.clone(),
        }))
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for BusyDeviceFs {
    fn supports_native_transfer(&self) -> bool {
        false
    }
    fn needs_source_closed_before_write(&self) -> bool {
        self.needs_closed
    }
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if self.busy_while_reading && self.alive.load(Ordering::SeqCst) > 0 {
            return Err(Self::busy_error());
        }
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        if self.busy_while_reading && self.alive.load(Ordering::SeqCst) > 0 {
            return Err(Self::busy_error());
        }
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.copy_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let alive = self.alive.load(Ordering::SeqCst);
        self.alive_at_open_write.lock().unwrap().push(alive);
        self.size_hints.lock().unwrap().push(size_hint);
        if self.busy_while_reading && alive > 0 {
            return Err(Self::busy_error());
        }
        let inner =
            self.inner
                .open_write(path, size_hint, progress_callback, cancellation_token)?;
        self.writers_alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(CountedWriter {
            inner,
            alive: self.writers_alive.clone(),
        }))
    }
}
