use crate::domain::FileSystem;
use crate::domain::error::AppError;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// 圧縮アーカイブ内のエントリ情報。
///
/// `ArchiveProvider::list_entries` / `list_directory` の返却値として使用される。
/// パスの区切り文字は常に `/` で統一する。
///
/// # `name` フィールドの意味について
/// `name` の内容は呼び出したメソッドによって異なる:
/// - `list_entries` が返す場合: アーカイブルートからのフルパス（`path` と同値、例: `"folder/file.txt"`）
/// - `list_directory` が返す場合: 直下エントリ名のみ（例: `"file.txt"`）
///
/// この非対称性は既存の全プロバイダー実装に共通している。
/// 新しいプロバイダーを実装する際は同じ慣習に従うこと。
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// エントリ名。`list_entries` ではフルパス、`list_directory` ではエントリ名のみ（上記を参照）。
    pub name: String,
    /// アーカイブ内のフルパス（ルートからの相対パス、区切り文字は `/`）
    pub path: String,
    /// `true` の場合はディレクトリ、`false` の場合はファイル
    pub is_dir: bool,
    /// 展開後のサイズ（バイト）
    pub size: u64,
    /// アーカイブ内での圧縮後サイズ（バイト）。不明な場合は 0。
    pub compressed_size: u64,
    /// エントリの最終更新日時。アーカイブ形式によっては `None` になる。
    pub last_modified: Option<std::time::SystemTime>,
}

/// ファイル名（または末尾コンポーネント）がアーカイブ拡張子かどうかを判定する。
///
/// 物理ファイルシステム（`local_filesystem`）とアーカイブ内エントリの双方で、
/// アイテムを `FileType::Archive` として扱うべきか判断するために共有する。
pub fn is_archive_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tar.lz4")
        || lower.ends_with(".tlz4")
        || lower.ends_with(".gz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".xz")
        || lower.ends_with(".zst")
        || lower.ends_with(".lz4")
        || lower.ends_with(".cab")
        || lower.ends_with(".iso")
        || lower.ends_with(".lzh")
        || lower.ends_with(".lha")
}

/// 追加するエントリの中身（#1477）。
#[derive(Debug, Clone)]
pub enum ArchiveAddSource {
    /// 中身を読む一時ファイル。
    File(PathBuf),
    Empty,
    Directory,
}

/// 書庫へ追加する 1 エントリ。
#[derive(Debug, Clone)]
pub struct ArchiveAddition {
    /// 書庫内のパス（復号後・`/` 区切り・先頭末尾の `/` なし）。
    pub path: String,
    pub source: ArchiveAddSource,
    pub modified: Option<std::time::SystemTime>,
}

/// 1 回の書き換えで行う編集。適用順は deletions → renames → copies → retimes → additions。
/// 名前の照合は復号後・`/` 区切り・先頭末尾 `/` なしの形で行う。
#[derive(Debug, Clone, Default)]
pub struct ArchiveEditPlan {
    /// エントリ path。フォルダーなら配下全部も消す。
    pub deletions: Vec<String>,
    /// (from, to)。ファイル単体、またはフォルダー接頭辞の付け替え。
    pub renames: Vec<(String, String)>,
    /// (from, to)。元を残したまま複製（ファイルまたはフォルダー）。
    pub copies: Vec<(String, String)>,
    /// 既存エントリの更新日時変更。
    pub retimes: Vec<(String, std::time::SystemTime)>,
    /// 新規。同名の既存（適用後に残るもの）があれば置き換える。
    pub additions: Vec<ArchiveAddition>,
}

/// 書庫を書き換えられる形式の口（#1477）。現状は ZIP だけが持つ。
pub trait ArchiveEditor: Send + Sync {
    /// 書き換えてよい書庫か（暗号化・ZIP64 等を断る）。バッチ開始時に 1 回呼ぶ。
    fn check_editable(&self, archive_path: &Path) -> Result<(), AppError>;

    /// `plan` を 1 回の原子的な書き換えで適用する。失敗時は書庫を変えない。
    fn apply(
        &self,
        archive_path: &Path,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;
}

/// 圧縮形式プロバイダーのトレイト。
///
/// ZIP / RAR / 7z / tar 系 / gz 系など各圧縮形式がこのトレイトを実装する。
/// `ArchiveFileSystem` はこのトレイトを通じて形式を問わずアーカイブを操作する。
///
/// 新しい圧縮形式を追加する場合は `docs/dev/development/archive_providers.md` を参照。
///
/// `cancel` は読み口（`ArchiveSource`）の再開待ちを止めるためのトークン（#2090）。provider は
/// `ArchiveSource::open(archive_path, cancel)` へそのまま渡す。`Some` で来るのは
/// `ArchiveFileSystem::list_directory`（`FileSystem::list_directory` の `cancel`）と、
/// `FileSystem::open_read_bounded` 経由の `read_entry_bounded` のうち呼び出し元がトークンを
/// 持つもの——内容検索・重複検索の先頭ハッシュ——（#2108）と、`FileSystem::read_many_bounded`
/// 経由の `read_entries_bounded`——サムネイルの一括読み（#2636）——である。`FileSystem::exists` /
/// `get_item` / `open_read` 経由の呼び出し（provider の `exists` / `list_directory` /
/// `read_entry`）は `FileSystem` 側にトークンの口が無く、プレビュー・ネスト進入・リンク解決の
/// `open_read_bounded` は口はあっても出所にトークンが無いので `None` で来る。
pub trait ArchiveProvider: Send + Sync {
    /// このプロバイダーが対応する拡張子の一覧を返す。
    ///
    /// 単純な末尾拡張子でマッチングされるため、`.tar.gz` のような複合拡張子は
    /// [`supports`] をオーバーライドして対応する（`TarArchiveProvider` を参照）。
    fn supported_extensions(&self) -> &[&str];

    /// 指定したパスの拡張子をこのプロバイダーが処理できるか返す。
    ///
    /// デフォルト実装は `supported_extensions` との大文字小文字非区別マッチングを行う。
    /// `.tar.gz` など複合拡張子を持つプロバイダーはこのメソッドをオーバーライドする。
    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                self.supported_extensions()
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(e))
            })
            .unwrap_or(false)
    }

    /// エントリ名の復号にコードページを使う形式か（#1502 / #1633）。
    ///
    /// 「どの文字コードでファイル名が書かれているか」がアーカイブ自身に入っていない形式だけが
    /// `true` を返す（現状は ZIP の UTF-8 フラグ無しエントリ名と、フラグ自体を持たない LZH）。
    /// 書庫ごとのエンコーディング指定は、この申告が真の形式でしか意味を持たない。
    ///
    /// **UI 側で拡張子を見て判断しない**ための問い合わせ口。判断を書き写すと、対応形式が
    /// 増えたときに導線の出し分けだけ取り残される。
    fn uses_filename_code_page(&self) -> bool {
        false
    }

    /// 暗号化された書庫を `ArchivePassword` の鍵で読める形式か（#2177）。
    ///
    /// 閲覧側の鍵の導線（`ArchivePasswordController`）を出し分ける問い合わせ口で、**UI 側で
    /// 拡張子を見て判断しない**ため。書き写すと対応形式が増えたときに導線だけ取り残される。
    fn accepts_password(&self) -> bool {
        false
    }

    /// 書庫ごとの上書きが無いときに、この形式が使うコードページ（#1633）。
    ///
    /// `None` なら設定 `zip_filename_encoding`（初回起動時の `GetACP()`）を使う——閲覧者の
    /// 環境のロケールが正解に最も近い形式（ZIP）はこちら。**特定のロケールの道具しか作らない
    /// 形式**は `Some(...)` で自分の既定を申告する（LZH は日本語圏の形式で、実在する書庫の
    /// ほとんどが CP932。閲覧者の ACP が 1252 でも既定は CP932 が正しい）。
    ///
    /// 申告を [`ArchiveEncoding`] へ渡す形にしてあるのは、復号側と「既定」の表示（指定
    /// ポップアップの先頭）が**同じ値**を見るため。片方だけ設定値を見ると、「既定 (1252)」と
    /// 出しながら CP932 で読む状態になる。
    ///
    /// [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
    fn filename_code_page_default(&self) -> Option<u32> {
        None
    }

    /// この形式の書庫を書き換える口（#1477）。書き換えられない形式は `None`。
    ///
    /// **UI 側で拡張子を見て判断しない**ための問い合わせ口（`uses_filename_code_page` と同じ
    /// 理由）。書き写すと、対応形式が増えたときに導線の出し分けだけ取り残される。
    fn editor(&self) -> Option<&dyn ArchiveEditor> {
        None
    }

    /// アーカイブ内の全エントリをフラットに列挙する。
    ///
    /// ディレクトリエントリが明示されていないアーカイブ（暗黙的ディレクトリ）でも
    /// ファイルパスから親ディレクトリを推定して返す実装が望ましい。
    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError>;

    /// `internal_path` 直下のエントリを列挙する（ディレクトリ内容の取得）。
    ///
    /// `internal_path` が空文字列またはルートを示す場合はアーカイブのルート直下を返す。
    /// 返却するエントリの `path` フィールドはアーカイブルートからの相対パス（`/` 区切り）。
    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError>;

    /// `entry_path` に対応するエントリがアーカイブ内に存在するか返す。
    ///
    /// ファイルとしての一致、ディレクトリとしての一致（末尾 `/` 付き）、
    /// 暗黙的ディレクトリ（子エントリの存在による推定）を順に確認する実装が望ましい。
    ///
    /// `Ok(true)`＝在る、`Ok(false)`＝確かに無い、`Err`＝読めなかった（読み口の失敗・鍵が要る・
    /// 取り消し）。**読めなかったを `Ok(false)` に畳まない**（NAS の瞬断が「存在しない」に化ける、
    /// #2127）。ルート（空パス）は書庫を開かずに `Ok(true)` を返す——読めるかどうかは列挙の
    /// 仕事（#1397）。
    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError>;

    /// `entry_path` のエントリ内容をバイト列として読み取る。
    ///
    /// ファイルビューアー表示と、ネストしたアーカイブの一時展開（内側アーカイブの
    /// バイト取得）の双方で使用するため、常時コンパイルされる。
    ///
    /// 導入時は `feature = "file-viewer"` でゲートしていたが（#264）、ネストしたアーカイブ
    /// 対応（#526）で常時必要になった。テスト側にだけ残っていたゲートも解除し、参照が
    /// 無くなった feature 定義は Cargo.toml から削除した（#709 / #710 / #1230）。
    ///
    /// **エントリ全体を展開する**。先頭の一部しか要らない用途では代わりに
    /// [`read_entry_bounded`](Self::read_entry_bounded) を使うこと。
    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError>;

    /// `entry_path` のエントリ内容を**先頭 `limit` バイトまで**読み取る（#1091）。
    ///
    /// 返すバイト列の長さは必ず `limit` 以下で、`limit` を超える分は**展開しない**のが契約。
    /// 「上限を超えてまだ続きがあるか」を知りたい呼び出し側は `limit` に 1 を足して渡し、
    /// 戻り値の長さで判断する。
    ///
    /// [`read_entry`](Self::read_entry) のサイズによる事前ガードでは防御が成立しない
    /// （zip はヘッダーの申告サイズを見ずに読み切り、単体圧縮の `.bz2` / `.xz` / `.zst` /
    /// `.lz4` は列挙サイズが `0`、`.gz` の ISIZE は 2^32 の剰余）ため、**展開量そのものを
    /// 抑える**この入口を用意している。
    ///
    /// 逐次読みできない形式（RAR）は、エントリが `limit` を超えるとき先頭だけを取り出せない。
    /// その場合は [`AppError::ArchiveEntryTooLarge`] を返すこと（#1094）。汎用の
    /// [`AppError::ArchiveError`] に混ぜると、呼び出し側が「上限超過」を破損等と区別できず、
    /// 用途に応じた文言（ネストしたアーカイブなら「大きすぎて開けません」）へ変換できない。
    ///
    /// 既定実装は**エラーを返す**。`read_entry` へフォールバックすると、bounded 化を忘れた
    /// provider が黙って全量展開に戻ってしまうため。新しい provider は必ず上書きすること。
    fn read_entry_bounded(
        &self,
        _archive_path: &Path,
        entry_path: &Path,
        _limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        Err(AppError::ArchiveError(
            format!(
                "bounded read is not supported by this archive provider: {}",
                entry_path.display()
            )
            .into(),
        ))
    }

    /// `entry_paths` の各エントリを**先頭 `limit` バイトまで**まとめて読み、`on_entry` へ届ける
    /// （#2636）。
    ///
    /// `index` は `entry_paths` の添字。**各添字にちょうど 1 回**届けるのが契約で、届ける順は
    /// 任意（ソリッド形式は書庫内の順に 1 パスで復号するので、要求順とは限らない）。`limit` の
    /// 意味と失敗の分類は [`read_entry_bounded`](Self::read_entry_bounded) と同じ。
    ///
    /// 既定実装は `read_entry_bounded` を 1 件ずつ呼ぶ。各件の前に `cancel` が立っていれば、残り
    /// すべてへ [`AppError::OperationCancelled`] を届けて終える。**ソリッド形式の provider は
    /// 上書きして書庫を 1 パスで復号すること**——既定のままだと 1 件ごとに先頭から復号し直し、
    /// N 件で O(N²) になる。
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        for (index, entry_path) in entry_paths.iter().enumerate() {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                for rest in index..entry_paths.len() {
                    on_entry(rest, Err(AppError::OperationCancelled));
                }
                return;
            }
            on_entry(
                index,
                self.read_entry_bounded(archive_path, entry_path, limit, cancel),
            );
        }
    }
}

/// `reader` の先頭 `limit` バイトまでを読む。[`ArchiveProvider::read_entry_bounded`] を
/// 逐次読み（[`Read`]）で実装する provider の共通ヘルパー。
///
/// 事前確保はしない（申告サイズを信じて `Vec::with_capacity` すると、嘘のヘッダーで
/// 巨大な確保を起こせるため）。
pub fn read_prefix(reader: impl Read, limit: u64) -> Result<Vec<u8>, AppError> {
    let mut buffer = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buffer)
        .map_err(AppError::Io)?;
    Ok(buffer)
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

/// [`ArchiveProvider::read_entries_bounded`] の上書きで、`targets` のうちまだ届けていない添字へ
/// `error` を届ける（7z / rar で共有。#2636 / #2640）。元の値は最後の 1 件へそのまま渡し
/// （`raw_os_error` などを保つ。#2074 / #2082）、他の件へは作り直した値を渡す。
pub fn fail_undelivered(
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

/// `ArchiveFileSystem` を生成するファクトリトレイト。
///
/// `FileSystemRouter` が保持し、アーカイブを開く際に `ArchiveFileSystem` インスタンスを
/// 生成するために使用される。テスト時はモック実装に差し替え可能。
pub trait ArchiveFileSystemFactory: Send + Sync {
    /// 指定したアーカイブパスとプロバイダーから `FileSystem` を生成する。
    ///
    /// `temp_guards` はネストしたアーカイブを開く際に展開した一時ディレクトリの
    /// 生存管理ハンドル。内側アーカイブは元のファイル名のまま一時ディレクトリ内へ
    /// 書き出されるため（拡張子で decoder を選ぶ tar/gz 系のため）、ディレクトリごと
    /// 保持する。生成した `FileSystem` がこれらを保持し、破棄時に削除する。
    /// 物理アーカイブを直接開く場合は空でよい。
    ///
    /// `identity` は**その書庫の同一性**（`archive_password::identity_of`）。ネストのときだけ
    /// `Some` で、`archive_path`（開くたびに変わる一時パス）とは別物になる。書庫ごとの値
    /// ——鍵（#1397）——は同一性で預けられているので、実装はこれを使って
    /// `archive_path` からの引き当てを繋ぐ（#1972）。物理アーカイブ直開きは `None`。
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
    ) -> Arc<dyn FileSystem>;

    /// トレイトオブジェクトとしてクローンするためのヘルパー。
    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestProvider;
    impl ArchiveProvider for TestProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip", "7z"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!()
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            unimplemented!()
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn test_supports_matching_extension() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.zip")));
        assert!(provider.supports(Path::new("archive.7z")));
    }

    #[test]
    fn test_supports_case_insensitive() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.ZIP")));
        assert!(provider.supports(Path::new("archive.7Z")));
        assert!(provider.supports(Path::new("Mixed.ZiP")));
    }

    #[test]
    fn test_supports_non_matching_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test.txt")));
        assert!(!provider.supports(Path::new("image.png")));
        assert!(!provider.supports(Path::new("archive.rar"))); // Not in supported list
    }

    #[test]
    fn test_supports_no_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test")));
        assert!(!provider.supports(Path::new("/path/to/file")));
    }
}
