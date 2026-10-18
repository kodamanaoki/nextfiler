//! チェックサムファイルの作成ジョブと一括検証ジョブ（#1391）。
//!
//! 書式化・解析・ハッシュ計算そのものは [`crate::application::checksum_file`] と
//! [`crate::application::file_hash`] が担う。ここはジョブの器——FS の読み書き・名前の解決・
//! 進捗とキャンセル・失敗時の後始末——に徹する。
//!
//! # 名前からパスを組み立てない
//!
//! Google Drive のように「パス ≠ 名前」の FS では、`{dir}/{name}` は有効なパスにならない。
//! 検証はチェックサムに書かれた名前を、基準フォルダーから**1 セグメントずつ一覧の名前キー
//! 照合**で降りて実体のパスへ解決する（`join_child` で合成しない）。
//!
//! # リンクを辿らない
//!
//! 絶対パスと `..` の行は字面で断る（`split_relative_entry`）が、字面が素直でも途中や末尾が
//! リンク（ジャンクション・シンボリックリンク等）なら基準のフォルダーの外を指しうる。
//! 解決の途中・末尾とも、リンクに当たったら辿らずに「場所を解決できません」とする（#2634）。
//! 判定は `DirEntry::is_link`（重複除去など中身を透過的に読める reparse は実体として読む）。
//!
//! # 作成は排他的な新規作成を保証できる FS だけ
//!
//! 作成は `WritableFileSystem::supports_exclusive_create` が真の FS（既存を変えずに作れる
//! FS——ローカル・SFTP・WebDAV・S3・OneDrive / SharePoint・Box・Dropbox・Google Drive・Seafile。
//! FTP は不可）に限る。
//! 出力は書く直前に `create_file` で確保し、確保できたものだけを自分の物として後始末する——
//! これは既存を拒否する `create_file` でしか成り立たない。

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane};
use crate::application::checksum_file::{
    ChecksumCreateMode, ChecksumCreateOutcome, ChecksumFormat, ChecksumSourceProblem,
    ChecksumSourceReport, ChecksumVerdict, ChecksumVerifyOutcome, ChecksumVerifyRow, EntryPath,
    MAX_CHECKSUM_FILE_BYTES, decode_checksum_bytes, format_document, parse_checksum_text,
    per_file_output_name, split_relative_entry,
};
use crate::application::file_hash::{HashAlgorithm, HashOutcome, HashTarget, hash_stream};
use crate::application::file_split::{DirEntry, cleanup, index_directory, writable};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::domain::fs_boundary_path::is_plain_child_name;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// チェックサムファイルを作るジョブ。
///
/// 手順は「出力名の空きを全部確かめる → 全ファイルを読んで計算する → 書く」。**どれかが
/// 失敗したら何も残さない**: 出力名が 1 つでも埋まっていれば 1 バイトも書かず・計算もせずに
/// `AlreadyExists`、読めない入力が 1 つでもあれば何も書かずにそのエラー、書き出しの途中で
/// 失敗・キャンセルしたら自分が作った分を消す。部分的なチェックサムファイルは「全部検証した
/// つもりで一部しか見ていない」成果物になるため。
pub struct CreateChecksumJob {
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// 出力先フォルダー（FS 境界パス）。
    pub dest_dir: PathBuf,
    pub format: ChecksumFormat,
    pub mode: ChecksumCreateMode,
    /// 成功したときだけ書かれる。
    pub outcome: Arc<Mutex<Option<ChecksumCreateOutcome>>>,
}

impl CreateChecksumJob {
    /// 出力ファイル名を決める。`Combined` は 1 つ、`PerFile` は入力ごと（入力と同じ順）。
    fn output_names(&self) -> Result<Vec<String>, AppError> {
        let names: Vec<String> = match &self.mode {
            ChecksumCreateMode::Combined { name } => vec![name.clone()],
            ChecksumCreateMode::PerFile => self
                .items
                .iter()
                .map(|i| per_file_output_name(self.format, &i.name))
                .collect(),
        };
        // 出力名は**出力先直下の 1 セグメント**でなければならない（`..\x` や絶対パスは
        // 出力先の外を指す）。
        if let Some(bad) = names.iter().find(|n| !is_plain_child_name(n)) {
            return Err(AppError::InvalidFileName(bad.clone()));
        }
        Ok(names)
    }

    /// 出力名どうし・出力先の既存項目との衝突を、**書き始める前に**まとめて確かめる。
    fn ensure_names_free(&self, names: &[String]) -> Result<(), AppError> {
        let equivalence = self.fs.name_equivalence();
        let mut seen: HashSet<String> = HashSet::new();
        for name in names {
            if !seen.insert(equivalence.name_key(name)) {
                return Err(AppError::AlreadyExists(name.clone()));
            }
        }
        let existing = index_directory(self.fs.as_ref(), &self.dest_dir)?;
        for name in names {
            if existing.contains_key(&equivalence.name_key(name)) {
                return Err(AppError::AlreadyExists(name.clone()));
            }
        }
        Ok(())
    }

    /// 選んだ形式で表せない名前（[`Unrepresentable`](crate::application::checksum_file::Unrepresentable)）
    /// の入力があれば、書く前に断る。
    ///
    /// `/` はどの形式にもエスケープが無く、検証で区切りとして割られて自分で作ったファイルを
    /// 「見つかりません」にする（全形式）。以下は SFV だけ。
    /// `;` 始まりの行はコメントとして読み飛ばされて**黙って抜け落ちる**——作成も検証も成功し、
    /// 利用者は全部確かめたと思う（ジョブの doc が避けると書いた「一部しか見ていない成果物」）。
    /// `\`・改行・末尾の空白は、自分で作ったファイルを自分で検証できなくする（「見つかりません」）。
    /// `;` 始まり・`\`・改行・末尾の空白は、GNU / BSD 形式なら行頭が 16 進で `\` と改行もエスケープ
    /// できるので起きない（`/` は GNU / BSD でも起きる）。
    ///
    /// 出力名の検査（`output_names`）より先に呼ぶ。ファイルごとに作るとき、出力名
    /// `a/b.txt.sha256` で先に落ちると、まとめるときと違って入力名でなく出力名を報告する。
    fn ensure_names_representable(&self) -> Result<(), AppError> {
        // 入口（`ChecksumController::open_create`）が理由を添えて先に断るので、ここは最後の砦。
        match crate::application::checksum_file::unrepresentable_name(
            self.format,
            self.items.iter().map(|i| i.name.as_str()),
        ) {
            Some((name, _)) => Err(AppError::InvalidFileName(name.to_string())),
            None => Ok(()),
        }
    }

    /// 全入力を読んで `(表示名, 16 進)` を入力順に返す。1 件でも失敗したらそのエラー。
    ///
    /// `processed` は計算し終えた件数（進捗の分子。`FileHashJob` と同じ形）。
    fn hash_all(
        &self,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        processed: &AtomicUsize,
    ) -> Result<Vec<(String, String)>, AppError> {
        let algorithm = self.format.algorithm();
        let mut done_bytes = 0u64;
        let mut entries = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            report(done_bytes, &item.name);
            let outcome = self
                .fs
                .open_read(&item.path)
                .and_then(|mut reader| {
                    hash_stream(
                        reader.as_mut(),
                        &[algorithm],
                        None,
                        Some(ctx.cancellation_token),
                        &|n| report(done_bytes + n, &item.name),
                    )
                })
                .inspect_err(|e| {
                    if !matches!(e, AppError::OperationCancelled) {
                        log::warn!("チェックサムの計算に失敗: {}: {e}", item.path.display());
                    }
                })?;
            let hex = outcome
                .get(algorithm)
                .ok_or(AppError::Unsupported)?
                .to_string();
            done_bytes += outcome.bytes_hashed;
            entries.push((item.name.clone(), hex));
            processed.fetch_add(1, Ordering::Relaxed);
        }
        Ok(entries)
    }
}

impl FileJob for CreateChecksumJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_CHECKSUM
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let w_fs = writable(self.fs.as_ref())?;
        // 排他的に作れない FS では始めない（UI も入口で断るが、ジョブ単体でも守る）。下の
        // 「`create_file` で確保したものだけを自分の物とする」はこれが前提で、宣言の無い FS の
        // `create_file` は確認後に現れた他者のファイルを空にして成功を返しうる。
        if !w_fs.supports_exclusive_create() {
            return Err(AppError::Unsupported);
        }
        self.ensure_names_representable()?;
        let names = self.output_names()?;
        self.ensure_names_free(&names)?;

        let total_bytes: u64 = self.items.iter().map(|i| i.size).sum();
        let total_items = self.items.len();
        let outer = ctx.progress;
        let processed = AtomicUsize::new(0);
        let report = |bytes: u64, name: &str| {
            outer(ProgressInfo {
                total_items,
                processed_items: processed.load(Ordering::Relaxed),
                total_bytes,
                // 一覧のサイズは古いことがある。分子が総量を超えるとバーが壊れる。
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let entries = self.hash_all(ctx, &report, &processed)?;

        // 本文を出力名ごとに組む。Combined は選択順の全行、PerFile は各 1 行。
        let documents: Vec<(String, String)> = match &self.mode {
            ChecksumCreateMode::Combined { name } => {
                vec![(name.clone(), format_document(self.format, &entries))]
            }
            ChecksumCreateMode::PerFile => names
                .into_iter()
                .zip(entries)
                .map(|(name, entry)| (name, format_document(self.format, &[entry])))
                .collect(),
        };

        let mut written: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            for (name, body) in &documents {
                if ctx.cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                // **書く前に `create_file` で実体を確保する**（FS を問わず）。空きの確認
                // （`ensure_names_free`）は全件のハッシュ計算より前なので、大きいファイルを読んで
                // いる間に別プロセスや同期クライアントが同名を作りうる。パスを組んで `open_write`
                // するだけだと、ローカルの `File::create` がそれを黙って切り詰め、失敗時には
                // `cleanup` が他人のファイルを恒久削除する。ここへ来る FS は排他的な新規作成を
                // 宣言しているので（冒頭の `supports_exclusive_create`）、同名があれば
                // `AlreadyExists` になって何も触らずに止まる（Google Drive は同名の別 id を作る
                // ので既存には触れず、後始末も返した id だけを消す）。
                let target = w_fs.create_file(&self.dest_dir, name, None)?;
                // 積むのは**このジョブが作った実体だけ**。`open_write` が失敗してもこれは自分の物。
                written.push(target.clone());
                let mut writer = w_fs.open_write(&target, Some(body.len() as u64), None, None)?;
                writer.write_all(body.as_bytes()).map_err(AppError::Io)?;
                // クラウド FS では `flush` の完了がアップロードの完了。
                writer.flush().map_err(AppError::from_io)?;
                drop(writer);
                report(total_bytes, name);
            }
            Ok(())
        })();

        match result {
            Ok(()) => {
                *self.outcome.lock().unwrap() = Some(ChecksumCreateOutcome { written });
                Ok(())
            }
            Err(e) => {
                cleanup(w_fs, &written);
                Err(e)
            }
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 作る成果物＝チェックサムファイル。名前が決まらない（不正な出力名）ときは空で宣言する。
        let names = self.output_names().unwrap_or_default();
        let items = names.iter().map(|name| {
            let path = crate::domain::fs_boundary_path::join_child(&self.dest_dir, name);
            SubjectItem::of(name.clone(), &path)
        });
        Some(OperationSubjects::new(items, Some(&self.dest_dir)))
    }
}

/// チェックサムファイルを読んで、同じフォルダー以下のファイルを一括で検証するジョブ。
///
/// 読み取りしかしないので `Concurrent` レーン。**キャンセル以外で `Err` を返さない**——
/// 開けないチェックサムファイル・読めないファイルは結果の行／報告に畳み、他の結果を捨てない。
pub struct VerifyChecksumJob {
    /// 選んだチェックサムファイル（選択順）。全部 `base_dir` 直下にある。
    pub sources: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// ペインの現在地（FS 境界パス）。チェックサム中の相対パスの基準。
    pub base_dir: PathBuf,
    /// BOM も UTF-8 の妥当性も無い本文を読むときの文字コード。投入する側（UI）がシステムの
    /// ANSI コードページから決めて渡す（application 層は `GetACP` を引かない）。
    pub ansi: crate::application::preview::TextEncoding,
    pub outcome: Arc<Mutex<ChecksumVerifyOutcome>>,
}

/// 名前の解決結果。
enum Resolution {
    /// `name` は一覧の表示名（進捗に出す。id 系 FS ではパスの末尾が id になるため）。
    Found {
        path: PathBuf,
        size: u64,
        name: String,
    },
    Missing,
    Ambiguous,
    /// 途中か末尾がリンク。辿ると基準のフォルダーの外へ出うる。
    Link,
    Unreadable(String),
}

/// 行の途中経過。ハッシュを待つ行は、全 source の解決が済んでから埋める。
enum Slot {
    Done(ChecksumVerdict),
    Hash { path: PathBuf, expected: String },
}

struct PendingRow {
    source_name: String,
    line_no: usize,
    raw_path: String,
    algorithm: HashAlgorithm,
    slot: Slot,
}

/// 名前キーが一致した候補から、照合する 1 件を選ぶ。決められなければ `None`。
///
/// - 書かれた名前と**完全に同じ**候補がちょうど 1 件 → それ（大文字小文字違いの兄弟がいても）。
/// - 完全一致が無く、候補がちょうど 1 件 → それ（大文字小文字だけ違う書き方）。
/// - それ以外（完全一致が 2 件以上——Google Drive の同名——、または完全一致が無く候補が複数）
///   → 決められない。先頭を取ると無関係な実体で一致・不一致を言う（`file_split::join_files` が
///   同名の連番を曖昧として止めるのと同じ判断）。
fn pick_candidate<'a>(candidates: &'a [DirEntry], segment: &str) -> Option<&'a DirEntry> {
    let mut exact = candidates.iter().filter(|c| c.name == segment);
    match (exact.next(), exact.next()) {
        (Some(only), None) => Some(only),
        (Some(_), Some(_)) => None,
        (None, _) => match candidates {
            [only] => Some(only),
            _ => None,
        },
    }
}

/// ディレクトリのパスごとの一覧（1 回だけ取る）。失敗は文言で持つ。
type ListingCache = HashMap<PathBuf, Result<HashMap<String, Vec<DirEntry>>, String>>;

/// チェックサムファイルの中身を最大 `limit` バイト読む。`Ok(Err(..))` はそのファイルの問題、
/// 外側の `Err` はキャンセル（ジョブ全体の中断）。
fn read_checksum_source(
    fs: &dyn FileSystem,
    path: &Path,
    limit: u64,
) -> Result<Result<Vec<u8>, ChecksumSourceProblem>, AppError> {
    let mut reader = match fs.open_read(path) {
        Ok(r) => r,
        Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
        Err(e) => return Ok(Err(ChecksumSourceProblem::ReadFailed(e.to_string()))),
    };
    let mut bytes = Vec::new();
    // 上限 +1 バイトまで読み、超えたかを見分ける。
    if let Err(e) = reader.by_ref().take(limit + 1).read_to_end(&mut bytes) {
        return Ok(Err(ChecksumSourceProblem::ReadFailed(e.to_string())));
    }
    if bytes.len() as u64 > limit {
        return Ok(Err(ChecksumSourceProblem::TooLarge));
    }
    Ok(Ok(bytes))
}

impl VerifyChecksumJob {
    /// `dir` の一覧を（無ければ取って）返す。
    fn listing<'a>(
        &self,
        cache: &'a mut ListingCache,
        dir: &Path,
    ) -> &'a Result<HashMap<String, Vec<DirEntry>>, String> {
        cache
            .entry(dir.to_path_buf())
            .or_insert_with(|| index_directory(self.fs.as_ref(), dir).map_err(|e| e.to_string()))
    }

    /// 相対パスのセグメントを、基準フォルダーから一覧の名前キー照合で 1 つずつ降りて解決する。
    fn resolve(&self, cache: &mut ListingCache, segments: &[String]) -> Resolution {
        let equivalence = self.fs.name_equivalence();
        let mut dir = self.base_dir.clone();
        for (i, segment) in segments.iter().enumerate() {
            let index = match self.listing(cache, &dir) {
                Ok(index) => index,
                Err(message) => return Resolution::Unreadable(message.clone()),
            };
            let Some(candidates) = index.get(&equivalence.name_key(segment)) else {
                return Resolution::Missing;
            };
            let Some(entry) = pick_candidate(candidates, segment) else {
                return Resolution::Ambiguous;
            };
            if entry.is_link {
                return Resolution::Link;
            }
            let last = i + 1 == segments.len();
            match (last, entry.is_file) {
                (true, true) => {
                    return Resolution::Found {
                        path: entry.path.clone(),
                        size: entry.size,
                        name: entry.name.clone(),
                    };
                }
                // 最後がフォルダー、途中がファイル。
                (true, false) | (false, true) => return Resolution::Missing,
                (false, false) => dir = entry.path.clone(),
            }
        }
        Resolution::Missing
    }

    /// 1 つのチェックサムファイルを読み、行ごとに解決する。
    fn resolve_source(
        &self,
        source: &HashTarget,
        cache: &mut ListingCache,
        ctx: &JobContext,
        rows: &mut Vec<PendingRow>,
        sizes: &mut HashMap<PathBuf, (u64, String)>,
    ) -> Result<ChecksumSourceReport, AppError> {
        let mut report = ChecksumSourceReport {
            source_name: source.name.clone(),
            entries: 0,
            unreadable_lines: 0,
            problem: None,
        };
        let bytes =
            match read_checksum_source(self.fs.as_ref(), &source.path, MAX_CHECKSUM_FILE_BYTES)? {
                Ok(bytes) => bytes,
                Err(problem) => {
                    if let ChecksumSourceProblem::ReadFailed(message) = &problem {
                        log::warn!(
                            "チェックサムファイルを読めない: {}: {message}",
                            source.path.display()
                        );
                    }
                    report.problem = Some(problem);
                    return Ok(report);
                }
            };

        let text = decode_checksum_bytes(&bytes, self.ansi);
        let sfv = Path::new(&source.name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sfv"));
        let mut parsed = parse_checksum_text(&text, sfv);
        // 拡張子が `.sfv` でなくても、GNU / BSD として 1 行も読めず SFV としてなら読めるなら
        // SFV とみなす。作成ダイアログの名前欄は自由入力で、SFV を `checksums.txt` の名前で
        // 書き出せる——自分で作ったファイルが読めないことになる（逆向きは試さない: `.sfv` の
        // 中身が GNU 形式なら、拡張子の付け間違いではなく別物）。
        if !sfv && parsed.entries.is_empty() {
            let as_sfv = parse_checksum_text(&text, true);
            if !as_sfv.entries.is_empty() {
                parsed = as_sfv;
            }
        }
        report.entries = parsed.entries.len();
        report.unreadable_lines = parsed.unreadable_lines;
        if parsed.entries.is_empty() {
            report.problem = Some(ChecksumSourceProblem::NoEntries);
            return Ok(report);
        }

        for entry in parsed.entries {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let slot = match split_relative_entry(&entry.raw_path, entry.backslash_in_name) {
                EntryPath::Unresolvable => Slot::Done(ChecksumVerdict::Unresolvable),
                EntryPath::Relative(segments) => match self.resolve(cache, &segments) {
                    Resolution::Found { path, size, name } => {
                        sizes.entry(path.clone()).or_insert((size, name));
                        Slot::Hash {
                            path,
                            expected: entry.expected_hex,
                        }
                    }
                    Resolution::Missing => Slot::Done(ChecksumVerdict::Missing),
                    Resolution::Ambiguous => Slot::Done(ChecksumVerdict::Ambiguous),
                    Resolution::Link => Slot::Done(ChecksumVerdict::Unresolvable),
                    Resolution::Unreadable(message) => {
                        Slot::Done(ChecksumVerdict::Unreadable(message))
                    }
                },
            };
            rows.push(PendingRow {
                source_name: source.name.clone(),
                line_no: entry.line_no,
                raw_path: entry.raw_path,
                algorithm: entry.algorithm,
                slot,
            });
        }
        Ok(report)
    }
}

impl FileJob for VerifyChecksumJob {
    fn op_type(&self) -> usize {
        file_op::VERIFY_CHECKSUMS
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 1. 全 source を読んで解決する。
        let mut cache = ListingCache::new();
        let mut pending: Vec<PendingRow> = Vec::new();
        let mut sizes: HashMap<PathBuf, (u64, String)> = HashMap::new();
        let mut reports = Vec::with_capacity(self.sources.len());
        for source in &self.sources {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            reports.push(self.resolve_source(source, &mut cache, ctx, &mut pending, &mut sizes)?);
        }

        // 2. 解決できたファイルを**パスごとに 1 回だけ**読む。要るアルゴリズムは束ねて 1 パスで。
        let mut order: Vec<PathBuf> = Vec::new();
        let mut needed: HashMap<PathBuf, Vec<HashAlgorithm>> = HashMap::new();
        for row in &pending {
            if let Slot::Hash { path, .. } = &row.slot {
                let algorithms = needed.entry(path.clone()).or_insert_with(|| {
                    order.push(path.clone());
                    Vec::new()
                });
                if !algorithms.contains(&row.algorithm) {
                    algorithms.push(row.algorithm);
                }
            }
        }

        let total_bytes: u64 = order.iter().map(|p| sizes[p].0).sum();
        let total_items = order.len();
        let outer = ctx.progress;
        let report = |bytes: u64, name: &str, done_items: usize| {
            outer(ProgressInfo {
                total_items,
                processed_items: done_items,
                total_bytes,
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let mut hashed: HashMap<PathBuf, Result<HashOutcome, String>> = HashMap::new();
        let mut done_bytes = 0u64;
        for (index, path) in order.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let name = sizes[path].1.as_str();
            report(done_bytes, name, index);
            let result = self.fs.open_read(path).and_then(|mut reader| {
                hash_stream(
                    reader.as_mut(),
                    &needed[path],
                    None,
                    Some(ctx.cancellation_token),
                    &|n| report(done_bytes + n, name, index),
                )
            });
            match result {
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    log::warn!("チェックサムの検証で読めない: {}: {e}", path.display());
                    hashed.insert(path.clone(), Err(e.to_string()));
                }
                Ok(outcome) => {
                    done_bytes += sizes[path].0;
                    hashed.insert(path.clone(), Ok(outcome));
                }
            }
        }
        report(total_bytes, "", total_items);

        // 3. 行を source 順・行番号順のまま確定する。
        let rows = pending
            .into_iter()
            .map(|row| {
                let verdict = match row.slot {
                    Slot::Done(verdict) => verdict,
                    Slot::Hash { path, expected } => match &hashed[&path] {
                        Err(message) => ChecksumVerdict::Unreadable(message.clone()),
                        Ok(outcome) => match outcome.get(row.algorithm) {
                            Some(actual) if actual == expected => ChecksumVerdict::Match,
                            Some(_) => ChecksumVerdict::Mismatch,
                            None => ChecksumVerdict::Unreadable(String::new()),
                        },
                    },
                };
                ChecksumVerifyRow {
                    source_name: row.source_name,
                    line_no: row.line_no,
                    raw_path: row.raw_path,
                    algorithm: row.algorithm,
                    verdict,
                }
            })
            .collect();
        *self.outcome.lock().unwrap() = ChecksumVerifyOutcome {
            rows,
            sources: reports,
        };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}
