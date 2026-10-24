//! 設定一式の書き出し / 読み込み（#1504）。
//!
//! 対象は `app_paths::data_dir()`（exe の隣）に置かれる [`ARCHIVED_FILES`] のファイル群。
//! キーバインドは `config.toml` の `[keybindings]` なので、別ファイルとしては現れない。
//!
//! # なぜ `%APPDATA%\nextfiler\` を入れないか
//!
//! 認証情報（`*.dat`）は DPAPI でユーザー / マシンに紐づいて暗号化されており、**他のマシンでは
//! 復号できない**——入れても復元できないものが入るだけになる。`known_hosts.json` と
//! `*_trusted_certs.json` は「この鍵 / この証明書を信頼すると決めた」という判断そのもので、
//! 別マシンへ黙って運ぶ性質のものではない。接続プロファイル（`connections/*.json`）は平文だが、
//! 上の 2 つと同じディレクトリの話なので、範囲を広げるかどうかは別途決める。
//!
//! # アーカイブの形
//!
//! zip で、中身は**フラット**（ディレクトリを作らない）。
//!
//! ```text
//! nextfiler-settings.toml   ← マニフェスト（形式バージョン・書き出し元・収録ファイル）
//! config.toml
//! tags.toml                 ← 無い環境では入らない
//! tab_sets.toml             ← 無い環境では入らない
//! ```
//!
//! マニフェストが無い zip は受け付けない。「設定アーカイブのつもりで選んだ zip」だけを
//! 読み込む——`config.toml` を含むだけの無関係な zip を黙って展開すると、利用者が意図しない
//! ファイルで設定を潰す。収録ファイル名は [`ARCHIVED_FILES`] との**完全一致**しか通さないので、
//! `../` を含むエントリやディレクトリ付きのエントリはここで落ちる（zip-slip）。
//!
//! # 読み込みの順序
//!
//! 1. zip を検査し、収録内容を**すべてメモリへ**読み出す（対象は数十 KB 規模）。読み口は
//!    書庫の閲覧・展開と同じ [`ArchiveSource`]（#2121）——読み込み元は利用者が選ぶ任意の
//!    パスで NAS 上でもありえ、瞬断は開き直して再開し、再開し切れなければ「zip が壊れている」
//!    ではなく I/O の失敗として返す。
//! 2. 置き換える対象を 1 世代だけ [`PREIMPORT_SUFFIX`] へ退避する。
//! 3. 一時ファイルへ書き切ってから置き換える。
//!
//! 2 が失敗したら**何も書かずに中断する**。読み込みは利用者が「今の設定を捨てて別のものに
//! する」と決めて始める操作なので、退避が取れないなら始めない方が安全側になる
//! （`ConfigRepository` の `.bak` が「save を止めない」のとは逆の判断——あちらは原本が
//! ディスクに残る通常の保存で、こちらは原本を消す操作そのもの）。
//!
//! 3 の途中で落ちた場合は**自動でロールバックしない**。復旧材料は退避した
//! `<名前>.preimport` で、これはプロジェクトの他のファイル操作（#543 / #544）と同じ方針。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or,
};

/// アーカイブに載せるファイル名。`app_paths::data_dir()` 直下の名前で、順序はこの並び。
///
/// **展開時に受理するエントリ名の集合でもある。** 対象を増やすときはここだけを触る。
pub const ARCHIVED_FILES: &[&str] = &["config.toml", "tags.toml", "tab_sets.toml"];

/// マニフェストのエントリ名。[`ARCHIVED_FILES`] と衝突しない名前にする。
pub const MANIFEST_NAME: &str = "nextfiler-settings.toml";

/// アーカイブ形式のバージョン。**構造を変えたら上げる。**
///
/// 読み込み側はこれより大きい値を拒否する（未来の形式を古いアプリが部分的に解釈すると、
/// 解釈できなかった部分が黙って落ちる）。小さい値は受け付ける——収録ファイルの中身は
/// `config.toml` 自身のスキーマ移行（`config_migration`）が面倒を見る。
pub const FORMAT_VERSION: u32 = 1;

/// 読み込み前の退避先に付けるサフィックス。`config.toml` → `config.toml.preimport`。
///
/// `.bak`（#1446）とは別にする。あちらは「起動前の内容」を 1 世代持つもので、読み込みで
/// 消費すると、設定が既定へ落ちた起動を救うための世代が無くなる。
pub const PREIMPORT_SUFFIX: &str = ".preimport";

/// 1 エントリの上限（16 MiB）。設定ファイルとして現実的な大きさを大きく超えるものは、
/// 展開してメモリへ載せる前に落とす。
const MAX_ENTRY_SIZE: u64 = 16 * 1024 * 1024;

/// 書き出し / 読み込みの失敗。
///
/// 利用者へ出す文言は presentation 側がバリアントごとに i18n で組む。ここでは
/// ログに残せる説明だけを持つ。
#[derive(Debug, thiserror::Error)]
pub enum SettingsArchiveError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("zip error: {0}")]
    Zip(String),
    /// 書き出す設定ファイルが 1 つも無い。
    #[error("no settings files found in {0}")]
    NothingToExport(PathBuf),
    /// 書き出し先が保全対象の設定ファイルそのもの。**原本には触れていない。**
    #[error("refusing to export onto a settings file: {0}")]
    DestinationIsSettingsFile(PathBuf),
    /// アーカイブに入っている設定ファイルを、実際の読み手が読めない。
    #[error("{name} in the archive cannot be read by this build")]
    UnreadableContent { name: String },
    /// マニフェストが無い＝NextFiler の設定アーカイブではない。
    #[error("not a NextFiler settings archive: {MANIFEST_NAME} is missing")]
    NotSettingsArchive,
    /// マニフェストが壊れている / 収録ファイルの一覧が実体と食い違う。
    #[error("broken manifest: {0}")]
    BrokenManifest(String),
    /// この版が読めない形式バージョン。
    #[error("unsupported format version {found} (this build supports up to {supported})")]
    UnsupportedFormat { found: u32, supported: u32 },
    /// 想定していないエントリが入っている（`../` 付き・ディレクトリ・無関係なファイル）。
    #[error("unexpected entry in archive: {0}")]
    UnexpectedEntry(String),
    /// エントリが大きすぎる。
    #[error("entry {name} is too large ({size} bytes)")]
    EntryTooLarge { name: String, size: u64 },
    /// 退避が取れなかった。**原本には触れていない。**
    #[error("failed to preserve {path} before import: {source}")]
    BackupFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

type Result<T> = std::result::Result<T, SettingsArchiveError>;

fn io_err(path: &Path, source: std::io::Error) -> SettingsArchiveError {
    SettingsArchiveError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn zip_err(e: impl std::fmt::Display) -> SettingsArchiveError {
    SettingsArchiveError::Zip(e.to_string())
}

/// `zip` の失敗を、**読み口の記録を先に見てから** [`zip_err`] へ落とす
/// （`zip_provider::open_archive_with` と同じ規則。#2121）。読み口が再開を使い切ると `zip` は
/// その I/O 失敗を `ZipError::Io` に包んで返し、文字列に潰すと NAS の瞬断が「設定アーカイブ
/// として読めない（選び直す）」に化ける。記録があれば出所は環境側なので [`SettingsArchiveError::Io`]。
fn zip_or_io(
    archive_path: &Path,
    failure: &SourceFailure,
    e: zip::result::ZipError,
) -> SettingsArchiveError {
    failure_or(failure, e, |io| io_err(archive_path, io), zip_err)
}

/// マニフェストの中身。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// アーカイブ形式のバージョン（[`FORMAT_VERSION`]）。
    pub format_version: u32,
    /// 書き出したアプリのバージョン。読み込み側は表示にしか使わない。
    pub app_version: String,
    /// 書き出した日時（呼び出し側が渡した文字列をそのまま持つ）。
    pub exported_at: String,
    /// 収録した設定ファイル名。実体のエントリと一致していなければ読み込みを拒否する。
    pub files: Vec<String>,
}

/// 書き出しの結果。
#[derive(Debug, Clone)]
pub struct ExportSummary {
    /// 実際にアーカイブへ入れたファイル名。
    pub files: Vec<String>,
}

/// 読み込みの結果。
#[derive(Debug, Clone)]
pub struct ImportSummary {
    /// 実際に置き換えたファイル名。
    pub files: Vec<String>,
}

/// `data_dir` 直下の設定ファイルを `archive_path` へ書き出す。
///
/// 実在するものだけを入れる（`tags.toml` はタグを 1 つも付けていない環境には無い）。
/// 1 つも無ければ [`SettingsArchiveError::NothingToExport`] で、空のアーカイブは作らない。
///
/// `app_version` / `exported_at` を引数で受けるのは、この関数を時計とビルド情報から
/// 切り離してテストできるようにするため。
pub fn export(
    data_dir: &Path,
    archive_path: &Path,
    app_version: &str,
    exported_at: &str,
) -> Result<ExportSummary> {
    // **書き出し先が保全対象そのものだったら、読む前に断る。** 出力は `File::create` で
    // 始まる＝宛先を truncate するので、`data_dir/config.toml` を選ばれると
    // 「設定を控える操作」が現用の設定を zip で潰す。保存ダイアログのフィルターと
    // `SetDefaultExtension` は、利用者が明示的に別の名前を打つことまでは防がない。
    reject_protected_destination(data_dir, archive_path)?;

    let mut payloads: Vec<(&str, Vec<u8>)> = Vec::new();
    for name in ARCHIVED_FILES {
        let path = data_dir.join(name);
        match fs::read(&path) {
            Ok(bytes) => payloads.push((name, bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err(&path, e)),
        }
    }
    if payloads.is_empty() {
        return Err(SettingsArchiveError::NothingToExport(
            data_dir.to_path_buf(),
        ));
    }

    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        app_version: app_version.to_string(),
        exported_at: exported_at.to_string(),
        files: payloads.iter().map(|(n, _)| (*n).to_string()).collect(),
    };
    let manifest_toml = toml::to_string(&manifest)
        .map_err(|e| SettingsArchiveError::BrokenManifest(e.to_string()))?;

    let file = fs::File::create(archive_path).map_err(|e| io_err(archive_path, e))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    zip.start_file(MANIFEST_NAME, options).map_err(zip_err)?;
    zip.write_all(manifest_toml.as_bytes())
        .map_err(|e| io_err(archive_path, e))?;
    for (name, bytes) in &payloads {
        zip.start_file(*name, options).map_err(zip_err)?;
        zip.write_all(bytes).map_err(|e| io_err(archive_path, e))?;
    }
    zip.finish().map_err(zip_err)?;

    Ok(ExportSummary {
        files: manifest.files,
    })
}

/// 書き出し先が保全対象のファイルそのものなら拒否する。
///
/// 守るのは `data_dir` 直下の [`ARCHIVED_FILES`] と、その読み込み前の退避
/// （[`PREIMPORT_SUFFIX`]）——どれも「失うと戻せないもの」で、かつこのモジュールが
/// 名前を決めているもの。`ConfigRepository` の `.bak` / `.invalid` はあちらが名付けており、
/// ここで文字列を写すと**片方だけ変わったときに黙って守れなくなる**ので入れない。
///
/// 比較は「同じディレクトリか」＋「同じ名前か」で行う。宛先はまだ存在しないので
/// `canonicalize` は宛先そのものには使えない——親ディレクトリだけを正規化して突き合わせる
/// （`.\target\debug\config.toml` のような相対表記や、大文字小文字違いを取りこぼさないため）。
fn reject_protected_destination(data_dir: &Path, archive_path: &Path) -> Result<()> {
    let Some(name) = archive_path.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    let protected = ARCHIVED_FILES.iter().any(|f| {
        name.eq_ignore_ascii_case(f) || name.eq_ignore_ascii_case(&format!("{f}{PREIMPORT_SUFFIX}"))
    });
    if !protected {
        return Ok(());
    }
    // 名前が一致しても、別のディレクトリなら関係ない。親を正規化して比べる。
    // 正規化できない（親が無い等）ときは**名前一致だけで拒否する**——書き出し先は
    // 利用者が選び直せるが、潰した設定は戻せない。
    let same_dir = match (
        archive_path.parent().map(fs::canonicalize),
        fs::canonicalize(data_dir),
    ) {
        (Some(Ok(dest_dir)), Ok(data)) => dest_dir == data,
        _ => true,
    };
    if same_dir {
        return Err(SettingsArchiveError::DestinationIsSettingsFile(
            archive_path.to_path_buf(),
        ));
    }
    Ok(())
}

/// 検証を通ったアーカイブの中身。
struct ValidatedArchive {
    manifest: Manifest,
    /// 収録ファイル（ファイル名, 中身）。マニフェストの `files` と同じ並び。
    payloads: Vec<(String, Vec<u8>)>,
}

/// アーカイブを検査してマニフェストを返す（ファイルは書き換えない）。
///
/// [`import`] が行う検証と同じものを、読み込みを実行する前の確認に使えるよう切り出したもの。
pub fn inspect(archive_path: &Path) -> Result<Manifest> {
    read_validated(archive_path).map(|validated| validated.manifest)
}

/// アーカイブの中身を `data_dir` へ展開する。
///
/// 置き換える前に 1 世代だけ [`PREIMPORT_SUFFIX`] へ退避する。退避に失敗したら
/// **1 ファイルも書かずに**中断する。
pub fn import(archive_path: &Path, data_dir: &Path) -> Result<ImportSummary> {
    let ValidatedArchive { manifest, payloads } = read_validated(archive_path)?;

    // 退避を先に全部済ませる。1 つでも取れなければ、まだ何も書いていないうちに戻る。
    for (name, _) in &payloads {
        let target = data_dir.join(name);
        back_up_before_replace(&target)?;
    }

    for (name, bytes) in &payloads {
        let target = data_dir.join(name);
        replace_atomically(&target, bytes)?;
    }

    Ok(ImportSummary {
        files: manifest.files,
    })
}

/// アーカイブを開いて検証し、マニフェストと収録ファイルの中身を返す。
///
/// 検証はここ 1 か所に置く——[`inspect`] と [`import`] で別々に書くと、片方だけが緩む。
///
/// 読み口は [`ArchiveSource`]（#2121）。`cancel` は渡さない——読み込みは UI スレッドで同期に
/// 呼ばれ、止める口が無い。再開待ちは **read / seek 1 回につき**最長 1 秒 × MAX_RETRIES で、
/// 全体ではその op 数（中央ディレクトリ＋エントリごとのローカルヘッダーと本文で十数回）に
/// 比例する。NAS が瞬断を繰り返す状態では UI がその分止まるが、それは従来「即失敗で
/// 選び直す文言」だった経路が再開できるようになった代償で、設定 zip は小さく利用者が
/// 明示的に始める操作なので受け入れる（ワーカーへ逃がすなら `inspect` / `import` の
/// 呼び出し側ごと動かす別の話）。
fn read_validated(archive_path: &Path) -> Result<ValidatedArchive> {
    let source = ArchiveSource::open(archive_path, None).map_err(|e| io_err(archive_path, e))?;
    read_validated_from(archive_path, source)
}

/// 開いた読み口から検証する本体。読み口を差し替えたテストから呼べるよう、開く処理とは
/// 分けてある。`archive_path` はエラーに載せる表示用。
fn read_validated_from<O: SourceOpener>(
    archive_path: &Path,
    source: ArchiveSource<'_, O>,
) -> Result<ValidatedArchive> {
    // 読み口の記録は zip の失敗より先に見る。中央ディレクトリ（`ZipArchive::new`）も
    // 各エントリのローカルヘッダー（`by_index`）も読み口から読むので、どちらで再開を
    // 使い切っても `ZipError::Io` で来る。
    let failure = source.failure();
    let mut archive =
        zip::ZipArchive::new(source).map_err(|e| zip_or_io(archive_path, &failure, e))?;

    let mut manifest_src: Option<String> = None;
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::new();

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| zip_or_io(archive_path, &failure, e))?;
        let name = entry
            .name()
            .map_err(|e| zip_or_io(archive_path, &failure, e))?
            .to_string();
        // 受理するのはマニフェストと `ARCHIVED_FILES` の**完全一致**だけ。ディレクトリ・
        // `../` 付き・無関係なファイルはすべてここで落ちる。
        let is_known = name == MANIFEST_NAME || ARCHIVED_FILES.contains(&name.as_str());
        if !is_known {
            return Err(SettingsArchiveError::UnexpectedEntry(name));
        }
        // 上限は**実際に読んだ量**で判定する。`ZipFile::size()` はヘッダーの申告値で、
        // 申告と実体が食い違うアーカイブは作れるので、それだけを見る検査は素通りする。
        // `take` で上限 + 1 バイトまでに切り、超えた時点で落とす。
        let mut bytes = Vec::new();
        // 本文の失敗は `io::Error` のまま来る（zip / flate2 は下層の失敗を包まず素通しする）
        // ので、読み口の記録を見る必要が無い。記録を先に見るのは `zip` が `ZipError` に
        // 包み直す `ZipArchive::new` / `by_index` の側（`zip_or_io`）。
        entry
            .take(MAX_ENTRY_SIZE + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_err(archive_path, e))?;
        if bytes.len() as u64 > MAX_ENTRY_SIZE {
            return Err(SettingsArchiveError::EntryTooLarge {
                name,
                size: bytes.len() as u64,
            });
        }
        if name == MANIFEST_NAME {
            manifest_src = Some(String::from_utf8_lossy(&bytes).into_owned());
        } else {
            payloads.push((name, bytes));
        }
    }

    let Some(src) = manifest_src else {
        return Err(SettingsArchiveError::NotSettingsArchive);
    };
    let manifest: Manifest =
        toml::from_str(&src).map_err(|e| SettingsArchiveError::BrokenManifest(e.to_string()))?;
    if manifest.format_version > FORMAT_VERSION {
        return Err(SettingsArchiveError::UnsupportedFormat {
            found: manifest.format_version,
            supported: FORMAT_VERSION,
        });
    }
    // マニフェストの一覧と実体を突き合わせる。手で作った / 途中で欠けたアーカイブを
    // 「書いてあるものは入っている」前提で展開しないため。
    //
    // **並び順は見ない。** 収録の順序に意味は無く、zip ツールで開いて保存し直しただけで
    // エントリの並びは変わる（実機検証で踏んだ）。見るのは「書いてある集合と入っている集合が
    // 同じか」だけ。
    let mut listed: Vec<&str> = manifest.files.iter().map(String::as_str).collect();
    let mut present: Vec<&str> = payloads.iter().map(|(n, _)| n.as_str()).collect();
    listed.sort_unstable();
    present.sort_unstable();
    if listed != present {
        return Err(SettingsArchiveError::BrokenManifest(format!(
            "manifest lists {listed:?} but the archive contains {present:?}"
        )));
    }
    if payloads.is_empty() {
        return Err(SettingsArchiveError::BrokenManifest(
            "the archive contains no settings files".to_string(),
        ));
    }
    for (name, bytes) in &payloads {
        ensure_readable(name, bytes)?;
    }

    Ok(ValidatedArchive { manifest, payloads })
}

/// 収録ファイルが**実際の読み手で読めること**を確かめる。
///
/// zip の形・名前・大きさだけを見て置き換えると、壊れた `config.toml` を持つアーカイブが
/// 「読み込みました」という成功メッセージのまま通る。その直後に
/// [`ConfigRepository::load`](super::config_repository::ConfigRepository) が既定値へ潰し
/// （起動時と違い、読めなかった原本を退避する経路も通らない）、UI は既定へ落ち、
/// 次の保存が持ち込んだ内容を既定値で上書きする。**置き換える前に落とす。**
///
/// 判定は `toml` を自前で叩き直すのではなく、**このファイルを実際に読むリポジトリ**へ
/// 一時ファイルとして食わせて行う。移行（`config_migration`）もスキーマも本番と同じ経路を
/// 通るので、片方だけが緩む余地が無い。
fn ensure_readable(name: &str, bytes: &[u8]) -> Result<()> {
    let dir = tempfile::tempdir().map_err(|e| io_err(Path::new(name), e))?;
    let probe = dir.path().join(name);
    fs::write(&probe, bytes).map_err(|e| io_err(&probe, e))?;

    let unreadable = match name {
        "config.toml" => {
            let repo = super::config_repository::ConfigRepository::new(&probe);
            let (_, failure) = repo.load_reporting();
            failure.is_some()
        }
        "tags.toml" => {
            let repo = super::tag_repository::TagRepository::new(&probe);
            let (_, failure) = repo.load();
            failure.is_some()
        }
        "tab_sets.toml" => {
            let repo = super::tab_set_repository::TabSetRepository::new(&probe);
            let (_, failure) = repo.load();
            failure.is_some()
        }
        // `ARCHIVED_FILES` を増やしたのに読み手を書き忘れたら、そこだけ無検証で通ってしまう。
        // 素通しせず落とす（`every_archived_file_has_a_reader` が先に落とす）。
        other => {
            return Err(SettingsArchiveError::UnreadableContent {
                name: other.to_string(),
            });
        }
    };
    if unreadable {
        return Err(SettingsArchiveError::UnreadableContent {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// 置き換える前に `<path><PREIMPORT_SUFFIX>` へ 1 世代退避する。
///
/// 対象が無い（初めて設定を持ち込む環境）なら退避するものが無いので何もしない。失敗は
/// [`SettingsArchiveError::BackupFailed`] で、呼び出し側は**まだ何も書いていない**。
fn back_up_before_replace(path: &Path) -> Result<()> {
    let current = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(SettingsArchiveError::BackupFailed {
                path: path.to_path_buf(),
                source: e,
            });
        }
    };
    // `set_extension` ではなく `OsString::push` なのは `config.toml` の `.toml` を落とさない
    // ため（`config.toml.preimport` であって `config.preimport` ではない）。非 UTF-8 のパスでも
    // 壊れないよう `OsString` のまま組み立てる。`ConfigRepository::sibling_with_suffix` と同じ形。
    let mut name = path.to_path_buf().into_os_string();
    name.push(PREIMPORT_SUFFIX);
    let backup = PathBuf::from(name);
    write_atomically(&backup, &current).map_err(|e| SettingsArchiveError::BackupFailed {
        path: path.to_path_buf(),
        source: e,
    })
}

/// 一時ファイルへ書き切ってから `path` を置き換える。
fn replace_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomically(path, bytes).map_err(|e| io_err(path, e))
}

/// `path` と同じディレクトリの一時ファイルへ書き、`sync_all` してから置き換える。
///
/// `TagRepository::save` と同じ手順。直接 truncate して書き直すと、途中で落ちたときに
/// 空か途中までのファイルだけが残る。同一ディレクトリの一時ファイルを使うのは、別ボリューム
/// だと置き換えがコピーになって原子性が崩れるため。
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) {
        fs::write(dir.join(name), body).expect("テスト用ファイルを書けない");
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).expect("読めない")
    }

    /// 両方のファイルが在る環境で書き出し、別のディレクトリへ読み込むと同じ内容が復元される。
    #[test]
    fn round_trip_restores_both_files() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"ja\"\n",
        );
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");

        let summary = export(src.path(), &archive, "9.9.9", "2026-08-13T00:00:00+09:00").unwrap();
        assert_eq!(summary.files, vec!["config.toml", "tags.toml"]);

        let dst = tempfile::tempdir().unwrap();
        let imported = import(&archive, dst.path()).unwrap();
        assert_eq!(imported.files, vec!["config.toml", "tags.toml"]);
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nlanguage = \"ja\"\n"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n");
    }

    /// `tab_sets.toml` を含む 3 ファイルすべてが書き出し→読み込みで往復する。
    #[test]
    fn round_trip_restores_all_three_files_including_tab_sets() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"ja\"\n",
        );
        write(src.path(), "tags.toml", "version = 1\n");
        write(src.path(), "tab_sets.toml", "version = 1\n");
        let archive = src.path().join("out.zip");

        let summary = export(src.path(), &archive, "9.9.9", "2026-09-26T00:00:00+09:00").unwrap();
        assert_eq!(
            summary.files,
            vec!["config.toml", "tags.toml", "tab_sets.toml"]
        );

        let dst = tempfile::tempdir().unwrap();
        let imported = import(&archive, dst.path()).unwrap();
        assert_eq!(
            imported.files,
            vec!["config.toml", "tags.toml", "tab_sets.toml"]
        );
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nlanguage = \"ja\"\n"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n");
        assert_eq!(read(dst.path(), "tab_sets.toml"), "version = 1\n");
    }

    /// マニフェストは形式バージョン・アプリバージョン・日時・収録一覧を持つ。
    #[test]
    fn manifest_records_provenance() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "1.2.3", "2026-08-13T12:00:00+09:00").unwrap();

        let manifest = inspect(&archive).unwrap();
        assert_eq!(manifest.format_version, FORMAT_VERSION);
        assert_eq!(manifest.app_version, "1.2.3");
        assert_eq!(manifest.exported_at, "2026-08-13T12:00:00+09:00");
        assert_eq!(manifest.files, vec!["config.toml"]);
    }

    /// `tags.toml` が無い環境でも書き出せ、読み込み先の `tags.toml` は触られない。
    ///
    /// 「入っていないファイルは既定へ戻す」にすると、タグを使っていないマシンの設定を
    /// 持ち込んだだけでタグが全部消える。
    #[test]
    fn missing_tags_file_is_neither_exported_nor_cleared() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let archive = src.path().join("out.zip");
        let summary = export(src.path(), &archive, "9.9.9", "t").unwrap();
        assert_eq!(summary.files, vec!["config.toml"]);

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 2\n");
        write(dst.path(), "tags.toml", "version = 1\n# 手元のタグ\n");
        import(&archive, dst.path()).unwrap();
        assert_eq!(read(dst.path(), "config.toml"), "version = 3\n");
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n# 手元のタグ\n");
    }

    /// 設定ファイルが 1 つも無いディレクトリからは書き出さない（空のアーカイブを作らない）。
    #[test]
    fn export_refuses_when_there_is_nothing_to_export() {
        let src = tempfile::tempdir().unwrap();
        let archive = src.path().join("out.zip");
        assert!(matches!(
            export(src.path(), &archive, "9.9.9", "t"),
            Err(SettingsArchiveError::NothingToExport(_))
        ));
        assert!(!archive.exists(), "空のアーカイブを作ってはいけない");
    }

    /// 置き換える前の内容が `.preimport` に 1 世代残る。
    #[test]
    fn import_preserves_the_previous_contents() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        import(&archive, dst.path()).unwrap();

        assert_eq!(read(dst.path(), "config.toml"), "version = 3\nnew = true\n");
        assert_eq!(
            read(dst.path(), "config.toml.preimport"),
            "version = 3\nold = true\n",
            "読み込み前の内容が退避されていない"
        );
    }

    /// 退避が取れないときは**1 ファイルも書かずに**中断する。
    ///
    /// 退避先をディレクトリで塞いで再現する。塞ぐのは**後から処理される `tags.toml`** 側で、
    /// 見るのは**先に処理される `config.toml`** が無傷であること——退避を「1 ファイルずつ
    /// 取ってすぐ書く」形にすると、`config.toml` だけが置き換わったところで中断する。
    /// 先頭のファイルを塞ぐテストでは、どちらの順序でも同じ結果になるので差が出ない。
    #[test]
    fn failed_backup_aborts_before_writing_anything() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        write(src.path(), "tags.toml", "version = 1\nnew = true\n");
        let archive = src.path().join("out.zip");
        let summary = export(src.path(), &archive, "9.9.9", "t").unwrap();
        assert_eq!(
            summary.files,
            vec!["config.toml", "tags.toml"],
            "この検証は config.toml が先に処理されることに依存している"
        );

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        write(dst.path(), "tags.toml", "version = 1\nold = true\n");
        fs::create_dir(dst.path().join(format!("tags.toml{PREIMPORT_SUFFIX}"))).unwrap();

        assert!(matches!(
            import(&archive, dst.path()),
            Err(SettingsArchiveError::BackupFailed { .. })
        ));
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nold = true\n",
            "後続の退避が失敗したのに、先頭のファイルが置き換わっている"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\nold = true\n");
    }

    /// マニフェストの無い zip は、設定ファイルが入っていても受け付けない。
    #[test]
    fn plain_zip_without_manifest_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("plain.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file("config.toml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"version = 3\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::NotSettingsArchive)
        ));
    }

    /// 想定外のエントリ（`../` 付き・ディレクトリ・無関係なファイル）は 1 つでもあれば拒否する。
    ///
    /// 「知らないエントリは読み飛ばす」にすると、`../` 付きのエントリを持つアーカイブを
    /// 「無害な部分だけ展開した」と見なして受け入れてしまう。
    #[test]
    fn unexpected_entries_are_rejected() {
        for bad in [
            "../evil.toml",
            "sub/config.toml",
            "readme.txt",
            "config.toml.preimport",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("bad.zip");
            let options = zip::write::SimpleFileOptions::default();
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            zip.start_file(MANIFEST_NAME, options).unwrap();
            zip.write_all(
                toml::to_string(&Manifest {
                    format_version: FORMAT_VERSION,
                    app_version: "9.9.9".into(),
                    exported_at: "t".into(),
                    files: vec!["config.toml".into()],
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            zip.start_file("config.toml", options).unwrap();
            zip.write_all(b"version = 3\n").unwrap();
            zip.start_file(bad, options).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();

            let dst = tempfile::tempdir().unwrap();
            assert!(
                matches!(
                    import(&archive, dst.path()),
                    Err(SettingsArchiveError::UnexpectedEntry(_))
                ),
                "エントリ `{bad}` を持つアーカイブが拒否されていない"
            );
            assert!(
                fs::read_dir(dst.path()).unwrap().next().is_none(),
                "拒否したのに `{bad}` の展開先へ何か書かれている"
            );
        }
    }

    /// この版より新しい形式バージョンは拒否する。
    #[test]
    fn newer_format_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("future.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION + 1,
                app_version: "99.0.0".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"version = 99\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::UnsupportedFormat {
                found,
                supported: FORMAT_VERSION,
            }) if found == FORMAT_VERSION + 1
        ));
    }

    /// マニフェストの一覧と実体が食い違うアーカイブは拒否する。
    #[test]
    fn manifest_listing_must_match_the_entries() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("mismatch.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into(), "tags.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"version = 3\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::BrokenManifest(_))
        ));
    }

    /// 上限を超える大きさのエントリは拒否する（展開してメモリへ載せない）。
    ///
    /// 判定は**実際に読んだ量**で行う。`ZipFile::size()` の申告値だけを見る検査は、
    /// 申告と実体が食い違うアーカイブを素通しする。
    #[test]
    fn oversized_entry_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("huge.zip");
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        // 上限 + 1 バイト。0 の並びなので圧縮後は数 KB に収まる。
        zip.write_all(&vec![0u8; (MAX_ENTRY_SIZE + 1) as usize])
            .unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::EntryTooLarge { .. })
        ));
    }

    /// 収録の順序が違うだけのアーカイブは受け入れる。
    ///
    /// zip ツールで開いて保存し直すとエントリの並びは変わる（実機検証で踏んだ）。順序に
    /// 意味は無いので、そこで弾くと「中身は正しいのに読めない」アーカイブが生まれる。
    #[test]
    fn entry_order_does_not_matter() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        // 収録ファイルだけ並びを入れ替えて組み直す（中身は同じ）。
        let reordered = src.path().join("reordered.zip");
        {
            let mut input = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
            let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
            for i in 0..input.len() {
                let mut e = input.by_index(i).unwrap();
                let name = e.name().unwrap().to_string();
                let mut bytes = Vec::new();
                e.read_to_end(&mut bytes).unwrap();
                entries.push((name, bytes));
            }
            entries.reverse();
            let mut out = zip::ZipWriter::new(fs::File::create(&reordered).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            for (name, bytes) in &entries {
                out.start_file(name, options).unwrap();
                out.write_all(bytes).unwrap();
            }
            out.finish().unwrap();
        }

        inspect(&reordered).expect("並びが違うだけのアーカイブを拒否している");
    }

    /// 設定ファイルを 1 つも持たないアーカイブ（マニフェストだけ）は拒否する。
    #[test]
    fn manifest_only_archive_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("empty.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec![],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::BrokenManifest(_))
        ));
    }

    /// zip ですらないファイルを選んでも、そこで止まる。
    #[test]
    fn non_zip_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "これは zip ではない").unwrap();
        assert!(matches!(inspect(&path), Err(SettingsArchiveError::Zip(_))));
    }

    /// 検査（`inspect`）はファイルを 1 つも書き換えない。
    #[test]
    fn inspect_does_not_touch_the_data_dir() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        inspect(&archive).unwrap();
        assert_eq!(read(dst.path(), "config.toml"), "version = 3\nold = true\n");
        assert!(!dst.path().join("config.toml.preimport").exists());
    }

    /// 書き出し先に現用の設定ファイルそのものを選ぶことはできない。
    ///
    /// 出力は `File::create` で始まる＝宛先を truncate するので、防がないと
    /// 「設定を控える操作」が控えたかった当のファイルを zip で潰す。読み込み前の退避
    /// （`.preimport`）も同じ理由で守る。
    #[test]
    fn export_refuses_to_overwrite_a_settings_file() {
        for name in ["config.toml", "tags.toml", "config.toml.preimport"] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), "config.toml", "version = 3\nkeep = true\n");
            write(dir.path(), "tags.toml", "version = 1\n");
            write(
                dir.path(),
                "config.toml.preimport",
                "version = 3\nold = true\n",
            );

            let dest = dir.path().join(name);
            assert!(
                matches!(
                    export(dir.path(), &dest, "9.9.9", "t"),
                    Err(SettingsArchiveError::DestinationIsSettingsFile(_))
                ),
                "`{name}` への書き出しが拒否されていない"
            );
            assert_eq!(
                read(dir.path(), "config.toml"),
                "version = 3\nkeep = true\n",
                "`{name}` を宛先にした書き出しが現用の設定を壊した"
            );
            assert_eq!(read(dir.path(), "tags.toml"), "version = 1\n");
            assert_eq!(
                read(dir.path(), "config.toml.preimport"),
                "version = 3\nold = true\n"
            );
        }
    }

    /// 同じ名前でも、別のディレクトリなら書き出せる。
    ///
    /// 名前だけで拒否すると、`config.toml` という名前の控えを**別の場所へ**作ることまで
    /// 塞いでしまう（守りたいのは `data_dir` の実体だけ）。
    #[test]
    fn export_allows_the_same_name_in_another_directory() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let elsewhere = tempfile::tempdir().unwrap();
        let dest = elsewhere.path().join("config.toml");
        export(src.path(), &dest, "9.9.9", "t").expect("別ディレクトリなら書き出せる");
        assert!(dest.exists());
        assert_eq!(read(src.path(), "config.toml"), "version = 3\n");
    }

    /// 中身が読めないアーカイブは、置き換える前に落とす。
    ///
    /// zip として正しくても、`config.toml` が壊れていれば読み込み後に設定が既定へ落ちる
    /// （しかも成功メッセージは出る）。**1 ファイルも書かずに**失敗すること、
    /// 退避も作られないことまで見る。
    #[test]
    fn archive_with_unreadable_contents_is_rejected_before_replacing() {
        for (broken, body) in [
            ("config.toml", "this is not = = toml"),
            ("tags.toml", "version = [broken"),
        ] {
            let src = tempfile::tempdir().unwrap();
            write(src.path(), "config.toml", "version = 3\n");
            write(src.path(), "tags.toml", "version = 1\n");
            let archive = src.path().join("out.zip");
            export(src.path(), &archive, "9.9.9", "t").unwrap();
            // 書き出した後で 1 ファイルだけ壊した zip を組み直す。
            let broken_archive = src.path().join("broken.zip");
            rebuild_with_replacement(&archive, &broken_archive, broken, body);

            let dst = tempfile::tempdir().unwrap();
            write(dst.path(), "config.toml", "version = 3\nold = true\n");
            write(dst.path(), "tags.toml", "version = 1\nold = true\n");

            assert!(
                matches!(
                    inspect(&broken_archive),
                    Err(SettingsArchiveError::UnreadableContent { .. })
                ),
                "`{broken}` が壊れたアーカイブを検査が通してしまう"
            );
            assert!(matches!(
                import(&broken_archive, dst.path()),
                Err(SettingsArchiveError::UnreadableContent { .. })
            ));
            assert_eq!(read(dst.path(), "config.toml"), "version = 3\nold = true\n");
            assert_eq!(read(dst.path(), "tags.toml"), "version = 1\nold = true\n");
            assert!(
                !dst.path().join("config.toml.preimport").exists(),
                "拒否したのに退避が作られている"
            );
        }
    }

    /// アーカイブを読み直し、`name` の中身だけ差し替えて別の zip として書く。
    fn rebuild_with_replacement(src: &Path, dest: &Path, name: &str, body: &str) {
        let mut archive = zip::ZipArchive::new(fs::File::open(src).unwrap()).unwrap();
        let mut out = zip::ZipWriter::new(fs::File::create(dest).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            let entry_name = entry.name().unwrap().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            out.start_file(&entry_name, options).unwrap();
            if entry_name == name {
                out.write_all(body.as_bytes()).unwrap();
            } else {
                out.write_all(&bytes).unwrap();
            }
        }
        out.finish().unwrap();
    }

    /// 収録対象すべてに読み手がいる。
    ///
    /// [`ARCHIVED_FILES`] を増やして [`ensure_readable`] の分岐を書き忘れると、
    /// そのファイルだけ無検証で置き換わる——ここで先に落とす。
    #[test]
    fn every_archived_file_has_a_reader() {
        for name in ARCHIVED_FILES {
            // 空の TOML はどちらのリポジトリでも「読める」（全キー既定）。読み手が
            // 無いファイルだけが `UnreadableContent` になる。
            assert!(
                ensure_readable(name, b"").is_ok(),
                "`{name}` に対応する読み手が `ensure_readable` に無い"
            );
        }
    }

    /// 収録対象の一覧は `app_paths` が導出するファイル名と同じもの。
    ///
    /// 置き場所の定義（#1317）と書き出す対象がずれると、「設定を書き出したのに実際に読まれる
    /// ファイルは別」という食い違いが黙って入る。
    #[test]
    fn archived_files_match_app_paths() {
        use crate::infrastructure::app_paths;
        let names: Vec<String> = [
            app_paths::config_file(),
            app_paths::tags_file(),
            app_paths::tab_sets_file(),
        ]
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
        assert_eq!(names, ARCHIVED_FILES);
    }

    // ---- 読み口（ArchiveSource）の失敗の分類（#2121） ----

    /// `export` で作った本物の設定アーカイブのバイト列を、失敗を予定できる読み口に載せる。
    fn exported_archive_bytes() -> Vec<u8> {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "2026-09-17T00:00:00+09:00").unwrap();
        fs::read(&archive).unwrap()
    }

    /// **開く最中に読み口が再開し切れなければ、「設定アーカイブとして読めない」ではなく
    /// I/O として返す**（#2121）。中央ディレクトリの読み取りで再開を使い切ると `zip` は
    /// `ZipError::Io` を返し、`zip_err` で文字列に潰すと NAS の瞬断が「選び直す」に化ける
    /// （presentation は `Zip` を `NotSettingsArchive` と同じ文言にまとめている）。
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_broken_archive() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(exported_archive_bytes());
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let shown = Path::new(r"\\nas\share\settings.zip");

        let err = match read_validated_from(shown, source) {
            Ok(_) => panic!("読み口が失敗し続けているのに開けてしまった"),
            Err(e) => e,
        };
        match &err {
            SettingsArchiveError::Io { path, source } => {
                assert_eq!(path, shown);
                assert_eq!(source.raw_os_error(), Some(59));
            }
            other => panic!("Zip ではなく Io で戻るべき: {other:?}"),
        }
    }

    /// **開く最中の一過性の失敗は、開き直して再開すれば普通に読める**（#2121）。
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(exported_archive_bytes());
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let validated = read_validated_from(Path::new("settings.zip"), source)
            .expect("一過性の失敗は再開して読めるべき");
        assert_eq!(validated.manifest.files, vec!["config.toml", "tags.toml"]);
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// **開けた後、エントリのローカルヘッダーを読むところで読み口が再開し切れなくても
    /// I/O として返す**（#2121）。`by_index` は中央ディレクトリの他にローカルヘッダーも
    /// 読み口から読む。ローカルヘッダーは先頭・中央ディレクトリは末尾なので位置では
    /// 狙えず（`at_or_after` は「その位置以上」）、`ZipArchive::new` が使う read の回数を
    /// 先に測って「その次の read から」落とす（#2088 と同じ手）。
    #[test]
    fn a_source_failure_while_reading_an_entry_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let bytes = exported_archive_bytes();

        // 校正: `ZipArchive::new` が読み口を何回 read するか。`by_index(0)` がその後に
        // 少なくとも 1 回 read することも確かめる——そうでなければ「次の read」は
        // 本文の読み取りで、ローカルヘッダー（`ZipError::Io` で来る経路）を測っていない。
        let probe = Script::new(bytes.clone());
        let reads = probe.reads.clone();
        let source =
            ArchiveSource::with_opener(probe, Duration::ZERO, None).expect("open は成功する");
        let mut archive = zip::ZipArchive::new(source).expect("中央ディレクトリは読める");
        let base = reads.get();
        archive.by_index(0).expect("失敗を予定していなければ読める");
        assert!(
            reads.get() > base,
            "by_index はローカルヘッダーを読み口から読むはず"
        );
        drop(archive);

        let script = Script::new(bytes);
        // 開けた後の最初の read から MAX_RETRIES (3) を超える回数。
        for _ in 0..4 {
            script
                .scheduler()
                .schedule_read_failure_on_call(base + 1, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let shown = Path::new("settings.zip");

        let err = match read_validated_from(shown, source) {
            Ok(_) => panic!("読み口が失敗し続けているのにエントリが読めた"),
            Err(e) => e,
        };
        match &err {
            SettingsArchiveError::Io { path, source } => {
                assert_eq!(path, shown);
                assert_eq!(source.raw_os_error(), Some(59));
            }
            other => panic!("Zip ではなく Io で戻るべき: {other:?}"),
        }
    }
}
