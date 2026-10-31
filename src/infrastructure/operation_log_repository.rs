//! Storage of the persistent operation log (#1449). Reads and writes `operation_log.jsonl` next
//! to the exe.
//!
//! - Entries are appended as JSON Lines, one entry per line. The file is separate from
//!   `config.toml` for the same reason as
//!   [`folder_size_cache_repository`](super::folder_size_cache_repository): so that it is not
//!   caught up in the settings' whole-file write-back.
//! - Lines that cannot be parsed (half-written, unknown values) are skipped. **A rewrite drops
//!   those lines** (what cannot be read cannot be written back). When appending after a
//!   half-written line, a newline is supplied first so that the new entry is not swept into the
//!   unreadable line.
//! - When the limit is exceeded, the file is rewritten with the newest N entries.
//! - Both writing and reading run on a dedicated thread ([`OperationLogWriter`]). The UI thread
//!   is not stopped by I/O (with the exe on SMB it could stall for tens of seconds). The screen
//!   opens only after [`snapshot_with`](OperationLogWriter::snapshot_with) has finished
//!   reading. Only at exit does [`flush`](OperationLogWriter::flush) wait until the queue has
//!   been written out.
//! - Several processes may append at the same time (in append mode, one line is one write), but
//!   races between rewrites are not prevented.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use crate::application::operation_log::OperationLogEntry;
use crate::infrastructure::app_paths;

/// Reads and writes `operation_log.jsonl`.
#[derive(Clone, Debug)]
pub struct OperationLogRepository {
    file_path: PathBuf,
}

impl OperationLogRepository {
    pub fn new(path: PathBuf) -> Self {
        Self { file_path: path }
    }

    /// Appends one entry at the end. One line is written with a single `write_all`.
    ///
    /// If the file does not end with a newline (the previous process crashed mid-write), a
    /// newline is supplied first. Without it, the half-written line and the new entry would run
    /// together on one line, and **even the new entry** would become unreadable.
    pub fn append(&self, entry: &OperationLogEntry) -> std::io::Result<()> {
        let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.file_path)?;
        if file.metadata()?.len() > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.insert(0, '\n');
            }
        }
        file.write_all(line.as_bytes())
    }

    /// Returns all entries, oldest first. Lines that cannot be parsed are skipped.
    pub fn load(&self) -> Vec<OperationLogEntry> {
        let text = match fs::read(&self.file_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                log::warn!("failed to read the operation log: {e}");
                return Vec::new();
            }
        };
        let mut skipped = 0usize;
        let mut entries = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<OperationLogEntry>(line) {
                Ok(e) => entries.push(e),
                Err(_) => skipped += 1,
            }
        }
        if skipped > 0 {
            log::warn!("skipped {skipped} unparsable operation log lines");
        }
        entries
    }

    /// The number of non-empty lines. 0 if the file does not exist.
    pub fn line_count(&self) -> usize {
        match fs::read(&self.file_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count(),
            Err(_) => 0,
        }
    }

    /// Rewrites the file keeping only the last `max_entries` entries. Does nothing if it already
    /// fits.
    pub fn compact(&self, max_entries: usize) -> std::io::Result<()> {
        let entries = self.load();
        if entries.len() <= max_entries {
            return Ok(());
        }
        let keep = &entries[entries.len() - max_entries..];
        let mut tmp_name = self.file_path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp_path = PathBuf::from(tmp_name);
        let result = (|| {
            let mut buf = String::new();
            for e in keep {
                buf.push_str(&serde_json::to_string(e).map_err(std::io::Error::other)?);
                buf.push('\n');
            }
            let mut tmp = fs::File::create(&tmp_path)?;
            tmp.write_all(buf.as_bytes())?;
            tmp.sync_all()?;
            drop(tmp);
            fs::rename(&tmp_path, &self.file_path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        result
    }
}

enum Command {
    Record {
        entry: Box<OperationLogEntry>,
        max_entries: usize,
    },
    Snapshot {
        reply: mpsc::Sender<Vec<OperationLogEntry>>,
    },
    /// After reading, calls `deliver` on the writer thread (the caller is not made to wait).
    SnapshotWith { deliver: Deliver },
}

/// The receiver passed to [`OperationLogWriter::snapshot_with`].
pub type Deliver = Box<dyn FnOnce(Vec<OperationLogEntry>) + Send>;

/// The entry point to the writer thread. The UI has two entry points,
/// [`record_configured`](Self::record_configured) and [`snapshot_with`](Self::snapshot_with)
/// (plus [`flush`](Self::flush) at exit).
pub struct OperationLogWriter {
    tx: mpsc::Sender<Command>,
    repo: OperationLogRepository,
    /// The retention count (`AppConfig::operation_log_max_entries`). It is not held in per-window
    /// state; it is pushed in here at startup and when the settings are applied (the same two
    /// places where the parallel-execution and Virtual Trash policies are pushed to
    /// `JobManager`).
    max_entries: AtomicUsize,
}

impl OperationLogWriter {
    pub fn spawn(repo: OperationLogRepository) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let worker_repo = repo.clone();
        let spawned = std::thread::Builder::new()
            .name("operation-log".into())
            .spawn(move || {
                let mut count: Option<usize> = None;
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        Command::Record { entry, max_entries } => {
                            let n = count.get_or_insert_with(|| worker_repo.line_count());
                            match worker_repo.append(&entry) {
                                Ok(()) => *n += 1,
                                Err(e) => {
                                    log::warn!("failed to append to the operation log: {e}");
                                    continue;
                                }
                            }
                            let slack = (max_entries / 10).max(10);
                            if *n > max_entries + slack {
                                match worker_repo.compact(max_entries) {
                                    Ok(()) => *n = max_entries,
                                    Err(e) => {
                                        log::warn!("failed to compact the operation log: {e}")
                                    }
                                }
                            }
                        }
                        Command::Snapshot { reply } => {
                            let _ = reply.send(worker_repo.load());
                        }
                        Command::SnapshotWith { deliver } => deliver(worker_repo.load()),
                    }
                }
            });
        if let Err(e) = spawned {
            log::warn!("failed to spawn the operation log writer: {e}");
        }
        Self {
            tx,
            repo,
            // **Disabled (0) until it is pushed in.** The main window's initialization
            // (`main_window_initializer`) always replaces it with the configured value. If it
            // started at the default (1000), tests that run completion handling without creating
            // a main window (such as `tests/window_state_test.rs`) would write to the real log
            // next to the test exe.
            max_entries: AtomicUsize::new(0),
        }
    }

    /// Replaces the retention count. `0` stops recording from then on.
    pub fn set_max_entries(&self, max_entries: usize) {
        self.max_entries.store(max_entries, Ordering::Relaxed);
    }

    /// The current retention count (`0` means nothing is recorded).
    pub fn max_entries(&self) -> usize {
        self.max_entries.load(Ordering::Relaxed)
    }

    /// Records one entry with the configured retention count. **It is called from exactly one
    /// place, the recording point** (`tests/operation_log_record_point_test.rs`). No entry point
    /// that takes the count directly is exposed.
    pub fn record_configured(&self, entry: OperationLogEntry) {
        self.record_with(entry, self.max_entries.load(Ordering::Relaxed));
    }

    /// Records one entry. `max_entries == 0` means disabled and nothing is done.
    fn record_with(&self, entry: OperationLogEntry, max_entries: usize) {
        if max_entries == 0 {
            return;
        }
        let cmd = Command::Record {
            entry: Box::new(entry),
            max_entries,
        };
        if self.tx.send(cmd).is_err() {
            log::warn!("operation log writer is gone; entry dropped");
        }
    }

    /// Reads all entries (oldest first) and hands them to `deliver` **on the writer thread**.
    /// The caller does not wait.
    ///
    /// Records queued earlier are processed before the read, so an operation that has just
    /// finished is included. If the thread is dead, the read happens on a throwaway read-only
    /// thread (the guarantee that the caller is not stopped by I/O is unchanged).
    pub fn snapshot_with(&self, deliver: Deliver) {
        if let Err(mpsc::SendError(Command::SnapshotWith { deliver })) =
            self.tx.send(Command::SnapshotWith { deliver })
        {
            let repo = self.repo.clone();
            let _ = std::thread::Builder::new()
                .name("operation-log-read".into())
                .spawn(move || deliver(repo.load()));
        }
    }

    /// All entries (oldest first). The queue is processed before the read, and **the caller
    /// waits meanwhile** — so do not call it from the UI (use
    /// [`snapshot_with`](Self::snapshot_with)). It exists for the write-out at exit and for
    /// tests. If the thread is dead, it reads directly on the caller's thread.
    pub fn snapshot(&self) -> Vec<OperationLogEntry> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Command::Snapshot { reply }).is_ok()
            && let Ok(entries) = rx.recv()
        {
            return entries;
        }
        self.repo.load()
    }

    /// The single writer for the whole app.
    pub fn global() -> &'static OperationLogWriter {
        static WRITER: OnceLock<OperationLogWriter> = OnceLock::new();
        WRITER.get_or_init(|| {
            OperationLogWriter::spawn(OperationLogRepository::new(app_paths::operation_log_file()))
        })
    }

    /// Waits until the queue has been written out. Called once at app exit — the writer thread
    /// is detached and disappears with its queue when the process exits, so an operation that
    /// finished just before closing would otherwise not be kept.
    pub fn flush(&self) {
        let _ = self.snapshot();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::operation_log::{LogOrigin, LogOutcome};

    fn entry(n: usize) -> OperationLogEntry {
        OperationLogEntry {
            at: chrono::Local::now().to_rfc3339(),
            operation: format!("op{n}"),
            origin: LogOrigin::Forward,
            outcome: LogOutcome::Succeeded,
            target: String::new(),
            items: Vec::new(),
            total: 0,
            destination: None,
            detail: String::new(),
        }
    }

    fn temp_repo() -> (tempfile::TempDir, OperationLogRepository) {
        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = OperationLogRepository::new(dir.path().join("operation_log.jsonl"));
        (dir, repo)
    }

    #[test]
    fn append_then_load_round_trips() {
        let (_dir, repo) = temp_repo();
        repo.append(&entry(1)).unwrap();
        repo.append(&entry(2)).unwrap();
        let loaded = repo.load();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].operation, "op1");
        assert_eq!(loaded[1].operation, "op2");
        assert_eq!(repo.line_count(), 2);
    }

    #[test]
    fn load_skips_broken_and_unknown_lines() {
        let (_dir, repo) = temp_repo();
        let good1 = serde_json::to_string(&entry(1)).unwrap();
        let good2 = serde_json::to_string(&entry(2)).unwrap();
        let unknown = good1.replace("\"succeeded\"", "\"exploded\"");
        assert_ne!(unknown, good1);
        let text = format!("{good1}\n{{\"at\":\"x\"\n{unknown}\n\n{good2}\n");
        fs::write(&repo.file_path, text).unwrap();
        let loaded = repo.load();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].operation, "op1");
        assert_eq!(loaded[1].operation, "op2");
    }

    /// Even when appending to a file the previous process left half-written (no trailing
    /// newline), **the new entry is readable**. Without the supplied newline it would run
    /// together with the half-written line on one line, and even the new entry would be
    /// discarded.
    #[test]
    fn append_after_a_torn_line_keeps_the_new_entry() {
        let (_dir, repo) = temp_repo();
        let good = serde_json::to_string(&entry(1)).unwrap();
        fs::write(&repo.file_path, format!("{good}\n{{\"at\":\"tor")).unwrap();
        repo.append(&entry(2)).unwrap();
        let ops: Vec<String> = repo.load().into_iter().map(|e| e.operation).collect();
        assert_eq!(ops, vec!["op1", "op2"]);
    }

    /// The entry point that reads without making the caller wait also writes the records queued
    /// earlier before it reads.
    #[test]
    fn snapshot_with_delivers_after_queued_records() {
        let (_dir, repo) = temp_repo();
        let writer = OperationLogWriter::spawn(repo);
        writer.record_with(entry(3), 100);
        let (tx, rx) = mpsc::channel();
        writer.snapshot_with(Box::new(move |entries| {
            let _ = tx.send(entries);
        }));
        let entries = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the list should arrive after reading");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].operation, "op3");
    }

    #[test]
    fn load_of_missing_file_is_empty() {
        let (_dir, repo) = temp_repo();
        assert!(repo.load().is_empty());
        assert_eq!(repo.line_count(), 0);
    }

    #[test]
    fn compact_keeps_the_newest_entries() {
        let (dir, repo) = temp_repo();
        for i in 0..5 {
            repo.append(&entry(i)).unwrap();
        }
        repo.compact(2).unwrap();
        let loaded = repo.load();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].operation, "op3");
        assert_eq!(loaded[1].operation, "op4");
        assert!(!dir.path().join("operation_log.jsonl.tmp").exists());
    }

    #[test]
    fn writer_compacts_after_the_slack() {
        let (_dir, repo) = temp_repo();
        let writer = OperationLogWriter::spawn(repo.clone());
        for i in 0..21 {
            writer.record_with(entry(i), 10);
        }
        writer.flush();
        let loaded = repo.load();
        assert!((10..=20).contains(&loaded.len()), "{}", loaded.len());
        assert_eq!(loaded.last().unwrap().operation, "op20");
    }

    #[test]
    fn writer_with_zero_max_records_nothing() {
        let (_dir, repo) = temp_repo();
        let writer = OperationLogWriter::spawn(repo.clone());
        writer.record_with(entry(1), 0);
        writer.flush();
        assert!(!repo.file_path.exists());
    }

    #[test]
    fn snapshot_sees_records_queued_before_it() {
        let (_dir, repo) = temp_repo();
        let writer = OperationLogWriter::spawn(repo);
        writer.record_with(entry(7), 100);
        let snap = writer.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].operation, "op7");
    }
}
