//! `ArchiveFileSystem` の書き込み側（#1477）。物理書庫の ZIP だけが書ける。
//!
//! # 仕組み
//!
//! 書庫は 1 回の書き換えでしか変えられない（`ArchiveEditor::apply`）。転送ジョブは項目ごとに
//! `open_write` を呼ぶので、そのまま書くと項目数だけ書庫を書き直す。そこで宛先 FS の
//! `begin_write_batch` / `commit_write_batch` で挟まれた間の**加える系の操作**は計画
//! （[`ArchiveEditPlan`]）へ積み、commit の 1 回で適用する。バッチの外ではその場で 1 件の
//! 計画を作って適用する。
//!
//! 書き換える系の操作（改名・削除・複製）は常にその場で 1 回適用する——`apply` は呼び出し時点の
//! 書庫を読み直すので、バッチの途中に挟まっても仮置きした追加とは干渉しない。

use super::ArchiveFileSystem;
use crate::domain::archive_provider::{
    ArchiveAddSource, ArchiveAddition, ArchiveEditPlan, ArchiveProvider, is_archive_extension,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, FileTimestamps, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::{FileItem, FileType};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::SystemTime;

/// 書き込みバッチの状態。書き込み手段（[`StagedWriter`]）が FS から独立に生きるので `Arc` で共有する。
///
/// バッチは**スレッドごと**に持つ。同じ `ArchiveFileSystem` の `Arc` を別ジョブ（別スレッド）が
/// 並走して使うので（編集の書き戻しは Concurrent レーン、コピーは Exclusive レーン）、FS 単位だと
/// 他のジョブの書き込みを自分のバッチへ取り込み、そのジョブの commit が失敗したときに黙って消える。
#[derive(Default)]
pub(super) struct WriteState {
    batches: Mutex<HashMap<ThreadId, Batch>>,
    /// 最後に払い出したバッチの世代（スレッドをまたいで一意）。
    generation: AtomicU64,
}

#[derive(Default)]
struct Batch {
    /// `begin_write_batch` の入れ子の深さ。0 ならバッチの外。
    depth: u32,
    /// 何番目のバッチか（writer が「開いたときのバッチ」がまだ生きているかを見る）。
    generation: u64,
    plan: ArchiveEditPlan,
    /// バッチ中に書いた中身の仮置き先。commit か失敗で捨てる。
    staging: Option<tempfile::TempDir>,
}

impl WriteState {
    fn lock(&self) -> MutexGuard<'_, HashMap<ThreadId, Batch>> {
        self.batches.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 呼んだスレッドの、生きている（`depth > 0`）バッチに対して `f` を実行する。無ければ `None`。
    fn with_current<R>(&self, f: impl FnOnce(&mut Batch) -> R) -> Option<R> {
        let mut map = self.lock();
        map.get_mut(&std::thread::current().id())
            .filter(|b| b.depth > 0)
            .map(f)
    }

    /// 呼んだスレッドのバッチから見た `key` の姿。
    fn staged(&self, key: &str) -> Option<Staged> {
        self.with_current(|b| b.staged(key)).flatten()
    }
}

/// 書庫内パスを照合用の形へ直す——`'\\'` を `'/'` にし、先頭と末尾の `'/'` を落とす。
/// `join_child("", name)` は `"/name"` を作るので、これを通さないと衝突検出が素通りする。
/// ルートは空文字列になる。
pub(super) fn normalize(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// 空（ルート）を対象にした書き込みを断る。
fn non_root(key: String) -> Result<String, AppError> {
    if key.is_empty() {
        Err(AppError::InvalidPath(ErrorDetail::key(
            "error-detail-no-folder-name",
        )))
    } else {
        Ok(key)
    }
}

fn child_key(parent: &str, name: &str) -> String {
    let name = name.trim_matches(['/', '\\']);
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_key(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn leaf(key: &str) -> &str {
    key.rsplit_once('/').map_or(key, |(_, name)| name)
}

/// バッチ中に仮置きされた追加から見た、あるパスの姿。
enum Staged {
    File {
        size: u64,
        modified: Option<SystemTime>,
    },
    Directory,
}

impl Batch {
    /// `key` そのもの、またはその配下が追加されていれば姿を返す。
    fn staged(&self, key: &str) -> Option<Staged> {
        if key.is_empty() {
            return None;
        }
        let prefix = format!("{key}/");
        let mut as_dir = false;
        for add in self.plan.additions.iter().rev() {
            if add.path == key {
                return Some(match &add.source {
                    ArchiveAddSource::Directory => Staged::Directory,
                    ArchiveAddSource::Empty => Staged::File {
                        size: 0,
                        modified: Some(add.modified.unwrap_or_else(SystemTime::now)),
                    },
                    ArchiveAddSource::File(temp) => Staged::File {
                        size: std::fs::metadata(temp).map(|m| m.len()).unwrap_or(0),
                        modified: Some(add.modified.unwrap_or_else(SystemTime::now)),
                    },
                });
            }
            if add.path.starts_with(&prefix) {
                as_dir = true;
            }
        }
        as_dir.then_some(Staged::Directory)
    }
}

impl ArchiveFileSystem {
    fn editor(&self) -> Result<&dyn crate::domain::archive_provider::ArchiveEditor, AppError> {
        self.provider.editor().ok_or(AppError::Unsupported)
    }

    /// 1 回の書き換えとして `plan` を適用する。
    fn apply_now(
        &self,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.editor()?.apply(&self.archive_path, plan, cancel)
    }

    /// 在るか。バッチ中は仮置きした追加を先に見て、無ければ provider に委譲する。
    fn exists_key(&self, key: &str) -> Result<bool, AppError> {
        if self.writes.staged(key).is_some() {
            return Ok(true);
        }
        self.provider
            .exists(&self.archive_path, Path::new(key), None)
    }

    /// `key` の種類（`Some(true)` = フォルダー）。無ければ `None`。仮置き → provider の順に見る。
    fn kind_of(&self, key: &str) -> Result<Option<bool>, AppError> {
        if key.is_empty() {
            return Ok(Some(true));
        }
        match self.writes.staged(key) {
            Some(Staged::Directory) => return Ok(Some(true)),
            Some(Staged::File { .. }) => return Ok(Some(false)),
            None => {}
        }
        if !self
            .provider
            .exists(&self.archive_path, Path::new(key), None)?
        {
            return Ok(None);
        }
        let item = self.get_item_impl(Path::new(key))?;
        Ok(Some(matches!(item.file_type, FileType::Directory)))
    }

    /// 祖先のどれかが既存または仮置きのファイルなら `AlreadyExists`。浅い順に見て、
    /// 無いと分かった時点で打ち切る（それより深くは在り得ない）。
    fn refuse_file_ancestor(&self, key: &str) -> Result<(), AppError> {
        let mut end = 0;
        while let Some(i) = key[end..].find('/') {
            let anc = &key[..end + i];
            match self.kind_of(anc)? {
                None => return Ok(()),
                Some(false) => return Err(AppError::AlreadyExists(anc.to_string())),
                Some(true) => {}
            }
            end += i + 1;
        }
        Ok(())
    }
}

// ─── FileSystem 側から呼ばれる、書き込み状態を見る読み取り ─────────────────

impl ArchiveFileSystem {
    pub(super) fn try_exists_impl(&self, path: &Path) -> Result<bool, AppError> {
        self.exists_key(&normalize(path))
    }

    pub(super) fn get_item_impl(&self, path: &Path) -> Result<FileItem, AppError> {
        let key = normalize(path);
        let name = leaf(&key).to_string();
        let out_path = PathBuf::from(&key);
        let staged = self.writes.staged(&key);
        match staged {
            Some(Staged::Directory) => {
                return Ok(FileItem::new(
                    name,
                    out_path,
                    FileType::Directory,
                    0,
                    Some(SystemTime::now()),
                    0,
                ));
            }
            Some(Staged::File { size, modified }) => {
                let file_type = if is_archive_extension(&name) {
                    FileType::Archive
                } else {
                    FileType::File
                };
                return Ok(FileItem::new(name, out_path, file_type, size, modified, 0));
            }
            None => {}
        }

        // 親ディレクトリを列挙し、名前一致するエントリの is_dir を権威として用いる（`get_item` の doc）。
        let entries =
            self.provider
                .list_directory(&self.archive_path, Path::new(parent_key(&key)), None)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == name)
            .ok_or_else(|| {
                AppError::ArchiveError(
                    format!("Path not found in archive: {}", path.display()).into(),
                )
            })?;

        let file_type = if entry.is_dir {
            FileType::Directory
        } else if is_archive_extension(&name) {
            FileType::Archive
        } else {
            FileType::File
        };
        Ok(FileItem::new(
            name,
            out_path,
            file_type,
            entry.size,
            entry.last_modified,
            0,
        ))
    }
}

// ─── 書き込み手段 ──────────────────────────────────────────────────────────

/// 仮置き先へ書き、`flush` で書庫への追加として登録する（バッチ外ならその場で適用する）。
///
/// `flush` されずに drop された書き込みは**登録しない**（キャンセル・途中失敗の印）。
struct StagedWriter {
    state: Arc<WriteState>,
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    key: String,
    temp: PathBuf,
    file: File,
    /// バッチ外の書き込みが自分で持つ仮置き先。バッチ中は `None`（バッチの staging に置く）。
    _own_dir: Option<tempfile::TempDir>,
    /// 開いたスレッドと、そのときのバッチ（バッチ外なら `None`）。
    thread: ThreadId,
    generation: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
    registered: bool,
}

impl Write for StagedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()?;
        match self.generation {
            Some(generation) => {
                let mut map = self.state.lock();
                let batch = match map.get_mut(&self.thread) {
                    Some(b) if b.depth > 0 && b.generation == generation => b,
                    _ => {
                        return Err(io::Error::other(AppError::ArchiveError(ErrorDetail::key(
                            "error-detail-archive-write-batch-ended",
                        ))));
                    }
                };
                let add = ArchiveAddition {
                    path: self.key.clone(),
                    source: ArchiveAddSource::File(self.temp.clone()),
                    modified: None,
                };
                // 同じ path は後勝ち。
                batch.plan.additions.retain(|a| a.path != self.key);
                batch.plan.additions.push(add);
            }
            None => {
                let editor = self
                    .provider
                    .editor()
                    .ok_or_else(|| io::Error::other(AppError::Unsupported))?;
                let plan = ArchiveEditPlan {
                    additions: vec![ArchiveAddition {
                        path: self.key.clone(),
                        source: ArchiveAddSource::File(self.temp.clone()),
                        modified: None,
                    }],
                    ..ArchiveEditPlan::default()
                };
                editor
                    .apply(&self.archive_path, &plan, self.cancel.as_deref())
                    .map_err(io::Error::other)?;
            }
        }
        self.registered = true;
        Ok(())
    }
}

impl Drop for StagedWriter {
    fn drop(&mut self) {
        // 登録されなかった仮置きは消す（バッチの staging に置いたものは commit まで残るので）。
        if !self.registered {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

// ─── WritableFileSystem ────────────────────────────────────────────────────

impl WritableFileSystem for ArchiveFileSystem {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let key = non_root(child_key(&normalize(parent_path), name))?;
        if self.exists_key(&key)? {
            return Err(AppError::AlreadyExists(key));
        }
        self.refuse_file_ancestor(&key)?;
        self.add_or_apply(ArchiveAddition {
            path: key.clone(),
            source: ArchiveAddSource::Directory,
            modified: None,
        })?;
        Ok(PathBuf::from(key))
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let key = non_root(child_key(&normalize(parent_path), base_name))?;
        if self.exists_key(&key)? {
            return Err(AppError::AlreadyExists(key));
        }
        self.refuse_file_ancestor(&key)?;
        self.add_or_apply(ArchiveAddition {
            path: key.clone(),
            source: ArchiveAddSource::Empty,
            modified: None,
        })?;
        Ok(PathBuf::from(key))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let from = non_root(normalize(target))?;
        let to = non_root(child_key(parent_key(&from), new_name))?;
        let plan = ArchiveEditPlan {
            renames: vec![(from, to)],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let deletions = paths
            .iter()
            .map(|p| non_root(normalize(p)))
            .collect::<Result<Vec<_>, _>>()?;
        if deletions.is_empty() {
            return Ok(Vec::new());
        }
        let last = deletions.last().map(|k| leaf(k).to_string());
        let total = deletions.len();
        let plan = ArchiveEditPlan {
            deletions,
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, cancellation_token)?;
        if let Some(cb) = progress_callback {
            cb(ProgressInfo {
                total_items: total,
                processed_items: total,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: last.unwrap_or_default(),
                byte_scope: ByteProgressScope::Item,
            });
        }
        // 書庫内の削除は戻せない（ごみ箱が無い）。
        Ok(Vec::new())
    }

    /// 書庫内の削除は戻せない（SFTP と同じ扱い）。`delete_items_permanently` の既定実装が
    /// `delete_items` へ委譲する。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// 書庫内の転送は `cross_fs_copy_items` が受け持つ（`copy_items` は来ない）。
    fn supports_native_transfer(&self) -> bool {
        false
    }

    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let result = (|| {
            let from = non_root(normalize(src))?;
            let to = non_root(child_key(&normalize(dest_dir), new_name))?;
            let plan = ArchiveEditPlan {
                copies: vec![(from, to.clone())],
                ..ArchiveEditPlan::default()
            };
            self.apply_now(&plan, cancellation_token)?;
            Ok(to)
        })();
        match result {
            Ok(to) => (Some(PathBuf::from(to)), Ok(())),
            Err(e) => (None, Err(e)),
        }
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let Some(modified) = modified else {
            return Ok(());
        };
        let key = non_root(normalize(path))?;
        // バッチ中: 仮置きした追加なら日時を差し替える。そうでなければ書庫に在る path だけを積む
        // （無い path を commit まで持ち越すと、バッチ全体がそこで落ちる）。
        let amended = self.writes.with_current(|batch| {
            batch
                .plan
                .additions
                .iter_mut()
                .rev()
                .find(|a| a.path == key)
                .map(|add| add.modified = Some(modified))
                .is_some()
        });
        match amended {
            Some(true) => return Ok(()),
            Some(false) => {
                if !self.exists_key(&key)? {
                    return Err(AppError::PathNotFound(key));
                }
                let pushed = self
                    .writes
                    .with_current(|batch| batch.plan.retimes.push((key.clone(), modified)));
                if pushed.is_some() {
                    return Ok(());
                }
            }
            None => {}
        }
        let plan = ArchiveEditPlan {
            retimes: vec![(key, modified)],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 書庫のエントリが持つ日時は更新日時だけ（DOS 日時 / 拡張フィールド）。
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::ModifiedOnly
    }

    fn read_timestamps(&self, path: &Path) -> Result<FileTimestamps, AppError> {
        let item = self.get_item_impl(path)?;
        Ok(FileTimestamps {
            created: None,
            modified: item.last_modified,
            accessed: None,
        })
    }

    fn open_write(
        &self,
        path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let key = non_root(normalize(path))?;
        // 種類の食い違い（フォルダーの上へファイル、ファイルの下へ書く）は書き始める前に断る。
        // バッチの commit まで持ち越すと、他の項目ごと落ちる。
        if self.kind_of(&key)? == Some(true) {
            return Err(AppError::AlreadyExists(key));
        }
        self.refuse_file_ancestor(&key)?;
        // 仮置き先の決定とバッチの世代の取得は 1 回のロックで行う（呼んだスレッドのバッチだけを見る）。
        let in_batch = self.writes.with_current(|batch| {
            batch
                .staging
                .as_ref()
                .map(|staging| (staging.path().to_path_buf(), batch.generation))
        });
        let (dir, own_dir, generation) = match in_batch.flatten() {
            Some((dir, generation)) => (dir, None, Some(generation)),
            None => {
                let own = tempfile::TempDir::new().map_err(AppError::Io)?;
                (own.path().to_path_buf(), Some(own), None)
            }
        };
        // バッチ中は同じ staging に複数の writer が並ぶので、名前は一意にする。
        let (file, temp) = {
            let named = tempfile::Builder::new()
                .prefix("entry")
                .tempfile_in(&dir)
                .map_err(AppError::Io)?;
            let (file, temp_path) = named.keep().map_err(|e| AppError::Io(e.error))?;
            (file, temp_path)
        };
        Ok(Box::new(StagedWriter {
            state: self.writes.clone(),
            archive_path: self.archive_path.clone(),
            provider: self.provider.clone(),
            key,
            temp,
            file,
            _own_dir: own_dir,
            thread: std::thread::current().id(),
            generation,
            cancel: cancellation_token,
            registered: false,
        }))
    }

    /// バッチを始める（呼んだスレッドのバッチ）。最外では書庫が書き換えてよいものかを先に確かめる
    /// （断る書庫は何も始めずに `Err`）。
    fn begin_write_batch(&self) -> Result<(), AppError> {
        let thread = std::thread::current().id();
        let outermost = self
            .writes
            .lock()
            .get(&thread)
            .is_none_or(|batch| batch.depth == 0);
        // 確認と仮置き先の作成はロックの外で行う（このスレッドのバッチは他のスレッドが触らない）。
        let fresh = if outermost {
            self.editor()?.check_editable(&self.archive_path)?;
            Some(tempfile::TempDir::new().map_err(AppError::Io)?)
        } else {
            None
        };
        let mut map = self.writes.lock();
        let batch = map.entry(thread).or_default();
        if let Some(staging) = fresh {
            batch.staging = Some(staging);
            batch.plan = ArchiveEditPlan::default();
            batch.generation = self.writes.generation.fetch_add(1, Ordering::Relaxed) + 1;
        }
        batch.depth += 1;
        Ok(())
    }

    /// 最外の commit で、積んだ計画を 1 回の書き換えとして適用する。結果に関わらず仮置きは捨てる
    /// ——`Err` なら 1 件も確定していない（契約）。
    fn commit_write_batch(&self) -> Result<(), AppError> {
        let (plan, _staging) = {
            let mut map = self.writes.lock();
            let thread = std::thread::current().id();
            let Some(batch) = map.get_mut(&thread) else {
                return Ok(());
            };
            if batch.depth == 0 {
                return Ok(());
            }
            batch.depth -= 1;
            if batch.depth > 0 {
                return Ok(());
            }
            // 終わったスレッドの項目は取り除く（増え続けない）。
            let batch = map.remove(&thread).unwrap_or_default();
            (batch.plan, batch.staging)
        };
        // `_staging` は適用が終わるまで生かし、関数の終わりで消える。
        let plan_is_empty = plan.deletions.is_empty()
            && plan.renames.is_empty()
            && plan.copies.is_empty()
            && plan.retimes.is_empty()
            && plan.additions.is_empty();
        if plan_is_empty {
            return Ok(());
        }
        self.apply_now(&plan, None)
    }
}

impl ArchiveFileSystem {
    /// バッチ中なら計画へ積み、バッチ外ならその場で 1 件の計画として適用する。
    fn add_or_apply(&self, addition: ArchiveAddition) -> Result<(), AppError> {
        // 呼んだスレッドのバッチだけを見る。無ければバッチの外（その場で適用）。
        let addition = match self.writes.with_current(|batch| {
            batch.plan.additions.retain(|a| a.path != addition.path);
            batch.plan.additions.push(addition.clone());
        }) {
            Some(()) => return Ok(()),
            None => addition,
        };
        let plan = ArchiveEditPlan {
            additions: vec![addition],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }
}

#[cfg(test)]
mod tests;
