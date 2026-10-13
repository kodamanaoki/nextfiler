use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use sevenz_rust2::{ArchiveReader, Password};
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Default)]
pub struct SevenZArchiveProvider {
    /// 暗号化書庫の鍵の預かり所（#1397）。展開ジョブへ配るのと**同じ `Arc`**。
    ///
    /// **ここは尋ねない**（`ZipArchiveProvider::password` と同じ分担）。7z は ZIP と違い
    /// **ヘッダー自体を暗号化できる**ので、鍵が無いと一覧すら出せない書庫がある。その場合の
    /// プロンプトは、利用者が `archive://` を開こうとして失敗した合流点（UI スレッド）が出す。
    password: Arc<ArchivePassword>,
}

impl SevenZArchiveProvider {
    /// アプリで唯一の [`ArchivePassword`] を配る（#1397）。
    pub fn new(password: Arc<ArchivePassword>) -> Self {
        Self { password }
    }

    /// `archive_path` を開くための鍵。預かっていなければ空（＝暗号化されていない書庫用）。
    fn key(&self, archive_path: &Path) -> Password {
        self.password
            .password_for(archive_path)
            .map_or_else(Password::empty, |p| Password::new(&p))
    }
}

/// `sevenz-rust2` のエラーのうち、**鍵に関するものだけを型へ載せ替える**（#1397）。
///
/// 汎用の [`AppError::ArchiveError`] に混ぜると、`archive://` を開けなかった合流点が
/// 「鍵が要る」を見分けられず、プロンプトを出して開き直す経路が成立しない。
///
/// 7z は**ヘッダー自体を暗号化できる**（7-Zip の `-mhe=on`。`sevenz-rust2` の
/// `set_encrypt_header` は既定で有効）ため、鍵の要否は開いた時点で判明することも、中身を
/// 読み始めてから判明することもある。どちらの経路も同じ 2 つへ落とす。
///
/// **閲覧側（ここ）と展開側（`local_filesystem::archive`）が共有する。** 片方だけに置くと、
/// 同じ書庫で「一覧は鍵を要求するのに展開は破損と言う」ようにずれる。
pub(crate) fn password_error(error: sevenz_rust2::Error, archive_path: &Path) -> AppError {
    use sevenz_rust2::Error;

    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match error {
        Error::PasswordRequired => AppError::ArchivePasswordRequired(name),
        Error::MaybeBadPassword(_) => AppError::ArchivePasswordIncorrect(name),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

/// `sevenz-rust2` の失敗を、**読み口の記録を先に見てから**鍵・破損の分類へ回す（#2074 /
/// PR#2080 レビュー P2）。
///
/// `ArchiveReader::new`（ヘッダーの読み取り）も `for_each_entries`（callback 前のデコーダーの
/// 構築）も読み口を実際に読む。そこで読み口が再開を使い切ると、`sevenz-rust2` は鍵が非空なら
/// その I/O 失敗を `MaybeBadPassword` に包んで返すので、[`password_error`] だけを通すと
/// **環境側の失敗が「パスワードが違います」に化ける**。展開側の `drain_for_verification` と
/// 同じ規則——読み口が自分の失敗を記録していれば出所は環境側で、原因をそのまま返す。
///
/// **閲覧側（ここ）と展開側（`local_filesystem::archive`）が共有する**（#2082）。
/// [`password_error`] と同じ理由で、片方だけに置くと同じ書庫で分類がずれる。
pub(crate) fn sevenz_failure_or_io(
    source: &SourceFailure,
    error: sevenz_rust2::Error,
    classify: impl FnOnce(sevenz_rust2::Error) -> AppError,
) -> AppError {
    // 本体は形式非依存の [`failure_or_io`]（#2088）。
    failure_or_io(source, error, classify)
}

/// [`ArchiveSource`] を読み口にして `ArchiveReader` を開く。読み口の失敗の記録
/// （[`SourceFailure`]）も呼び出し元へ返す——`read_file` / `for_each_entries` の失敗を
/// [`sevenz_failure_or_io`] へ通すのに要る。
fn open_reader_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
    key: Password,
    archive_path: &Path,
) -> Result<(ArchiveReader<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let reader = ArchiveReader::new(source, key)
        .map_err(|e| sevenz_failure_or_io(&failure, e, |e| password_error(e, archive_path)))?;
    Ok((reader, failure))
}

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/")
}

impl SevenZArchiveProvider {
    /// `archive_path` を [`ArchiveSource`] 経由で開く。
    ///
    /// **閲覧側は鍵を尋ねない**（[`Self::key`] の doc を参照）。**読み口の記録は先に見る**
    /// （#2082）——一過性のネットワークエラーがヘッダー読み取り中に起きると、鍵が非空な限り
    /// `sevenz-rust2` はそれを `MaybeBadPassword` に包んで返す。
    fn open_reader<'a>(
        &self,
        archive_path: &Path,
        cancel: Option<&'a AtomicBool>,
    ) -> Result<(ArchiveReader<ArchiveSource<'a>>, SourceFailure), AppError> {
        let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
        open_reader_with(source, self.key(archive_path), archive_path)
    }
}

impl ArchiveProvider for SevenZArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["7z"]
    }

    /// `ArchivePassword` から鍵を引いて復号する（#2177）。
    fn accepts_password(&self) -> bool {
        true
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        let entries = reader
            .archive()
            .files
            .iter()
            .map(|e| {
                let path = normalize_path(e.name());
                let last_modified = if e.has_last_modified_date {
                    Some(SystemTime::from(e.last_modified_date()))
                } else {
                    None
                };
                ArchiveEntry {
                    name: path.clone(),
                    path,
                    is_dir: e.is_directory(),
                    size: e.size(),
                    compressed_size: e.compressed_size,
                    last_modified,
                }
            })
            .collect();

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_dir = target_dir.trim_end_matches('/').to_string();
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let raw_entries: Vec<(String, bool, u64, u64, Option<SystemTime>)> = reader
            .archive()
            .files
            .iter()
            .filter_map(|e| {
                let path = normalize_path(e.name());
                let path = path.trim_end_matches('/').to_string();
                if path.is_empty() {
                    return None;
                }
                if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                    return None;
                }
                let last_modified = if e.has_last_modified_date {
                    Some(SystemTime::from(e.last_modified_date()))
                } else {
                    None
                };
                Some((
                    path,
                    e.is_directory(),
                    e.size(),
                    e.compressed_size,
                    last_modified,
                ))
            })
            .collect();

        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_path, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_path[target_prefix.len()..];
                    if relative_path.is_empty() {
                        return None;
                    }

                    if let Some(idx) = relative_path.find('/') {
                        let entry_name = &relative_path[0..idx];
                        if entry_name.is_empty() {
                            None
                        } else {
                            Some(ArchiveEntry {
                                name: entry_name.to_string(),
                                path: format!("{}{}", target_prefix, entry_name),
                                is_dir: true,
                                size: 0,
                                compressed_size: 0,
                                last_modified: None,
                            })
                        }
                    } else {
                        Some(ArchiveEntry {
                            name: relative_path.to_string(),
                            path: full_path,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        if acc[pos].last_modified.is_none() && entry.last_modified.is_some() {
                            acc[pos].last_modified = entry.last_modified;
                        }
                    } else {
                        seen.insert(entry.name.clone(), acc.len());
                        acc.push(entry);
                    }
                    (seen, acc)
                },
            )
            .1;

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let path_str = normalize_path(&entry_path.to_string_lossy());
        let path_str = path_str.trim_end_matches('/').to_string();

        // **ルートは書庫を開かずに「在る」と答える**（gz / xz / zst / lz4 / cab / iso と同じ順序）。
        //
        // ルートが在るかどうかは書庫ファイルそのものの話で、**読めるかどうかは列挙の仕事**。
        // 子パスは鍵が要れば `Err(ArchivePasswordRequired)` として上がる（#2127）——ヘッダー
        // 暗号化 7z を開こうとしたときにプロンプトを出す経路（#1397）はここで成立する。
        if path_str.is_empty() {
            return Ok(true);
        }

        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        let dir_prefix = format!("{}/", path_str);

        Ok(reader.archive().files.iter().any(|e| {
            let name = normalize_path(e.name());
            let name_trimmed = name.trim_end_matches('/');
            name_trimmed == path_str || name.starts_with(&dir_prefix)
        }))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut reader, failure) = self.open_reader(archive_path, cancel)?;

        let path_str = normalize_path(&entry_path.to_string_lossy());
        let original_name = find_original_name(&reader, &path_str)?;

        reader.read_file(&original_name).map_err(|e| {
            sevenz_failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(e.to_string().into())
            })
        })
    }

    /// 要るエントリを含むブロックだけを復号し、対象の先頭 `limit` バイトを取る（#1091 / #2636）。
    ///
    /// `read_file()` は使えない。ヘッダー申告の `size` で `Vec::with_capacity` してから読むため
    /// 嘘のサイズで巨大な確保を起こせるうえ、ソリッドアーカイブでは**先行エントリを 1 件ずつ
    /// 丸ごとメモリへ**展開してから捨てる実装になっている。
    ///
    /// 実体は [`read_wanted_entries`]（1 件の要求）。`for_each_entries` は全ブロックを先頭から
    /// 復号するが、ここは**要るエントリのブロックだけ**を復号するので、要らない先行ブロックは
    /// 読まない（#2636）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let mut result: Option<Result<Vec<u8>, AppError>> = None;
        read_wanted_entries(
            archive_path,
            self.key(archive_path),
            &[entry_path],
            limit,
            cancel,
            &mut |_, r| result = Some(r),
        );
        result.unwrap_or_else(|| {
            Err(AppError::ArchiveError(
                "internal error: entry was not delivered".to_string().into(),
            ))
        })
    }

    /// 要るエントリを含むブロックだけを、ブロック番号昇順に **1 パス**で復号する（#2636）。
    ///
    /// ソリッド 7z は 1 件ずつ `read_entry_bounded` で呼ぶと、そのたびに書庫を開き直して
    /// ブロックの先頭から復号するので N 件で O(N²) になる。ここは書庫を 1 回だけ開き、各ブロックを
    /// 高々 1 回だけ復号する。
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        read_wanted_entries(
            archive_path,
            self.key(archive_path),
            entry_paths,
            limit,
            cancel,
            on_entry,
        );
    }
}

/// 届け済みの失敗を、別の添字へ届けるために作り直す（`AppError` は `Clone` できない）。
///
/// 鍵のエラー種別と取り消しは型を保つ。それ以外は `Io` なら種別と文言を、残りは文言を引き継ぐ。
fn duplicate_error(error: &AppError) -> AppError {
    match error {
        AppError::Io(e) => AppError::Io(std::io::Error::new(e.kind(), e.to_string())),
        AppError::ArchiveError(detail) => AppError::ArchiveError(detail.clone()),
        AppError::ArchivePasswordRequired(name) => AppError::ArchivePasswordRequired(name.clone()),
        AppError::ArchivePasswordIncorrect(name) => {
            AppError::ArchivePasswordIncorrect(name.clone())
        }
        AppError::OperationCancelled => AppError::OperationCancelled,
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

/// `entry_paths` の各エントリの先頭 `limit` バイトを、書庫を 1 回だけ開いて届ける（#2636）。
///
/// 各添字へちょうど 1 回 `on_entry` を呼ぶ。要るエントリを含むブロックだけをブロック番号昇順に
/// 復号し（要らないブロックは復号しない）、ブロック内では最後の要るエントリを処理した時点で
/// 打ち切る。クレートの `BlockDecoder::for_each_entries` は読み残しを捨てないので、後続に
/// 要るエントリが残るときは、上限超過分と要らないエントリを `sink` へ読み捨てて位置を合わせる。
/// 空ファイル（ストリームなし）は復号せず空で届ける。
///
/// 書庫全体の失敗（開けない・ヘッダーが読めない・読み口の失敗・取り消し）は、まだ届けていない
/// 全添字へ同じ分類で届けて終える。**1 ブロックの復号失敗はそのブロックの要求にだけ届け**、
/// 次のブロックへ進む——非ソリッドは 1 エントリ 1 ブロックなので、壊れた 1 枚で同じ一括読みの
/// 他のエントリまでアイコンへ落とさない（ブロックの復号は毎回そのブロックの先頭へシークする）。
/// どのブロックの列挙でも渡されなかったエントリは「見つからない」で埋める。
fn read_wanted_entries(
    archive_path: &Path,
    key: Password,
    entry_paths: &[&Path],
    limit: u64,
    cancel: Option<&AtomicBool>,
    on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
) {
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let mut delivered = vec![false; entry_paths.len()];
    if entry_paths.is_empty() {
        return;
    }
    let all: Vec<usize> = (0..entry_paths.len()).collect();

    let mut source = match ArchiveSource::open(archive_path, cancel) {
        Ok(source) => source,
        Err(e) => {
            fail_undelivered(on_entry, &mut delivered, &all, AppError::Io(e));
            return;
        }
    };
    let failure = source.failure();
    let archive = match sevenz_rust2::Archive::read(&mut source, &key) {
        Ok(archive) => archive,
        Err(e) => {
            let error = sevenz_failure_or_io(&failure, e, |e| password_error(e, archive_path));
            fail_undelivered(on_entry, &mut delivered, &all, error);
            return;
        }
    };

    // 正規化名 -> file_index（先勝ち。`find_original_name` と同じ規則）。
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for (file_index, file) in archive.files.iter().enumerate() {
        by_name
            .entry(normalize_path(file.name()))
            .or_insert(file_index);
    }

    // block -> (file_index -> 要求添字)。
    let mut blocks: BTreeMap<usize, HashMap<usize, Vec<usize>>> = BTreeMap::new();
    for (i, entry_path) in entry_paths.iter().enumerate() {
        let path_str = normalize_path(&entry_path.to_string_lossy());
        let Some(&file_index) = by_name.get(&path_str) else {
            on_entry(
                i,
                Err(AppError::ArchiveError(
                    format!("Entry not found: {path_str}").into(),
                )),
            );
            delivered[i] = true;
            continue;
        };
        match archive.stream_map.file_block_index[file_index] {
            None => {
                on_entry(i, Ok(Vec::new()));
                delivered[i] = true;
            }
            Some(block) => blocks
                .entry(block)
                .or_default()
                .entry(file_index)
                .or_default()
                .push(i),
        }
    }

    let thread_count = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);

    for (block_index, wanted) in blocks {
        if is_cancelled() {
            fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
            return;
        }
        let block_indices: Vec<usize> = wanted.values().flatten().copied().collect();
        let mut remaining = wanted.len();

        let result =
            sevenz_rust2::BlockDecoder::new(thread_count, block_index, &archive, &key, &mut source)
                .for_each_entries(
                    &mut |entry: &sevenz_rust2::ArchiveEntry, entry_reader: &mut dyn Read| {
                        if is_cancelled() {
                            return Err(std::io::Error::other("cancelled").into());
                        }
                        // 渡されたエントリを `archive.files` 内の同一性で引く（クレートの
                        // `read_file` と同じ規則）。列挙の何番目かで数えると、クレートの
                        // 列挙範囲の決め方に依存してしまう。
                        let Some(indices) = wanted
                            .iter()
                            .find(|(f, _)| std::ptr::eq(&archive.files[**f], entry))
                            .map(|(_, indices)| indices)
                        else {
                            // 要らないエントリ。後続の位置を合わせるため読み捨てる。
                            std::io::copy(entry_reader, &mut std::io::sink())?;
                            return Ok(true);
                        };
                        let mut buffer = Vec::new();
                        (&mut *entry_reader).take(limit).read_to_end(&mut buffer)?;
                        let (last, rest) = indices.split_last().expect("indices is never empty");
                        for &i in rest {
                            on_entry(i, Ok(buffer.clone()));
                            delivered[i] = true;
                        }
                        on_entry(*last, Ok(buffer));
                        delivered[*last] = true;
                        remaining -= 1;
                        if remaining == 0 {
                            return Ok(false);
                        }
                        // 上限超過分を読み捨てて、次のエントリの先頭へ位置を合わせる。
                        std::io::copy(entry_reader, &mut std::io::sink())?;
                        Ok(true)
                    },
                );

        if let Err(e) = result {
            if is_cancelled() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                return;
            }
            // 読み口が失敗を記録していれば出所は環境側（NAS の切断など）で、後続のブロックも
            // 同じ読み口から読むので全件を止める。記録が無ければこのブロックの破損。
            if let Some(recorded) = failure.take() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::Io(recorded));
                return;
            }
            let error = AppError::ArchiveError(e.to_string().into());
            fail_undelivered(on_entry, &mut delivered, &block_indices, error);
        }
    }

    // 契約（各添字に 1 回）を守るため、どのブロックの列挙でも渡されなかった要求を埋める。
    let missing: Vec<usize> = (0..entry_paths.len()).filter(|&i| !delivered[i]).collect();
    for i in missing {
        let path_str = normalize_path(&entry_paths[i].to_string_lossy());
        on_entry(
            i,
            Err(AppError::ArchiveError(
                format!("Entry not found: {path_str}").into(),
            )),
        );
        delivered[i] = true;
    }
}

/// `targets` のうちまだ届けていない添字へ `error` を届ける。元の値は最後の 1 件へそのまま渡し
/// （`raw_os_error` などを保つ。#2074 / #2082）、他の件へは作り直した値を渡す。
fn fail_undelivered(
    on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    delivered: &mut [bool],
    targets: &[usize],
    error: AppError,
) {
    let pending: Vec<usize> = targets.iter().copied().filter(|&i| !delivered[i]).collect();
    let Some((&last, rest)) = pending.split_last() else {
        return;
    };
    for &i in rest {
        on_entry(i, Err(duplicate_error(&error)));
        delivered[i] = true;
    }
    on_entry(last, Err(error));
    delivered[last] = true;
}

/// 正規化後の `path_str` に一致するエントリの**元の名前**を返す。
///
/// `ArchiveReader` の索引は `entry.name` そのままで引かれるため、正規化形とは別に元の名前が要る。
fn find_original_name<R: Read + Seek>(
    reader: &ArchiveReader<R>,
    path_str: &str,
) -> Result<String, AppError> {
    reader
        .archive()
        .files
        .iter()
        .find(|e| normalize_path(e.name()) == path_str)
        .map(|e| e.name().to_string())
        .ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}").into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveWriter};
    use std::fs::File;
    use std::io::Cursor;

    fn make_test_7z(archive_path: &Path) {
        let mut writer = ArchiveWriter::create(archive_path).expect("create writer");

        writer
            .push_archive_entry(
                SzEntry::new_file("hello.txt"),
                Some(Cursor::new(b"Hello World".to_vec())),
            )
            .expect("push hello.txt");

        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(SzEntry::new_directory("folder"), None)
            .expect("push folder/");

        writer
            .push_archive_entry(
                SzEntry::new_file("folder/inner.txt"),
                Some(Cursor::new(b"Inner".to_vec())),
            )
            .expect("push folder/inner.txt");

        writer.finish().expect("finish");
    }

    /// **ソリッド**アーカイブ（1 ブロックに複数エントリ）でも 2 番目のエントリを正しく
    /// 取り出せる（#1091）。
    ///
    /// ソリッドではブロックの復号ストリームが全エントリで共有されるため、先行エントリを
    /// 読み飛ばさないと 2 番目の読み取り位置がずれ、**エラーにならず違うバイトが返る**。
    /// 非ソリッド（`push_archive_entry` = 1 エントリ 1 ブロック）のテストではこの経路を
    /// 通らないので、`push_archive_entries` で明示的にソリッドを作る。
    #[test]
    fn bounded_read_returns_only_the_prefix_in_solid_archive() {
        use sevenz_rust2::SourceReader;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entries(
                vec![
                    SzEntry::new_file("first.bin"),
                    SzEntry::new_file("second.bin"),
                ],
                vec![
                    SourceReader::new(Cursor::new(first.clone())),
                    SourceReader::new(Cursor::new(second.clone())),
                ],
            )
            .expect("push solid entries");
        writer.finish().expect("finish");

        // 前提の確認: 実際にソリッドとして書けていること（そうでないと読み飛ばし経路を通らない）。
        assert!(
            ArchiveReader::open(&archive_path, Password::empty())
                .expect("open")
                .archive()
                .is_solid,
            "テストの前提: ソリッドアーカイブであること"
        );

        let provider = SevenZArchiveProvider::default();
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("second.bin"), 64, None)
                .expect("read second.bin"),
            &second[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20, None)
                .expect("read first.bin"),
            first
        );
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す。**2 番目以降のエントリ**でも
    /// 正しく取り出せること（`for_each_entries` で先行エントリを読み飛ばす経路）を確認する
    /// （#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("first.bin"),
                Some(Cursor::new(first.clone())),
            )
            .expect("push first.bin");
        writer
            .push_archive_entry(
                SzEntry::new_file("second.bin"),
                Some(Cursor::new(second.clone())),
            )
            .expect("push second.bin");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();

        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("second.bin"), 64, None)
            .expect("read second.bin");
        assert_eq!(prefix, &second[..64]);

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20, None)
            .expect("read first.bin");
        assert_eq!(whole, first);
    }

    #[test]
    fn test_sevenz_provider_integration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.7z");
        make_test_7z(&archive_path);

        let provider = SevenZArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list root");
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));
        assert_eq!(root.len(), 2);

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"), None)
            .expect("list folder");
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
        assert_eq!(sub.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&archive_path, Path::new("hello.txt"), None)
            .expect("read hello.txt");
        assert_eq!(content, b"Hello World");

        let inner = provider
            .read_entry(&archive_path, Path::new("folder/inner.txt"), None)
            .expect("read folder/inner.txt");
        assert_eq!(inner, b"Inner");
    }

    #[test]
    fn test_sevenz_provider_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.7z");

        // Archive without explicit directory entries
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("a/b/c.txt"),
                Some(Cursor::new(b"content".to_vec())),
            )
            .expect("push a/b/c.txt");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("a"), None)
                .unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b"), None)
                .unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b/c.txt"), None)
                .unwrap(),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        // list_directory - a
        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        // list_directory - a/b
        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    #[test]
    fn test_sevenz_provider_last_modified_in_list_directory() {
        use sevenz_rust2::NtTime;
        use std::time::{Duration, SystemTime};

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dated.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let nt = NtTime::try_from(mtime).unwrap();

        // ファイルを先に追加 → list_directory が暗黙ディレクトリ (last_modified: None) を生成
        let mut file_entry = SzEntry::new_file("subdir/file.txt");
        file_entry.has_last_modified_date = true;
        file_entry.last_modified_date = nt;
        writer
            .push_archive_entry(file_entry, Some(Cursor::new(b"content".to_vec())))
            .expect("push subdir/file.txt");

        // 明示的ディレクトリをファイルの後に追加 (順序依存バグの再現)
        let mut dir_entry = SzEntry::new_directory("subdir");
        dir_entry.has_last_modified_date = true;
        dir_entry.last_modified_date = nt;
        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(dir_entry, None)
            .expect("push subdir/");

        let mut root_entry = SzEntry::new_file("root.txt");
        root_entry.has_last_modified_date = true;
        root_entry.last_modified_date = nt;
        writer
            .push_archive_entry(root_entry, Some(Cursor::new(b"root".to_vec())))
            .expect("push root.txt");

        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let entries = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    // ── 暗号化書庫（#1397）────────────────────────────────────────────────

    /// `secret.txt` 1 件を AES-256 で暗号化した 7z を作る。
    ///
    /// `encrypt_header` が真なら**ヘッダーごと**暗号化する（7-Zip の `-mhe=on` 相当。
    /// `sevenz-rust2` の既定）。ZIP と違い、この形は鍵が無いと一覧すら出せない。
    fn make_encrypted_7z(path: &Path, password: &str, encrypt_header: bool) {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod};

        let source = path.parent().unwrap().join("secret.txt");
        std::fs::write(&source, b"Top Secret").unwrap();

        let mut writer = ArchiveWriter::create(path).unwrap();
        writer.set_encrypt_header(encrypt_header);
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(password)).into(),
            EncoderMethod::LZMA2.into(),
        ]);
        writer
            .push_archive_entry(
                sevenz_rust2::ArchiveEntry::from_path(&source, "secret.txt".to_string()),
                Some(File::open(&source).unwrap()),
            )
            .unwrap();
        writer.finish().unwrap();
        std::fs::remove_file(&source).unwrap();
    }

    /// **ヘッダー暗号化の 7z は「鍵が要る」として返る。**
    ///
    /// ZIP と違って一覧すら出せないのがこの形式の性質で、汎用の `ArchiveError` に混ぜると、
    /// `archive://` を開けなかった合流点が尋ね直す経路へ乗せられない。
    #[test]
    fn a_header_encrypted_7z_reports_that_a_password_is_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let provider = SevenZArchiveProvider::default();
        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("鍵なしで一覧できてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "ArchivePasswordRequired 以外で戻った: {err:?}"
        );
    }

    /// **預かっている鍵があれば、一覧も中身も読める。**
    #[test]
    fn a_stored_password_opens_a_header_encrypted_7z() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("hunter2".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("預かっている鍵で一覧できるべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["secret.txt"]
        );
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .expect("預かっている鍵で読めるべき"),
            b"Top Secret"
        );
    }

    /// **間違った鍵は「違う」として返る。** 呼び出し側が文言を出し分け、預かりを捨てる判断が
    /// できるようにするための区別。
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("wrong".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("違う鍵で一覧できてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "ArchivePasswordIncorrect 以外で戻った: {err:?}"
        );
    }

    /// **ルートは鍵が無くても「在る」と答える**（#1397。実機検証で見つけた欠陥の回帰）。
    ///
    /// `ArchiveSchemeProvider::resolve` は `exists(internal_path)` が偽なら理由を持たない
    /// [`AppError::PathNotFound`]（「パスが見つかりません」）へ潰す。**ここで偽を返すと列挙まで
    /// 辿り着けない**——つまり `archive://` を開こうとしてプロンプトを出す経路が成立しなくなる。
    /// 実際、開いてから答えていたときはヘッダー暗号化 7z を開くと「パスが見つかりません」で
    /// 終わっていた。子パスは鍵が無ければ `Err(ArchivePasswordRequired)` として上がる（#2127）。
    ///
    /// 単体で `list_entries` を突く検査では**この穴は見えない**（あちらは正しく
    /// `ArchivePasswordRequired` を返していた）。境界はルートの `exists` にある。
    #[test]
    fn the_root_of_a_header_encrypted_7z_still_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let provider = SevenZArchiveProvider::default();
        // 前提: 鍵が無いので一覧は「鍵が要る」で失敗する（＝材料が狙った形になっている）。
        assert!(matches!(
            provider.list_entries(&archive_path, None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        assert!(
            provider.exists(&archive_path, Path::new(""), None).unwrap(),
            "ルートが「無い」と答えると、鍵を尋ねる前に PathNotFound へ潰れる"
        );
        // 中のエントリは鍵が無ければ判定できないので「分からない」＝`Err(ArchivePasswordRequired)`。
        assert!(matches!(
            provider.exists(&archive_path, Path::new("secret.txt"), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **ヘッダーが平文なら、鍵が無くても一覧は出る。**
    ///
    /// 「7z は鍵が無いと何も見えない」と一般化しないための境界。中身を読もうとしたときだけ
    /// 失敗する（この形の鍵の可否は展開側 `verify_7z_password` が書き出す前に確かめる）。
    #[test]
    fn a_content_only_encrypted_7z_still_lists_its_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);

        let provider = SevenZArchiveProvider::default();
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("ヘッダーが平文なら一覧は出るべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["secret.txt"]
        );
        assert!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .is_err(),
            "鍵なしで中身が読めてしまった"
        );
    }

    /// **7z のヘッダー読み取り・デコーダー構築の失敗も、読み口の記録を先に見る**（#2074 /
    /// PR#2080 レビュー P2）。`sevenz-rust2` は鍵が非空なら I/O の失敗を `MaybeBadPassword` に
    /// 包むので、鍵・破損の分類だけを通すと環境側の失敗が「パスワードが違います」に化ける。
    #[test]
    fn a_sevenz_failure_with_a_source_record_is_reported_as_io() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let bad_password =
            || sevenz_rust2::Error::MaybeBadPassword(std::io::Error::other("wrapped"));

        // 記録あり: 分類に回さず、原因の I/O エラーをそのまま返す。
        let failure = SourceFailure::new();
        failure.record(&std::io::Error::from_raw_os_error(code));
        let err = sevenz_failure_or_io(&failure, bad_password(), |_| {
            panic!("読み口の記録があるのに鍵・破損の分類へ回している")
        });
        assert!(matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(code)));
        assert!(failure.take().is_none(), "記録が消費されていない");

        // 記録なし: 従来どおり分類に回る。
        let failure = SourceFailure::new();
        let err = sevenz_failure_or_io(&failure, bad_password(), |e| {
            password_error(e, Path::new("a.7z"))
        });
        assert!(matches!(err, AppError::ArchivePasswordIncorrect(_)));
    }

    /// **開く最中に読み口が再開し切れなければ、鍵の分類へ回さず I/O として返す**（#2082）。
    ///
    /// ヘッダー暗号化 7z は鍵が非空だと `sevenz-rust2` が I/O 失敗を `MaybeBadPassword` に
    /// 包むため、[`sevenz_failure_or_io`] を通さず [`password_error`] だけを通す実装だと
    /// 環境側の失敗が「パスワードが違います」に化ける。`MAX_RETRIES` を超える回数
    /// 読み口を失敗させ、再開し切れずに終わることを固定する。
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_bad_password() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "secret", true);

        let bytes = std::fs::read(&archive_path).unwrap();
        let script = Script::new(bytes);
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let err = match open_reader_with(source, Password::new("secret"), &archive_path) {
            Ok(_) => panic!("読み口が失敗し続けているのに開けてしまった"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "ArchivePasswordIncorrect 等ではなく Io で戻るべき: {err:?}"
        );
    }

    /// **開く最中の一過性の失敗は、開き直して再開すれば普通に開ける**（#2082）。
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "secret", true);

        let bytes = std::fs::read(&archive_path).unwrap();
        let script = Script::new(bytes);
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let (reader, _failure) = open_reader_with(source, Password::new("secret"), &archive_path)
            .expect("一過性の失敗は再開して開けるべき");
        assert!(
            reader
                .archive()
                .files
                .iter()
                .any(|f| f.name() == "secret.txt"),
            "再開後もヘッダーが正しく読めているべき"
        );
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// `push_archive_entries` で 1 ブロックに複数エントリを詰めたソリッド書庫を書く。
    fn push_solid_block(writer: &mut ArchiveWriter<File>, entries: &[(&str, Vec<u8>)]) {
        use sevenz_rust2::SourceReader;

        writer
            .push_archive_entries(
                entries.iter().map(|(n, _)| SzEntry::new_file(n)).collect(),
                entries
                    .iter()
                    .map(|(_, d)| SourceReader::new(Cursor::new(d.clone())))
                    .collect(),
            )
            .expect("push solid entries");
    }

    /// `read_entries_bounded` の結果を添字順の `Vec` に集める。各添字にちょうど 1 回届くことも
    /// ここで表明する。
    fn collect_entries(
        provider: &SevenZArchiveProvider,
        archive_path: &Path,
        names: &[&str],
        limit: u64,
    ) -> Vec<Result<Vec<u8>, AppError>> {
        let paths: Vec<&Path> = names.iter().map(|n| Path::new(*n)).collect();
        let mut slots: Vec<Option<Result<Vec<u8>, AppError>>> =
            (0..names.len()).map(|_| None).collect();
        provider.read_entries_bounded(archive_path, &paths, limit, None, &mut |i, r| {
            assert!(slots[i].is_none(), "添字 {i} へ 2 回届いた");
            slots[i] = Some(r);
        });
        slots
            .into_iter()
            .enumerate()
            .map(|(i, s)| s.unwrap_or_else(|| panic!("添字 {i} へ届かなかった")))
            .collect()
    }

    /// ソリッド書庫から順不同に要求した各エントリが、正しいバイト列で 1 回ずつ届く（#2636）。
    #[test]
    fn read_entries_bounded_solid_returns_each_wanted_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");
        let entries: Vec<(&str, Vec<u8>)> = ["e0", "e1", "e2", "e3", "e4"]
            .iter()
            .enumerate()
            .map(|(i, n)| (*n, vec![b'a' + i as u8; 1000 + i]))
            .collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &entries);
        writer.finish().expect("finish");
        assert!(
            ArchiveReader::open(&archive_path, Password::empty())
                .unwrap()
                .archive()
                .is_solid
        );

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(&provider, &archive_path, &["e3", "e0", "e4", "e1"], 1 << 20);
        assert_eq!(got[0].as_ref().unwrap(), &entries[3].1);
        assert_eq!(got[1].as_ref().unwrap(), &entries[0].1);
        assert_eq!(got[2].as_ref().unwrap(), &entries[4].1);
        assert_eq!(got[3].as_ref().unwrap(), &entries[1].1);
    }

    /// `limit` を超える要求対象の直後にある要求対象が、位置のずれなく返る（#2636）。
    ///
    /// `BlockDecoder::for_each_entries` は読み残しを捨てないので、上限超過分を読み捨てないと
    /// 次のエントリの先頭がずれ、エラーにならず違うバイトが返る（または CRC で落ちる）。
    #[test]
    fn read_entries_bounded_drains_over_limit_entry_before_next_wanted() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("drain.7z");
        let big: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
        let next: Vec<u8> = vec![b'z'; 3000];
        let entries = vec![("big.bin", big.clone()), ("next.bin", next.clone())];
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &entries);
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(&provider, &archive_path, &["big.bin", "next.bin"], 100);
        assert_eq!(got[0].as_ref().unwrap(), &big[..100]);
        assert_eq!(got[1].as_ref().unwrap(), &next[..100]);

        let got = collect_entries(&provider, &archive_path, &["next.bin", "big.bin"], 5000);
        assert_eq!(got[0].as_ref().unwrap(), &next);
        assert_eq!(got[1].as_ref().unwrap(), &big[..5000]);
    }

    /// 要るエントリを含まないブロックは復号しない（#2636）。
    ///
    /// 1 つ目のブロックの圧縮データを壊しても、2 つ目のブロックのエントリは読める。1 つ目を
    /// 復号していれば復号/CRC エラーで落ちる。壊れていること自体は、1 つ目のエントリの要求が
    /// Err になることで確かめる。
    #[test]
    fn read_entries_bounded_skips_blocks_without_wanted_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("two_blocks.7z");
        let first_block: Vec<(&str, Vec<u8>)> = vec![
            ("a0", vec![b'a'; 4000]),
            ("a1", (0..4000u32).map(|i| (i % 7) as u8).collect()),
        ];
        let second_block: Vec<(&str, Vec<u8>)> = vec![
            ("b0", vec![b'b'; 4000]),
            ("b1", (0..4000u32).map(|i| (i % 11) as u8).collect()),
        ];
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &first_block);
        push_solid_block(&mut writer, &second_block);
        writer.finish().expect("finish");

        let archive = sevenz_rust2::Archive::read(
            &mut File::open(&archive_path).unwrap(),
            &Password::empty(),
        )
        .expect("read archive");
        assert_eq!(archive.blocks.len(), 2, "テストの前提: ブロックが 2 つ");
        let start = 32 + archive.pack_pos() as usize;
        let len = archive.pack_sizes()[0] as usize;

        let mut bytes = std::fs::read(&archive_path).unwrap();
        for b in &mut bytes[start..start + len] {
            *b ^= 0xFF;
        }
        std::fs::write(&archive_path, bytes).unwrap();

        let provider = SevenZArchiveProvider::default();

        // 壊れていることの確認: 1 つ目のブロックのエントリは読めない。
        let broken = collect_entries(&provider, &archive_path, &["a1"], 1 << 20);
        assert!(broken[0].is_err(), "1 つ目のブロックは壊れているはず");
        assert!(
            provider
                .read_entry_bounded(&archive_path, Path::new("a1"), 1 << 20, None)
                .is_err()
        );

        // 2 つ目のブロックだけを要求すれば、1 つ目を復号せずに読める。
        let got = collect_entries(&provider, &archive_path, &["b1", "b0"], 1 << 20);
        assert_eq!(got[0].as_ref().unwrap(), &second_block[1].1);
        assert_eq!(got[1].as_ref().unwrap(), &second_block[0].1);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("b1"), 1 << 20, None)
                .expect("read b1"),
            second_block[1].1
        );

        // 壊れたブロックの要求と同じ一括読みに混ざっても、別ブロックの要求は巻き添えにならない。
        // ブロックの失敗で未着の全件を落とすと、b0 まで失敗して落ちる（非ソリッドなら壊れた
        // 1 枚で可視範囲の残りが全部アイコンになる）。
        let mixed = collect_entries(&provider, &archive_path, &["a1", "b0", "a0"], 1 << 20);
        assert!(mixed[0].is_err(), "{:?}", mixed[0].as_ref().map(Vec::len));
        assert_eq!(mixed[1].as_ref().unwrap(), &second_block[0].1);
        assert!(mixed[2].is_err(), "{:?}", mixed[2].as_ref().map(Vec::len));
    }

    /// 取り消し済みなら、どの添字にもちょうど 1 回 `OperationCancelled` が届く（#2636）。
    #[test]
    fn read_entries_bounded_cancelled_delivers_cancelled_to_every_index() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(
            &mut writer,
            &[("a", b"aaaa".to_vec()), ("b", b"bbbb".to_vec())],
        );
        writer.finish().expect("finish");

        let cancel = AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        SevenZArchiveProvider::default().read_entries_bounded(
            &archive_path,
            &[Path::new("b"), Path::new("a"), Path::new("missing")],
            64,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        // 見つからないパスは列挙の段階で届くので取り消しにはならない。他は取り消し。
        assert_eq!(got, vec![(0, true), (1, true), (2, false)]);
    }

    /// 書庫を開けないときは、全添字へちょうど 1 回失敗が届き、元の `io::Error` は 1 件に残る。
    #[test]
    fn read_entries_bounded_open_failure_reaches_every_index_once() {
        let temp_dir = tempfile::tempdir().unwrap();
        let missing = temp_dir.path().join("no_such.7z");
        let mut got: Vec<Option<std::io::ErrorKind>> = vec![None; 3];
        let mut calls = 0;
        SevenZArchiveProvider::default().read_entries_bounded(
            &missing,
            &[Path::new("a"), Path::new("b"), Path::new("c")],
            64,
            None,
            &mut |i, r| {
                calls += 1;
                match r {
                    Err(AppError::Io(e)) => got[i] = Some(e.kind()),
                    other => panic!("添字 {i}: {:?}", other.map(|b| b.len())),
                }
            },
        );
        assert_eq!(calls, 3);
        assert!(
            got.iter().all(|k| *k == Some(std::io::ErrorKind::NotFound)),
            "{got:?}"
        );
    }

    /// 長さ 0 のエントリと、見つからないパスが混ざっても、他の件は正しく届く（#2636）。
    #[test]
    fn read_entries_bounded_empty_entry_returns_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("empty.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(
            &mut writer,
            &[("full.txt", b"payload".to_vec()), ("empty.txt", Vec::new())],
        );
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(
            &provider,
            &archive_path,
            &["empty.txt", "missing.txt", "full.txt", "full.txt"],
            64,
        );
        assert_eq!(got[0].as_ref().unwrap(), &Vec::<u8>::new());
        assert!(matches!(got[1], Err(AppError::ArchiveError(_))));
        assert_eq!(got[2].as_ref().unwrap(), b"payload");
        assert_eq!(got[3].as_ref().unwrap(), b"payload");
    }
}
