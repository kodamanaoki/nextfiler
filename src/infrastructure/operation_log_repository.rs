//! 永続操作ログ（#1449）の保存。exe の隣の `operation_log.jsonl` を読み書きする。
//!
//! - 1 行 1 件の JSON Lines で追記する。`config.toml` と別ファイルなのは
//!   [`folder_size_cache_repository`](super::folder_size_cache_repository) と同じ理由で、
//!   設定の全体書き戻しに巻き込まれないため。
//! - 解釈できない行（書きかけ・未知の値）は読み飛ばす。
//! - 上限を超えたら新しい N 件へ書き直す。
//! - 書き込みは専用スレッド（[`OperationLogWriter`]）で行う。UI スレッドを I/O で止めない
//!   （exe が SMB 上にあると数十秒止まりうる）。
//! - 複数プロセスが同時に追記してもよい（append モードで 1 行を 1 回の write）が、
//!   書き直しの競合までは防がない。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use crate::application::operation_log::OperationLogEntry;
use crate::infrastructure::app_paths;

/// `operation_log.jsonl` の読み書き。
#[derive(Clone, Debug)]
pub struct OperationLogRepository {
    file_path: PathBuf,
}

impl OperationLogRepository {
    pub fn new(path: PathBuf) -> Self {
        Self { file_path: path }
    }

    /// 1 件を末尾へ追記する。1 行を 1 回の `write_all` で書く。
    pub fn append(&self, entry: &OperationLogEntry) -> std::io::Result<()> {
        let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file_path)?;
        file.write_all(line.as_bytes())
    }

    /// 古い順に全件を返す。解釈できない行は飛ばす。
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

    /// 空でない行の数。ファイルが無ければ 0。
    pub fn line_count(&self) -> usize {
        match fs::read(&self.file_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count(),
            Err(_) => 0,
        }
    }

    /// 末尾 `max_entries` 件だけを残して書き直す。既に収まっていれば何もしない。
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
}

/// 書き込みスレッドへの窓口。UI からの入口は [`record_configured`](Self::record_configured) と
/// [`snapshot`](Self::snapshot) の 2 つ。
pub struct OperationLogWriter {
    tx: mpsc::Sender<Command>,
    repo: OperationLogRepository,
    /// 保持件数（`AppConfig::operation_log_max_entries`）。窓ごとの状態に持たず、起動時と設定の
    /// 反映時にここへ流し込む（並列実行・仮想ごみ箱の方針を `JobManager` へ流すのと同じ 2 か所）。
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
                    }
                }
            });
        if let Err(e) = spawned {
            log::warn!("failed to spawn the operation log writer: {e}");
        }
        Self {
            tx,
            repo,
            // **流し込まれるまでは無効（0）。** 主窓の初期化（`main_window_initializer`）が設定の
            // 値で必ず差し替える。既定値（1000）で始めると、主窓を作らずに完了処理を通すテスト
            // （`tests/window_state_test.rs` など）が、テスト exe の隣の本物のログへ書き込む。
            max_entries: AtomicUsize::new(0),
        }
    }

    /// 保持件数を差し替える。`0` で以後の記録を止める。
    pub fn set_max_entries(&self, max_entries: usize) {
        self.max_entries.store(max_entries, Ordering::Relaxed);
    }

    /// いまの保持件数（`0` は記録しない）。
    pub fn max_entries(&self) -> usize {
        self.max_entries.load(Ordering::Relaxed)
    }

    /// 設定された保持件数で 1 件を記録する。
    pub fn record_configured(&self, entry: OperationLogEntry) {
        self.record(entry, self.max_entries.load(Ordering::Relaxed));
    }

    /// 1 件を記録する。`max_entries == 0` は無効で何もしない。
    pub fn record(&self, entry: OperationLogEntry, max_entries: usize) {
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

    /// 全件（古い順）。待ち行列に積まれた記録を先に処理してから読む。
    /// スレッドが死んでいれば呼び出し元のスレッドで直接読む。
    pub fn snapshot(&self) -> Vec<OperationLogEntry> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Command::Snapshot { reply }).is_ok()
            && let Ok(entries) = rx.recv()
        {
            return entries;
        }
        self.repo.load()
    }

    /// アプリ全体で 1 つの書き込み口。
    pub fn global() -> &'static OperationLogWriter {
        static WRITER: OnceLock<OperationLogWriter> = OnceLock::new();
        WRITER.get_or_init(|| {
            OperationLogWriter::spawn(OperationLogRepository::new(app_paths::operation_log_file()))
        })
    }

    /// テスト用: 待ち行列を掃く。
    #[cfg(test)]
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
        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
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
            writer.record(entry(i), 10);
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
        writer.record(entry(1), 0);
        writer.flush();
        assert!(!repo.file_path.exists());
    }

    #[test]
    fn snapshot_sees_records_queued_before_it() {
        let (_dir, repo) = temp_repo();
        let writer = OperationLogWriter::spawn(repo);
        writer.record(entry(7), 100);
        let snap = writer.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].operation, "op7");
    }
}
