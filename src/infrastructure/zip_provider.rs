use crate::application::archive_encoding::ArchiveEncoding;
use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{
    ArchiveEditPlan, ArchiveEditor, ArchiveEntry, ArchiveProvider, read_prefix,
};
use crate::domain::error::AppError;
use crate::infrastructure::code_page;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use crate::infrastructure::zip_edit;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use zip::read::ZipArchive;

/// `archive_path` を [`ArchiveSource`] 経由で開く（#2082）。NAS 上の一過性ネットワークエラーは
/// `ArchiveSource` が自動的に開き直して再開する（展開側 [`crate::infrastructure::local_filesystem::archive`]
/// と共有する読み口）。`cancel` は再開待ちを止めるためのトークン（#2090）。
fn open_archive<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(ZipArchive<ArchiveSource<'a>>, SourceFailure), AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_archive_with(source)
}

/// 読み口から `ZipArchive` を組み立てる（中央ディレクトリの読み取り）。読み口の失敗の記録
/// （[`SourceFailure`]）も呼び出し元へ返す。
///
/// **読み口の記録は先に見る**（#2082 セルフレビュー）。中央ディレクトリを読む途中で読み口が
/// 再開を使い切ると、`zip` は原因の I/O 失敗を `ZipError::Io` に包んで返す。それを文字列に
/// 潰して `ArchiveError` へ落とすと、環境側の失敗が「書庫が壊れている」に化ける。
///
/// **開けた後も記録は要る**（PR#2085 レビュー P2）。`by_index_raw` / `by_index` /
/// `by_index_decrypt` はエントリごとにローカルヘッダーを読み口から seek / read するので、
/// そこで再開を使い切った失敗も同じく `ZipError::Io` で来る。素通しにすると、列挙は
/// 「該当エントリを黙って飛ばす」、取り出しは「entry not found」「壊れている」に化ける。
pub(crate) fn open_archive_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
) -> Result<(ZipArchive<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let archive =
        ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
    Ok((archive, failure))
}

/// `zip` の失敗を、**読み口の記録を先に見てから** `classify` へ回す（`sevenz_failure_or_io` と
/// 同じ規則）。読み口が自分の失敗を記録していれば出所は環境側で、原因をそのまま返す。
/// 本体は形式非依存の [`failure_or_io`]（#2088）。
pub(crate) fn zip_failure_or_io(
    source: &SourceFailure,
    error: zip::result::ZipError,
    classify: impl FnOnce(zip::result::ZipError) -> AppError,
) -> AppError {
    failure_or_io(source, error, classify)
}

/// `zip` の失敗を汎用の [`AppError::ArchiveError`] へ落とす（[`zip_failure_or_io`] の `classify`）。
pub(crate) fn archive_error(error: zip::result::ZipError) -> AppError {
    AppError::ArchiveError(error.to_string().into())
}

/// 列挙が `by_index_raw` の失敗を**飛ばしてよいか**。
///
/// 一覧は壊れたエントリ 1 件で書庫全体を出せなくしない（従来どおり飛ばす）が、**読み口の失敗は
/// 飛ばさない**（PR#2085 レビュー P2）——飛ばすと NAS の瞬断が「不完全な一覧」「存在しない」に
/// 化ける。読み口が記録していれば `Err(Io)` を返す。
fn skip_or_io(source: &SourceFailure) -> Result<(), AppError> {
    match source.take() {
        Some(io) => Err(AppError::Io(io)),
        None => Ok(()),
    }
}

/// 開いた書庫の全エントリ（`list_entries` の実体）。読み口を差し替えたテストから呼べるよう、
/// 開く処理とは分けてある。
fn entries_of<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    failure: &SourceFailure,
    code_page: u32,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut entries = Vec::new();

    for i in 0..archive.len() {
        // **`by_index_raw`（復号を一切試みない入口）で読む**（#1397）。`by_index` は
        // 暗号化フラグが立ったエントリで**中身に触れる前に**「鍵が要る」を返すため、
        // これを使うと名前もサイズも平文で中央ディレクトリに入っているのに、
        // パスワード付き ZIP の一覧が丸ごと出せなくなる。ここで要るのはメタデータだけで、
        // それは暗号化されていない。
        let file = archive
            .by_index_raw(i)
            .map_err(|e| zip_failure_or_io(failure, e, archive_error))?;
        // UTF-8 フラグの有無に応じて、フラグありなら zip クレートの復号結果を採用、
        // なしなら設定済みコードページで再復号する (詳細は decode_entry_name の doc 参照)。
        let name = zip_utils::decode_entry_name(
            file.name_raw(),
            zip_utils::has_utf8_flag(file.flags().as_u16()),
            code_page,
        );

        // Ignore macOS metadata
        if zip_utils::is_macosx_metadata(&name) {
            continue;
        }

        // ディレクトリ判定も復号後の名前で行う。`file.is_dir()`（クレートの CP437 復号名を
        // 見る）のままだと、CP932 の「表」(0x95 0x5C) で終わる**ファイル**をディレクトリと
        // 分類し、展開側の扱い（#1283 で復号後の名前へ揃えた）と食い違う。
        let is_dir = zip_utils::is_dir_entry_name(&name);
        let size = file.size();
        let compressed_size = file.compressed_size();

        entries.push(ArchiveEntry {
            name: name.clone(), // ここでのnameはフルパス
            path: name,
            is_dir,
            size,
            compressed_size,
            last_modified: file
                .last_modified()
                .and_then(zip_utils::zip_datetime_to_system_time),
        });
    }

    Ok(entries)
}

/// `exists` の実体（ルートの早期 `Ok(true)` は呼び出し側 [`ArchiveProvider::exists`] に残す）。
/// 読み口を差し替えたテストから呼べるよう、開く処理とは分けてある（`entries_of` と同形）。
fn exists_in<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    failure: &SourceFailure,
    code_page: u32,
    path_str: &str,
) -> Result<bool, AppError> {
    let dir_path = if path_str.ends_with('/') {
        path_str.to_string()
    } else {
        format!("{}/", path_str)
    };

    // ZipArchive::by_name() は zip クレートが CP437 で復号した名前に対する検索のため、
    // Shift-JIS 等の非 UTF-8 エントリには到達できない。
    // 全エントリを走査してデコード後の名前で完全一致 / ディレクトリ一致 / 暗黙的ディレクトリ
    // のいずれかに該当するか確認する。
    for i in 0..archive.len() {
        // 名前しか見ないので復号を試みない（#1397。`list_entries` の説明を参照）。
        // `by_index` のままだと、パスワード付き ZIP では全エントリが `Err` になり
        // 「存在しない」と答えてしまう。
        match archive.by_index_raw(i) {
            Ok(file) => {
                let name = zip_utils::decode_entry_name(
                    file.name_raw(),
                    zip_utils::has_utf8_flag(file.flags().as_u16()),
                    code_page,
                );
                if name == path_str || name == dir_path || name.starts_with(&dir_path) {
                    return Ok(true);
                }
            }
            // 読み口の失敗は「読めなかった」であって「存在しない」ではないので `Err` で返す
            // （#2127）。復号器側の失敗（読み口は無事）は列挙と同じく飛ばして続行する。
            Err(_) => skip_or_io(failure)?,
        }
    }

    Ok(false)
}

pub struct ZipArchiveProvider {
    /// UTF-8 フラグ未設定エントリ名の復号に使うコードページの決定点（#1502）。
    ///
    /// **1 つの値ではなく解決器を持つ**。書庫ごとの上書きがあるため、コードページは
    /// 「どの書庫を開いているか」で決まる。展開側（`LocalFileSystem`）へ配るのと同じ
    /// `Arc` を受け取ることで、一覧に出る名前と展開されるファイル名が必ず揃う（#1283）。
    encoding: Arc<ArchiveEncoding>,
    /// 暗号化書庫の鍵の預かり所（#1397）。展開ジョブへ配るのと**同じ `Arc`**。
    ///
    /// **ここは尋ねない。** 預かっている鍵があれば使い、無ければ
    /// [`AppError::ArchivePasswordRequired`] で返す。`read_entry` はプレビュー・内容検索・
    /// ネストした書庫への進入からワーカースレッド経由で引かれるので、ここでプロンプトを
    /// 出すと**利用者が始めていない走査**からモーダルが飛び出す
    /// （[`ArchivePassword`] の説明を参照）。
    password: Arc<ArchivePassword>,
}

impl ZipArchiveProvider {
    pub fn new(encoding: Arc<ArchiveEncoding>) -> Self {
        Self {
            encoding,
            password: Arc::new(ArchivePassword::new()),
        }
    }

    /// アプリで唯一の [`ArchivePassword`] を配る（#1397）。展開ジョブが同じものを持つので、
    /// 展開のために 1 度入れた鍵でそのまま一覧・プレビューも読める。
    pub fn with_password(mut self, password: Arc<ArchivePassword>) -> Self {
        self.password = password;
        self
    }

    /// 固定のコードページで構築する（テスト用の近道）。
    ///
    /// 本番は [`new`](Self::new) にアプリで唯一の [`ArchiveEncoding`] を渡す。ここで作った
    /// provider は書庫ごとの上書きを持たないため、どの書庫でも同じコードページで復号する。
    pub fn with_code_page(code_page: u32) -> Self {
        Self::new(Arc::new(ArchiveEncoding::new(code_page)))
    }

    /// `archive_path` のエントリ名を復号するコードページ。
    ///
    /// **呼び出しごとに 1 度だけ引く**（エントリごとではない）。列挙は 1 書庫あたり数百〜数千
    /// エントリを回すので、エントリごとに引くとロックの取得がその回数だけ走る。
    fn code_page_for(&self, archive_path: &Path) -> u32 {
        self.encoding.code_page_for(archive_path)
    }

    /// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
    fn read_entry_limited(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        let code_page = self.code_page_for(archive_path);

        // ZipArchive::by_name() は CP437 復号後の名前で検索されるため、Shift-JIS 等の
        // エントリには到達できない。デコード後の名前と一致するインデックスを探す。
        let mut found_index: Option<usize> = None;
        for i in 0..archive.len() {
            match archive.by_index_raw(i) {
                Ok(file) => {
                    let name = zip_utils::decode_entry_name(
                        file.name_raw(),
                        zip_utils::has_utf8_flag(file.flags().as_u16()),
                        code_page,
                    );
                    if name == path_str {
                        found_index = Some(i);
                        break;
                    }
                }
                Err(_) => skip_or_io(&failure)?,
            }
        }

        let index = found_index.ok_or_else(|| {
            AppError::ArchiveError(format!("entry not found: {}", path_str).into())
        })?;
        // 預かっている鍵があれば使う。無ければ `by_index` が「鍵が要る」で落ちるので、
        // それを型に載せ替えて返す（[`Self::password`] の doc を参照。ここでは尋ねない）。
        let Some(password) = self.password.password_for(archive_path) else {
            let file = archive.by_index(index).map_err(|e| {
                zip_failure_or_io(&failure, e, |e| zip_utils::password_error(e, archive_path))
            })?;
            return read_prefix(file, limit);
        };
        // 鍵の符号化は名前と同じコードページから試す（[`zip_utils::password_candidates`]）。
        let candidates =
            zip_utils::password_candidates(&password, code_page, zip_utils::ansi_code_page());
        read_entry_with_candidates(
            &mut archive,
            index,
            &candidates,
            limit,
            &failure,
            archive_path,
        )
    }
}

/// 鍵のバイト列の候補を順に試して `index` のエントリを読む（#2178）。
///
/// 候補の順序と、**検証値をたまたま通った誤候補**の扱いは
/// [`zip_utils::password_candidates`] の doc。ここでは:
///
/// - `by_index_decrypt` が `InvalidPassword` → 次の候補。最後の候補でもそうなら、先に検証値を
///   通った候補が読み出しで落ちていればその失敗（鍵は認証済みなので「違います」ではない。
///   #1397）、無ければ「パスワードが違います」。
/// - 検証値を通った候補の読み出しが落ちた → **読み口の記録があれば環境側**なので候補を変えても
///   直らず、そのまま `Io`（#2074 の「出所で分類」）。無ければ中身の照合失敗（CRC・伸長の
///   解釈失敗）で、すり抜けた誤候補の可能性があるので次の候補。
///
/// `limit` で途中までしか読まないとき（プレビュー）、すり抜けた誤候補の読み出しは末尾の照合に
/// 届かないので化けたまま返りうる（Deflate でも伸長器が偶然受理すれば同じ。圧縮方式に依らず
/// 「末尾まで読まない限り検出できない」）。防ぐには末尾まで読む（＝上限の意味が無くなる）しか
/// なく、確率（ZipCrypto で 1/256・AES で 1/65536）と、候補が 2 つあるのは非 ASCII の鍵だけで
/// あることから、ここでは払わない。展開側は末尾まで読み捨てる検査を元から持つので、この穴は無い。
fn read_entry_with_candidates<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    candidates: &[Vec<u8>],
    limit: u64,
    failure: &SourceFailure,
    archive_path: &Path,
) -> Result<Vec<u8>, AppError> {
    let mut after_verification: Option<AppError> = None;
    let last = candidates.len() - 1;
    for (i, candidate) in candidates.iter().enumerate() {
        let file = match archive.by_index_decrypt(index, candidate) {
            Ok(file) => file,
            Err(zip::result::ZipError::InvalidPassword) if i < last => continue,
            Err(e @ zip::result::ZipError::InvalidPassword) => {
                return Err(after_verification
                    .unwrap_or_else(|| zip_utils::password_error(e, archive_path)));
            }
            Err(e) => {
                return Err(zip_failure_or_io(failure, e, |e| {
                    zip_utils::password_error(e, archive_path)
                }));
            }
        };
        // 読み取りの直前に消す——残っているのは前の候補や名前探しの失敗であってはならない。
        failure.clear();
        match read_prefix(file, limit) {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                if let Some(recorded) = failure.take() {
                    return Err(AppError::Io(recorded));
                }
                if i < last {
                    after_verification = Some(error);
                } else {
                    return Err(error);
                }
            }
        }
    }
    unreachable!("password_candidates は空にならない")
}

impl Default for ZipArchiveProvider {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。
    /// UTF-8 を仮定するため、ASCII / UTF-8 ファイル名のみで構成された ZIP は問題なく扱える。
    fn default() -> Self {
        Self::with_code_page(code_page::CP_UTF8)
    }
}

impl ArchiveEditor for ZipArchiveProvider {
    fn check_editable(&self, archive_path: &Path) -> Result<(), AppError> {
        zip_edit::read_index(archive_path, self.code_page_for(archive_path)).map(|_| ())
    }

    fn apply(
        &self,
        archive_path: &Path,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        zip_edit::apply(archive_path, self.code_page_for(archive_path), plan, cancel)
    }
}

impl ArchiveProvider for ZipArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    /// ZIP のエントリ名は UTF-8 フラグが無ければコードページ依存なので、書庫ごとの指定が効く
    /// （#1502）。この形式だけが `true` を返す。
    fn uses_filename_code_page(&self) -> bool {
        true
    }

    /// `ArchivePassword` から鍵を引いて復号する（#2177）。
    fn accepts_password(&self) -> bool {
        true
    }

    /// ZIP は `zip_edit` で書き換えられる（#1477）。
    fn editor(&self) -> Option<&dyn ArchiveEditor> {
        Some(self)
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        entries_of(&mut archive, &failure, self.code_page_for(archive_path))
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;

        // 1. パス正規化と検索プレフィックスの生成
        let target_dir = zip_utils::normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else if target_dir.ends_with('/') {
            target_dir
        } else {
            format!("{}/", target_dir)
        };

        // 2. 疎なメタデータの収集 (ZipArchive の借用制約を回避するため一度インデックスと基本情報を収集)
        // ZipArchive::by_index() は &mut self を要求するため、イテレータチェーン内で直接
        // ArchiveEntry を構築し続けるとライフタイム管理が複雑になる。
        let mut raw_entries = Vec::new();
        let code_page = self.code_page_for(archive_path);
        for i in 0..archive.len() {
            // メタデータだけなので復号を試みない（#1397。`list_entries` の説明を参照）。
            let file = match archive.by_index_raw(i) {
                Ok(file) => file,
                Err(_) => {
                    skip_or_io(&failure)?;
                    continue;
                }
            };
            {
                let name = zip_utils::decode_entry_name(
                    file.name_raw(),
                    zip_utils::has_utf8_flag(file.flags().as_u16()),
                    code_page,
                );
                if !zip_utils::is_macosx_metadata(&name) && name.starts_with(&target_prefix) {
                    let last_modified = file
                        .last_modified()
                        .and_then(zip_utils::zip_datetime_to_system_time);
                    let is_dir = zip_utils::is_dir_entry_name(&name);
                    raw_entries.push((
                        name,
                        is_dir,
                        file.size(),
                        file.compressed_size(),
                        last_modified,
                    ));
                }
            }
        }

        // 3. パイプライン処理: 絞り込み、相対パス解決、重複排除、エントリ構築
        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_name, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_name[target_prefix.len()..];
                    if relative_path.is_empty() {
                        return None;
                    }

                    // 最初の子要素の名前を取り出す (a/b.txt -> a)
                    if let Some(idx) = relative_path.find('/') {
                        let entry_name = &relative_path[0..idx];
                        if entry_name.is_empty() {
                            None
                        } else {
                            // idx + 1 == relative_path.len() のとき末尾が '/' だけなので明示的ディレクトリエントリ
                            // それ以外はパス途中から補完したディレクトリのため日時不明
                            let entry_last_modified = if idx + 1 == relative_path.len() {
                                last_modified
                            } else {
                                None
                            };
                            Some(ArchiveEntry {
                                name: entry_name.to_string(),
                                path: format!("{}{}", target_prefix, entry_name),
                                is_dir: true,
                                size: 0,
                                compressed_size: 0,
                                last_modified: entry_last_modified,
                            })
                        }
                    } else {
                        // 直下のファイルまたは明示的なディレクトリ
                        Some(ArchiveEntry {
                            name: relative_path.to_string(),
                            path: full_name,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
            // 4. 重複排除 (同一名のエントリを統合; 明示的エントリの last_modified を優先)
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

        // 5. ソート: ディレクトリ優先、その後名前順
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
        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        // ルートは書庫を開かずに「在る」と答える（`SevenZArchiveProvider::exists` の doc を参照。
        // 読めるかどうかは列挙の仕事で、ここで潰すと理由が失われる）。
        if path_str.is_empty() {
            return Ok(true);
        }

        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        let code_page = self.code_page_for(archive_path);
        exists_in(&mut archive, &failure, code_page, &path_str)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, u64::MAX, cancel)
    }

    /// ヘッダーの申告サイズは見ずに、実際に展開するバイト数を `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, limit, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    // UTF-8 フラグ無しの書庫を組み立てる fixture。展開側（`local_filesystem::archive`）の
    // テストと**同じ書庫**を材料にするため共有モジュールに置いてある。
    use crate::tests::zip_fixtures::{
        SJIS_HYOU, SJIS_NIHONGO_TXT, build_legacy_zip, make_zip_with_raw_entry_names,
    };

    #[test]
    fn test_zip_provider_integration() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("test.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        // Use Stored (no compression) for simplicity and speed
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();

        // Add directory
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/inner.txt", options).unwrap();
        zip.write_all(b"Inner").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&zip_path, None)
            .expect("Failed to list entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/"));

        // exists
        assert!(
            provider
                .exists(&zip_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&zip_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory
        let root_dir_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("Failed to list root directory");
        assert!(root_dir_entries.iter().any(|e| e.name == "hello.txt"));
        assert!(root_dir_entries.iter().any(|e| e.name == "folder"));
        assert_eq!(root_dir_entries.len(), 2);

        let sub_dir_entries = provider
            .list_directory(&zip_path, Path::new("folder"), None)
            .expect("Failed to list sub directory");
        assert!(sub_dir_entries.iter().any(|e| e.name == "inner.txt"));
        assert_eq!(sub_dir_entries.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&zip_path, Path::new("hello.txt"), None)
            .expect("Failed to read entry");
        assert_eq!(content, b"Hello World");

        let inner_content = provider
            .read_entry(&zip_path, Path::new("folder/inner.txt"), None)
            .expect("Failed to read inner entry");
        assert_eq!(inner_content, b"Inner");
    }

    /// `read_entry_bounded()` がエントリの末尾まで読んでいないことを、**読み取りの境界**で
    /// 検証する（#1091）。
    ///
    /// バイト数の比較だけでは「全量展開してから切り詰めた」実装と区別できない。そこで
    /// エントリデータの末尾 1 バイトを壊した ZIP を作る。`zip` クレートは EOF に達した時点で
    /// CRC を照合するので、**最後まで読む実装は必ず失敗する**。上限で手前で止まる実装だけが
    /// 成功し、しかも正しい先頭バイトを返す。
    #[test]
    fn bounded_read_stops_before_the_end_of_the_entry() {
        use std::io::Write;
        use zip::write::FileOptions;

        const MARKER: &[u8] = b"NEXTFILER-BOUNDED-READ-MARKER";
        let mut content = MARKER.to_vec();
        content.extend(std::iter::repeat_n(b'z', 4096));

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("corrupt-tail.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        // Stored（無圧縮）にすると、エントリデータがファイル内にそのまま現れるので位置を特定できる。
        zip.start_file(
            "big.bin",
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(&content).unwrap();
        zip.finish().unwrap();

        // データ領域の末尾 1 バイトを反転させる（中央ディレクトリには名前しか無いので誤爆しない）。
        let mut raw = std::fs::read(&zip_path).unwrap();
        let data_start = raw
            .windows(MARKER.len())
            .position(|w| w == MARKER)
            .expect("stored entry data should appear verbatim");
        let last = data_start + content.len() - 1;
        raw[last] ^= 0xff;
        std::fs::write(&zip_path, &raw).unwrap();

        let provider = ZipArchiveProvider::default();

        assert!(
            provider
                .read_entry(&zip_path, Path::new("big.bin"), None)
                .is_err(),
            "末尾まで読む実装は CRC 照合で失敗するはず（テストの前提の確認）"
        );

        let prefix = provider
            .read_entry_bounded(&zip_path, Path::new("big.bin"), MARKER.len() as u64, None)
            .expect("上限まで読むだけなら壊れた末尾に触れないので成功するはず");
        assert_eq!(prefix, MARKER);
    }

    /// 上限がエントリ全体より大きい場合は、単に全部返す（切り詰めない）。
    #[test]
    fn bounded_read_returns_whole_entry_when_under_the_limit() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("small.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("hello.txt", FileOptions::<()>::default())
            .unwrap();
        zip.write_all(b"Hello World").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let bytes = provider
            .read_entry_bounded(&zip_path, Path::new("hello.txt"), 1024, None)
            .expect("Failed to read entry");
        assert_eq!(bytes, b"Hello World");
    }

    /// ZIP の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく、表示側と同じ
    /// `DateTime<Local>` へ戻したときに**入力と同じ壁時計**になることを検証する。
    #[test]
    fn list_reads_dos_timestamp_as_local_wall_clock() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("stamped.zip");
        let file = File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options = FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::from_date_and_time(2026, 7, 30, 18, 45, 0).unwrap());
        zip.start_file("folder/stamped.txt", options).unwrap();
        zip.write_all(b"stamped").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let listed = provider
            .list_entries(&zip_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "folder/stamped.txt")
            .expect("エントリが見つからない");
        assert_eq!(
            local_wall_clock(listed.last_modified),
            "2026-07-30 18:45:00"
        );

        // list_directory は別経路で last_modified を組み立てるので、そちらも確認する
        let in_dir = provider
            .list_directory(&zip_path, Path::new("folder"), None)
            .expect("list_directory")
            .into_iter()
            .find(|e| e.name == "stamped.txt")
            .expect("エントリが見つからない");
        assert_eq!(
            local_wall_clock(in_dir.last_modified),
            "2026-07-30 18:45:00"
        );
    }

    /// `SystemTime` を表示側と同じ現地時刻の壁時計文字列へ戻す。
    fn local_wall_clock(t: Option<std::time::SystemTime>) -> String {
        let dt: chrono::DateTime<chrono::Local> = t.expect("更新日時が無い").into();
        dt.format("%Y-%m-%d %H:%M:%S").to_string()
    }

    #[test]
    fn test_zip_provider_implicit_directories() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file WITHOUT explicit directory entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file with path "a/b/c.txt" without adding "a/" or "a/b/"
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // exists
        assert!(
            provider.exists(&zip_path, Path::new("a"), None).unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b"), None).unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("a/b/c.txt"), None)
                .unwrap(),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].name, "a");
        assert!(root_entries[0].is_dir);

        // list_directory - a
        let a_entries = provider
            .list_directory(&zip_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a_entries.len(), 1);
        assert_eq!(a_entries[0].name, "b");
        assert!(a_entries[0].is_dir);

        // list_directory - a/b
        let ab_entries = provider
            .list_directory(&zip_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab_entries.len(), 1);
        assert_eq!(ab_entries[0].name, "c.txt");
        assert!(!ab_entries[0].is_dir);
    }

    #[test]
    fn test_zip_provider_macosx_filtering() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file with __MACOSX entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("macosx.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Regular entries
        zip.start_file("readme.txt", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.add_directory("data/", options).unwrap();
        zip.start_file("data/config.json", options).unwrap();
        zip.write_all(b"{}").unwrap();

        // __MACOSX entries
        zip.add_directory("__MACOSX/", options).unwrap();
        zip.start_file("__MACOSX/._readme.txt", options).unwrap();
        zip.write_all(b"metadata").unwrap();
        zip.add_directory("__MACOSX/data/", options).unwrap();
        zip.start_file("__MACOSX/data/._config.json", options)
            .unwrap();
        zip.write_all(b"metadata").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // 1. list_entries should not contain __MACOSX
        let all_entries = provider.list_entries(&zip_path, None).unwrap();
        for entry in &all_entries {
            assert!(
                !entry.path.starts_with("__MACOSX/") && entry.path != "__MACOSX",
                "list_entries should filter out __MACOSX: {}",
                entry.path
            );
        }
        assert!(all_entries.iter().any(|e| e.path == "readme.txt"));
        assert!(all_entries.iter().any(|e| e.path == "data/"));

        // 2. list_directory (root) should not contain __MACOSX
        let root_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        for entry in &root_entries {
            assert!(
                entry.name != "__MACOSX",
                "list_directory (root) should filter out __MACOSX"
            );
        }
        assert_eq!(root_entries.len(), 2); // readme.txt, data
        assert!(root_entries.iter().any(|e| e.name == "readme.txt"));
        assert!(root_entries.iter().any(|e| e.name == "data"));
    }

    #[test]
    fn test_zip_provider_utf8_flag_japanese_filename() {
        // zip クレートは非 ASCII ファイル名で UTF-8 フラグを自動で立てる。
        // この場合は name_raw() が UTF-8 バイト列を返すため、ロケールに関わらず正しく復号できる。
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("utf8.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.start_file("日本語.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let entries = provider.list_entries(&zip_path, None).unwrap();
        assert!(
            entries.iter().any(|e| e.name == "日本語.txt"),
            "UTF-8 フラグ付きの日本語ファイル名が復号されること: got {:?}",
            entries.iter().map(|e| &e.name).collect::<Vec<_>>()
        );

        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert!(root.iter().any(|e| e.name == "日本語.txt"));

        assert!(
            provider
                .exists(&zip_path, Path::new("日本語.txt"), None)
                .unwrap()
        );
    }

    #[test]
    fn test_zip_provider_cp932_encoded_filename() {
        // UTF-8 フラグなしで CP932 (Shift-JIS) でエンコードされた "日本語.txt" の固定バイト列を
        // 含む ZIP を組み立て、CP932 設定の ZipArchiveProvider が UTF-8 文字列に復号することを
        // 確認する (実行環境のロケールに依存しない)。
        use std::fs;

        // 日(0x93 0xFA) 本(0x96 0x7B) 語(0x8C 0xEA) .txt
        let cp932_name: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        #[allow(invalid_from_utf8)]
        let cp932_is_invalid_utf8 = std::str::from_utf8(cp932_name).is_err();
        assert!(
            cp932_is_invalid_utf8,
            "前提: CP932 バイト列は UTF-8 として無効"
        );

        let content: &[u8] = b"hello";
        let zip_bytes = build_legacy_zip(&[(cp932_name, content)]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp932.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::with_code_page(932);

        // list_entries
        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "日本語.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].size, content.len() as u64);

        // list_directory (root)
        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "日本語.txt");

        // exists / read_entry も復号後の名前で動作する
        assert!(
            provider
                .exists(&zip_path, Path::new("日本語.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&zip_path, Path::new("nonexistent.txt"), None)
                .unwrap()
        );

        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let read = provider
            .read_entry(&zip_path, Path::new("日本語.txt"), None)
            .expect("read_entry failed");
        assert_eq!(read, content);
    }

    /// 一覧は**書庫ごとの上書き**（#1502）を引く。
    ///
    /// 1 つの provider が複数の書庫を扱う（`main.rs` が作るのは ZIP 用に 1 インスタンスだけ）
    /// ので、上書きが**その書庫にだけ**効くことをここで押さえる。中身の同じ 2 つの書庫を
    /// 同じ provider で読み、片方だけ名前が変わることを見る——対照が無いと、上書きを全書庫へ
    /// 適用してしまう実装でも緑になる。
    ///
    /// 復号は列挙・存在確認・読み出しの 3 経路が別々にコードページを引くので、3 つとも通す。
    #[test]
    fn listing_uses_the_per_archive_override() {
        use crate::application::archive_encoding::ArchiveEncoding;
        use std::fs;
        use std::sync::Arc;

        let zip_bytes = build_legacy_zip(&[(SJIS_NIHONGO_TXT, b"hello")]);
        let temp_dir = tempfile::tempdir().unwrap();
        let overridden = temp_dir.path().join("overridden.zip");
        let untouched = temp_dir.path().join("untouched.zip");
        fs::write(&overridden, &zip_bytes).unwrap();
        fs::write(&untouched, &zip_bytes).unwrap();

        // 既定は UTF-8。CP932 は片方の書庫にだけ効かせる。
        let encoding = Arc::new(ArchiveEncoding::default());
        encoding.set_override(&overridden, Some(932));
        let provider = ZipArchiveProvider::new(encoding);

        let entries = provider
            .list_entries(&overridden, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "日本語.txt", "上書きが列挙に効いていない");

        let root = provider
            .list_directory(&overridden, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(
            root[0].name, "日本語.txt",
            "上書きが直下の列挙に効いていない"
        );

        assert!(
            provider
                .exists(&overridden, Path::new("日本語.txt"), None)
                .unwrap(),
            "上書きが存在確認に効いていない"
        );
        assert_eq!(
            provider
                .read_entry(&overridden, Path::new("日本語.txt"), None)
                .expect("read_entry failed"),
            b"hello",
            "上書きが読み出しの名前解決に効いていない"
        );

        // **対照**: 同じ provider でも、上書きしていない書庫は既定（UTF-8）のまま。
        let untouched_entries = provider
            .list_entries(&untouched, None)
            .expect("list_entries failed");
        assert_eq!(untouched_entries.len(), 1);
        assert_ne!(
            untouched_entries[0].name, "日本語.txt",
            "上書きを設定していない書庫まで CP932 で復号されている"
        );
        assert!(
            !provider
                .exists(&untouched, Path::new("日本語.txt"), None)
                .unwrap(),
            "上書きを設定していない書庫で CP932 の名前が引けている"
        );
    }

    #[test]
    fn test_zip_provider_cp437_box_drawing_filename() {
        // UTF-8 フラグなしで CP437 でエンコードされた罫線文字 0xB3 = '│' を含むファイル名の
        // 旧来の DOS-era ZIP を CP437 設定の Provider が復号できることを確認する。
        use std::fs;

        // 罫線文字 '│' (CP437 0xB3) + ".txt"
        let cp437_name: &[u8] = b"\xb3.txt";
        #[allow(invalid_from_utf8)]
        let cp437_is_invalid_utf8 = std::str::from_utf8(cp437_name).is_err();
        assert!(
            cp437_is_invalid_utf8,
            "前提: CP437 0xB3 は UTF-8 として無効"
        );

        let zip_bytes = build_legacy_zip(&[(cp437_name, b"hi")]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp437.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::with_code_page(437);

        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "│.txt");

        assert!(
            provider
                .exists(&zip_path, Path::new("│.txt"), None)
                .unwrap()
        );
    }

    /// UTF-8 フラグ OFF の書庫は、生バイト列が偶発的に妥当な UTF-8 でも設定コードページで復号する。
    /// zip 9 の `name()` はフラグを見ず UTF-8 を先に試すので、`name()` を使う移植だと
    /// 「©.txt」になって設定コードページが無視される。
    #[test]
    fn test_zip_provider_flag_off_accidental_utf8_name_uses_code_page() {
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "前提: 偶発的に妥当な UTF-8"
        );
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("accidental.zip");
        make_zip_with_raw_entry_names(&zip_path, &[(raw, b"hi")]);

        let entries = ZipArchiveProvider::with_code_page(437)
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "┬⌐.txt");
    }

    /// フラグ OFF でも Info-ZIP Unicode Path 拡張（0x7075）があれば、その UTF-8 名を使う（#2767）。
    ///
    /// 名前復号はクレートの `flags()` の UTF-8 ビットだけを見る。zip 9 は 0x7075 を採用したとき
    /// `name_raw()` を UTF-8 名へ差し替え**ビットも立てる**——この前提が崩れると、Info-ZIP 製の
    /// 「CP932 の名前＋0x7075」書庫で UTF-8 名が設定コードページで読まれて化ける。生の名前は
    /// 非 ASCII にし（ASCII なら早期 return で前提を試さない）、0x7075 の名前は CP932 の復号
    /// 結果と別物にして、どちらが採られたかを見分ける。
    #[test]
    fn test_zip_provider_unicode_path_extra_wins_over_the_code_page() {
        use crate::tests::zip_fixtures::{build_legacy_zip_with_extra, unicode_path_extra};
        use std::fs;

        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt"; // CP932 の「日本語.txt」
        let unicode = "ユニコード.txt";
        let extra = unicode_path_extra(raw, unicode);
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("upath.zip");
        fs::write(
            &zip_path,
            build_legacy_zip_with_extra(&[(raw, b"hi", &extra)]),
        )
        .unwrap();

        {
            let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
            let file = archive.by_index_raw(0).unwrap();
            assert_eq!(
                file.name_raw(),
                unicode.as_bytes(),
                "前提: クレートが 0x7075 を採用して生の名前を差し替える"
            );
            assert!(
                zip_utils::has_utf8_flag(file.flags().as_u16()),
                "前提: 0x7075 を採用したらクレートが UTF-8 ビットを立てる（ヘッダーのビットは OFF）"
            );
        }

        let entries = ZipArchiveProvider::with_code_page(932)
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, unicode);
    }

    /// ディレクトリ判定は**復号後の名前**で行う（PR#1284 レビュー P2）。
    ///
    /// CP932 の「表」は `0x95 0x5C` で 2 バイト目が `\`。`ZipFile::is_dir()` はクレートが
    /// CP437 復号した名前の末尾を見るため、このファイルを「ディレクトリ」と分類してしまう。
    /// 展開側は復号後の名前で判定する（#1283）ので、一覧側が揃っていないと同じエントリを
    /// 一覧はフォルダー・展開はファイルとして扱い、閲覧側から開けなくなる。
    #[test]
    fn entry_type_is_decided_by_the_decoded_name() {
        use std::fs;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp932-dirlike.zip");
        make_zip_with_raw_entry_names(&zip_path, &[(SJIS_HYOU, b"hyou")]);

        // 前提: クレート自身は（CP437 復号の名前が `ò\` になるので）ディレクトリだと答える。
        // ここが false なら、この検査は何も試していない。
        {
            let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
            assert!(
                archive.by_index(0).unwrap().is_dir(),
                "前提: `ZipFile::is_dir()` は CP437 復号名の末尾 `\\` を見てディレクトリと答える"
            );
        }

        let provider = ZipArchiveProvider::with_code_page(932);

        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "表");
        assert!(
            !entries[0].is_dir,
            "list_entries: 復号後の名前は `表` でディレクトリではない"
        );
        assert_eq!(entries[0].size, 4);

        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "表");
        assert!(
            !root[0].is_dir,
            "list_directory: 復号後の名前は `表` でディレクトリではない"
        );

        // ファイルとして分類する以上、中身も取り出せる。
        assert_eq!(
            provider
                .read_entry(&zip_path, Path::new("表"), None)
                .expect("read_entry failed"),
            b"hyou"
        );
    }

    #[test]
    fn test_zip_provider_last_modified_in_list_directory() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("dated.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.add_directory("subdir/", options).unwrap();
        zip.start_file("subdir/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.start_file("root.txt", options).unwrap();
        zip.write_all(b"root").unwrap();

        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    // ── 暗号化書庫（#1397）────────────────────────────────────────────────

    /// `dir/secret.txt` 1 件を AES-256 で暗号化した ZIP を作る。
    fn make_encrypted_zip(path: &Path, password: &str) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password);
        writer.start_file("dir/secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // 前提の確認: 実際に暗号化フラグが立っていること（立っていなければ何も試していない）。
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        assert!(
            archive.by_index_raw(0).unwrap().encrypted(),
            "暗号化されていない ZIP を材料にしている"
        );
    }

    /// **パスワード付き ZIP でも一覧は出る**（#1397 の回帰）。
    ///
    /// ZIP はエントリ名もサイズも中央ディレクトリに平文で持つので、鍵が無くても一覧できる。
    /// `by_index`（暗号化フラグを見て中身に触れる前にエラーを返す）で読むと、名前が読めるのに
    /// **書庫まるごと開けなく**なる。`exists` まで見るのは、そちらが偽を返すと
    /// `archive://` のパス解決が「中に何も無い」に倒れるため。
    #[test]
    fn an_encrypted_zip_still_lists_its_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let provider = ZipArchiveProvider::default();

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("鍵が無くても一覧は出るべき");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["dir/secret.txt"]
        );
        assert_eq!(entries[0].size, "Top Secret".len() as u64);

        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("鍵が無くてもディレクトリ一覧は出るべき");
        assert_eq!(
            root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["dir"]
        );

        assert!(
            provider
                .exists(&archive_path, Path::new("dir/secret.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("dir"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("missing.txt"), None)
                .unwrap()
        );
    }

    /// **中身は鍵が無ければ読めず、その旨が型で返る。**
    ///
    /// `ArchiveError` に混ぜると、呼び出し側が「鍵が足りない」と「書庫が壊れている」を
    /// 区別できず、案内も再試行も出せない。
    #[test]
    fn reading_an_encrypted_entry_without_a_key_reports_that_a_password_is_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let provider = ZipArchiveProvider::default();
        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("鍵なしで読めてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "ArchivePasswordRequired 以外で戻った: {err:?}"
        );
    }

    /// **預かっている鍵があれば、閲覧側もそれで読む。**
    ///
    /// 展開で 1 度入れた鍵がそのままプレビューにも効く、という #1397 の中心。預かり所を
    /// provider へ配り忘れると、展開はできるのに中身が見えないままになる。
    #[test]
    fn a_stored_password_lets_the_provider_read_the_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("hunter2".to_string()),
        );
        let provider = ZipArchiveProvider::default().with_password(store.clone());

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("預かっている鍵で読めるべき"),
            b"Top Secret"
        );

        // 別の書庫の鍵は使わない（預かりは書庫 1 つ単位）。
        let other = temp_dir.path().join("other.zip");
        make_encrypted_zip(&other, "hunter2");
        assert!(matches!(
            provider.read_entry(&other, Path::new("dir/secret.txt"), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **間違った鍵は「違う」として返る。** 「鍵が要る」と同じにすると、呼び出し側が
    /// 文言を出し分けられず、預かっている鍵を捨てる判断もできない。
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("wrong".to_string()),
        );
        let provider = ZipArchiveProvider::default().with_password(store);

        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("違う鍵で読めてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "ArchivePasswordIncorrect 以外で戻った: {err:?}"
        );
    }

    // ── 鍵の符号化（#2178）────────────────────────────────────────────────
    //
    // 材料の鍵は `秘密`。CP932 では `94 E9 96 A7`、UTF-8 では `E7 A7 98 E5 AF 86`。
    // provider の書庫コードページを 932 に固定するので、候補は [CP932, (この機の ACP),
    // UTF-8]——ACP が 932 なら畳まれ、932 に無い文字は無いので、どの CI 機でも 932 が先頭で
    // UTF-8 が末尾。

    const HIMITSU: &str = "秘密";
    const SJIS_HIMITSU: &[u8] = b"\x94\xe9\x96\xa7";

    /// `dir/secret.txt` 1 件を、**生のバイト列の鍵**で AES-256 暗号化した ZIP を作る。
    fn make_encrypted_zip_with_key_bytes(path: &Path, key: &[u8]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption_bytes(zip::AesMode::Aes256, key);
        writer.start_file("dir/secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();
    }

    /// 書庫コードページ 932・鍵 `key` を預けた provider。
    fn provider_with_key_932(archive_path: &Path, key: &str) -> ZipArchiveProvider {
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.to_path_buf()),
            Some(key.to_string()),
        );
        ZipArchiveProvider::with_code_page(932).with_password(store)
    }

    /// **鍵を書庫のコードページで符号化した書庫が読める。** 日本語 Windows の 7-Zip・
    /// Explorer・bsdtar が `秘密` で作る（読む）書庫はこの形（実測）。UTF-8 だけで渡す元の
    /// 実装では、正しい鍵で「パスワードが違います」になっていた。
    #[test]
    fn an_entry_whose_key_was_encoded_in_the_archive_code_page_is_readable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, SJIS_HIMITSU);
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("CP932 の鍵で読めるべき"),
            b"Top Secret"
        );
    }

    /// **UTF-8 の鍵の書庫（Unix のツール製）も読める**——コードページの候補が検証値で落ちた
    /// あと UTF-8 を試す。候補を ACP だけにすると、今まで開けていた書庫が開けなくなる。
    #[test]
    fn a_utf8_keyed_entry_is_still_readable_after_the_code_page_candidate_fails() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, HIMITSU.as_bytes());
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("UTF-8 の鍵で読めるべき"),
            b"Top Secret"
        );
    }

    /// **検証値をたまたま通った誤候補は最終回答ではない。** ZipCrypto の検証値は 1 バイトで、
    /// CP932 の候補が 1/256 で通ってしまう UTF-8 鍵の書庫を決定的に作る（fixture が探索）。
    /// 通った候補の読み出しが末尾の CRC で落ちたら次の候補（UTF-8）で読み直し、中身が
    /// 返るべき。「鍵は認証済みなので破損」で終えると、開ける書庫を「壊れている」にする。
    #[test]
    fn a_candidate_that_slips_through_the_check_byte_is_not_the_final_answer() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let prefix = zipcrypto_prefix_slipping_through(HIMITSU.as_bytes(), SJIS_HIMITSU, content);
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("slip.zip");
        std::fs::write(
            &archive_path,
            build_zipcrypto_zip(&[ZipCryptoEntry {
                name: b"secret.txt",
                content,
                password: HIMITSU.as_bytes(),
                header_prefix: prefix,
            }]),
        )
        .unwrap();
        // 前提の確認: CP932 の候補が検証値を通る（通らなければ、この材料では何も試していない）。
        {
            let mut archive =
                zip::ZipArchive::new(std::fs::File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok(),
                "CP932 の誤候補が検証値で落ちている（すり抜ける材料になっていない）"
            );
        }
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .expect("すり抜けた候補の後に UTF-8 で読めるべき"),
            content
        );
    }

    /// **どの符号化でも通らない鍵は「違う」。** 候補が増えても、最後まで検証値で落ちれば
    /// 従来どおり `ArchivePasswordIncorrect`（尋ね直しの経路に乗る）。
    #[test]
    fn a_wrong_key_in_every_encoding_is_reported_as_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, HIMITSU.as_bytes());
        let provider = provider_with_key_932(&archive_path, "秘蜜");

        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("違う鍵で読めてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "ArchivePasswordIncorrect 以外で戻った: {err:?}"
        );
    }

    /// **検証値を通った候補が末尾で落ち、残りの候補が検証値で落ちたら、返すのは末尾の失敗**
    /// （鍵は認証済みなので「違います」ではない。#1397 の規則）。CP932 の鍵で作った書庫の
    /// 本文を 1 バイト壊す: 先頭の候補（CP932）が通って CRC で落ち、UTF-8 は検証値で落ちる。
    /// 後の候補の「違います」で上書きすると、正しい鍵を入れ続ける限り尋ね直しが終わらない。
    #[test]
    fn a_corrupt_entry_read_with_an_authenticated_key_is_not_reported_as_incorrect() {
        use crate::tests::zip_fixtures::{ZipCryptoEntry, build_zipcrypto_zip};

        let content = b"Top Secret";
        let mut bytes = build_zipcrypto_zip(&[ZipCryptoEntry {
            name: b"secret.txt",
            content,
            password: SJIS_HIMITSU,
            header_prefix: [0u8; 11],
        }]);
        // ローカルヘッダー 30 + 名前 10 + 暗号化ヘッダー 12 の後が本文。最後のバイトを壊す。
        let last = 30 + 10 + 12 + content.len() - 1;
        bytes[last] ^= 0xFF;
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("corrupt.zip");
        std::fs::write(&archive_path, bytes).unwrap();
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        let err = provider
            .read_entry(&archive_path, Path::new("secret.txt"), None)
            .expect_err("壊した本文が読めてしまった");
        assert!(
            !matches!(
                err,
                AppError::ArchivePasswordIncorrect(_) | AppError::ArchivePasswordRequired(_)
            ),
            "認証済みの鍵の失敗が鍵のせいになった: {err:?}"
        );
    }

    /// **開く最中に読み口が再開し切れなければ、破損ではなく I/O として返す**（#2082 セルフ
    /// レビュー）。中央ディレクトリの読み取りで再開を使い切ると `zip` は `ZipError::Io` を
    /// 返し、文字列に潰すと「書庫が壊れている」に化ける。7z 側と同じ規則で固定する。
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_broken_archive() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"hello.txt", b"Hello")]));
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let err = match open_archive_with(source) {
            Ok(_) => panic!("読み口が失敗し続けているのに開けてしまった"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "ArchiveError ではなく Io で戻るべき: {err:?}"
        );
    }

    /// **開く最中の一過性の失敗は、開き直して再開すれば普通に開ける**（#2082）。
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"hello.txt", b"Hello")]));
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let (mut archive, _failure) =
            open_archive_with(source).expect("一過性の失敗は再開して開けるべき");
        assert_eq!(archive.len(), 1);
        assert_eq!(
            archive.by_index_raw(0).unwrap().name().unwrap(),
            "hello.txt"
        );
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// **開けた後、エントリのローカルヘッダーを読むところで読み口が再開し切れなければ、
    /// 一覧は不完全な結果や「壊れている」ではなく I/O として返す**（PR#2085 レビュー P2）。
    /// `by_index_raw` は中央ディレクトリの他にローカルヘッダーも読み口から読む。
    #[test]
    fn a_source_failure_while_reading_an_entry_header_is_reported_as_io() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let (mut archive, failure) = open_archive_with(source).expect("中央ディレクトリは読める");

        // 開けた後に予定する——MAX_RETRIES (3) を超える回数。
        for _ in 0..4 {
            scheduler.schedule_read_failure(0, 59);
        }
        let err = match entries_of(&mut archive, &failure, CP_UTF8) {
            Ok(entries) => panic!("読み口が失敗し続けているのに一覧が出た: {entries:?}"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "ArchiveError ではなく Io で戻るべき: {err:?}"
        );
    }

    /// **開けた後の一過性の失敗も、開き直して再開すれば一覧は揃う**（PR#2085 レビュー P2）。
    #[test]
    fn a_transient_failure_while_reading_an_entry_header_is_recovered() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let (mut archive, failure) = open_archive_with(source).expect("中央ディレクトリは読める");

        scheduler.schedule_read_failure(0, 59);
        let entries = entries_of(&mut archive, &failure, CP_UTF8).expect("再開して揃うべき");
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// **`exists` も読み口の失敗を `Ok(false)` に畳まず `Io` として返す**（#2127）。
    /// 畳んで `Ok(false)` を返す回帰で落ちる。
    #[test]
    fn exists_reports_a_source_failure_as_io() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let (mut archive, failure) = open_archive_with(source).expect("中央ディレクトリは読める");

        // 開けた後に予定する——MAX_RETRIES (3) を超える回数。
        for _ in 0..4 {
            scheduler.schedule_read_failure(0, 59);
        }
        let err = exists_in(&mut archive, &failure, CP_UTF8, "a.txt")
            .expect_err("読み口が失敗し続けているのに exists できてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "ArchiveError ではなく Io で戻るべき: {err:?}"
        );
    }
}
