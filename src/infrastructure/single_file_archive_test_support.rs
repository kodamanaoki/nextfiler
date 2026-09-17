//! 単一ファイル圧縮プロバイダー共通の契約テストハーネス（#709）。
//!
//! `.gz` / `.bz2` / `.xz` / `.lz4` / `.zst` は「アーカイブとして開くと、拡張子を除いた名前の
//! 1 エントリだけを返す」という同一の契約を持つ。各 `*_provider.rs` はこの契約の検証を
//! 同型のテストとして反復していたため、ここへ一本化する。各プロバイダー側には形式固有の
//! 差分（ヘッダー解析・ストリーム連結・上限付き読み取り）だけを残す。
//!
//! 新しい単一ファイル圧縮形式を追加したときは、[`SingleFileArchiveCase`] を 1 つ書いて
//! [`assert_single_file_archive_provider`] を呼べば契約テストが揃う。

use crate::domain::archive_provider::ArchiveProvider;
use std::path::Path;

/// アーカイブプロバイダーが担当しうる拡張子の全体集合。
///
/// 「自分が担当しない拡張子には `supports()` が false を返す」ことを、この集合から
/// [`SingleFileArchiveCase::expected_extensions`] を引いた残り全てで確かめる。個別に否定例を
/// 1 つ書いていた頃は、プロバイダーごとに見ている拡張子がばらばらだった。
const KNOWN_ARCHIVE_EXTENSIONS: &[&str] = &["gz", "bz2", "xz", "lz4", "zst", "zip", "7z", "rar"];

/// ハーネスが作るアーカイブの中身。
const CONTENT: &[u8] = b"Hello World";

/// ハーネスに渡す 1 形式分の情報。
pub struct SingleFileArchiveCase {
    /// 失敗メッセージに出す形式名（`"gz"` / `"bz2"` / …）。
    pub label: &'static str,
    /// 拡張子（ドットなし・小文字）。ハーネスが作るアーカイブのファイル名に使う。
    pub ext: &'static str,
    /// このプロバイダーが担当すべき拡張子を、宣言順のまま**実装から独立に**書いた期待値。
    ///
    /// `supported_extensions()` をそのまま正解として使うと、担当外の拡張子が実装側へ紛れ込んでも
    /// 「肯定リストに載っているから肯定・否定リストからは除外」と自己参照で通ってしまう
    /// （個別テストの `!supports("file.zip")` は落ちていた）。期待値を独立して持ち、
    /// `supported_extensions()` との一致もここで確かめる。
    pub expected_extensions: &'static [&'static str],
    /// 内容を圧縮して `path` へ書き出す生成関数。
    ///
    /// last_modified は「常に取得できる」ことを契約とするため、フォーマット側の
    /// タイムスタンプ欄を使う形式（`.gz`）ではゼロでない値を書き込む生成関数を渡すこと。
    pub create: fn(&Path, &[u8]),
    /// 対象モジュールの `inner_name`。モジュール private なので関数ポインタで受け取る
    /// （`list_entries` 越しの間接観測に落とすと、何を検証しているか読めなくなる）。
    pub inner_name: fn(&Path) -> String,
    /// 展開後サイズを列挙時に申告できる形式か。`false` なら `size == 0` を要求する。
    pub reports_size: bool,
    /// 圧縮後サイズを列挙時に申告する形式か。`false` なら `compressed_size == 0` を要求する。
    pub reports_compressed_size: bool,
}

/// 単一ファイル圧縮プロバイダーの契約を一通り検証する。
pub fn assert_single_file_archive_provider(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
) {
    assert_inner_name(case);
    assert_supports(provider, case);

    let temp_dir = tempfile::tempdir().unwrap();
    let archive_path = temp_dir.path().join(format!("data.txt.{}", case.ext));
    (case.create)(&archive_path, CONTENT);

    assert_list_entries(provider, case, &archive_path);
    assert_list_directory(provider, case, &archive_path);
    assert_exists(provider, case, &archive_path);
    assert_read_entry(provider, case, &archive_path);
}

/// 内部ファイル名は「拡張子だけを落とし、元の表記は変えない」。
fn assert_inner_name(case: &SingleFileArchiveCase) {
    let SingleFileArchiveCase {
        label,
        ext,
        inner_name,
        ..
    } = case;
    let upper_ext = ext.to_uppercase();

    assert_eq!(
        inner_name(Path::new(&format!("data.txt.{ext}"))),
        "data.txt",
        "{label}: 圧縮前の拡張子を残したまま .{ext} だけを落とすべき"
    );
    assert_eq!(
        inner_name(Path::new(&format!("archive.{ext}"))),
        "archive",
        "{label}: 二重拡張子でない場合も .{ext} を落とすべき"
    );
    assert_eq!(
        inner_name(Path::new(&format!("DATA.TXT.{upper_ext}"))),
        "DATA.TXT",
        "{label}: 拡張子の判定は大文字小文字を区別せず、残りの表記は保つべき"
    );
    assert_eq!(
        inner_name(Path::new("plain.txt")),
        "plain.txt",
        "{label}: 担当外の拡張子は削らずそのまま返すべき"
    );
}

/// 担当する拡張子と、担当しない拡張子の切り分け。
fn assert_supports(provider: &dyn ArchiveProvider, case: &SingleFileArchiveCase) {
    let label = case.label;
    let expected = case.expected_extensions;

    assert_eq!(
        provider.supported_extensions(),
        expected,
        "{label}: supported_extensions は期待値と宣言順まで一致すべき"
    );

    for ext in expected {
        assert!(
            provider.supports(Path::new(&format!("file.{ext}"))),
            "{label}: supported_extensions に載っている .{ext} を担当すべき"
        );
        assert!(
            provider.supports(Path::new(&format!("file.{}", ext.to_uppercase()))),
            "{label}: .{ext} の大文字表記も担当すべき"
        );
        assert!(
            !provider.supports(Path::new(&format!("file.tar.{ext}"))),
            "{label}: .tar.{ext} は TarArchiveProvider の担当なので除外すべき"
        );
    }

    for ext in KNOWN_ARCHIVE_EXTENSIONS {
        if expected.contains(ext) {
            continue;
        }
        assert!(
            !provider.supports(Path::new(&format!("file.{ext}"))),
            "{label}: .{ext} は別プロバイダーの担当なので拾ってはいけない"
        );
    }
}

/// 列挙結果は常に 1 エントリで、サイズと日時の申告はフォーマットの持つ情報どおり。
fn assert_list_entries(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    let entries = provider
        .list_entries(archive_path, None)
        .unwrap_or_else(|e| panic!("{label}: list_entries が失敗した: {e}"));

    assert_eq!(
        entries.len(),
        1,
        "{label}: 単一ファイル圧縮が返すエントリは 1 件だけ"
    );
    let entry = &entries[0];
    assert_eq!(entry.name, "data.txt", "{label}: エントリ名");
    assert_eq!(
        entry.path, entry.name,
        "{label}: list_entries の path はフルパス（= name と同値）"
    );
    assert!(!entry.is_dir, "{label}: 単一ファイルはディレクトリではない");

    if case.reports_size {
        assert_eq!(
            entry.size,
            CONTENT.len() as u64,
            "{label}: 展開後サイズをフォーマットから読み取るべき"
        );
    } else {
        assert_eq!(
            entry.size, 0,
            "{label}: 展開後サイズを持たない形式は 0（推測値で埋めない）"
        );
    }

    let archive_size = std::fs::metadata(archive_path)
        .unwrap_or_else(|e| panic!("{label}: アーカイブの metadata が取れない: {e}"))
        .len();
    if case.reports_compressed_size {
        assert_eq!(
            entry.compressed_size, archive_size,
            "{label}: 圧縮後サイズはアーカイブファイル自体のサイズ"
        );
    } else {
        assert_eq!(
            entry.compressed_size, 0,
            "{label}: 圧縮後サイズを申告しない形式は 0"
        );
    }

    assert!(
        entry.last_modified.is_some(),
        "{label}: 最終更新日時を取得できるべき"
    );
}

/// ルートは列挙結果そのもの、下位ディレクトリは常に空。
fn assert_list_directory(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;

    let root = provider
        .list_directory(archive_path, Path::new(""), None)
        .unwrap_or_else(|e| panic!("{label}: list_directory(ルート) が失敗した: {e}"));
    assert_eq!(root.len(), 1, "{label}: ルート直下は 1 エントリだけ");
    assert_eq!(root[0].name, "data.txt", "{label}: ルート直下のエントリ名");
    assert!(
        !root[0].is_dir,
        "{label}: ルート直下のエントリはディレクトリではない"
    );

    let sub = provider
        .list_directory(archive_path, Path::new("some/dir"), None)
        .unwrap_or_else(|e| panic!("{label}: list_directory(下位) が失敗した: {e}"));
    assert!(
        sub.is_empty(),
        "{label}: 単一ファイル圧縮に下位ディレクトリは存在しない"
    );
}

/// ルートと唯一のエントリだけが存在する。
fn assert_exists(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    assert!(
        provider.exists(archive_path, Path::new(""), None).unwrap(),
        "{label}: ルート（空パス）は常に存在する"
    );
    assert!(
        provider
            .exists(archive_path, Path::new("data.txt"), None)
            .unwrap(),
        "{label}: 唯一のエントリは存在する"
    );
    assert!(
        !provider
            .exists(archive_path, Path::new("other.txt"), None)
            .unwrap(),
        "{label}: 名前の異なるエントリは存在しない"
    );
}

/// 展開結果は元の内容と一致し、名前が違えばエラー。
///
/// 各プロバイダーの `test_*_read_entry` は `feature = "file-viewer"` で囲まれていたが、
/// `read_entry` はネストしたアーカイブの取り出しにも使うため常時コンパイルされる
/// （`ArchiveProvider::read_entry` の doc を参照）。CI は既定 feature で走るので、
/// ゲートしたままだと契約の中でここだけ検証されない。
fn assert_read_entry(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    let content = provider
        .read_entry(archive_path, Path::new("data.txt"), None)
        .unwrap_or_else(|e| panic!("{label}: read_entry が失敗した: {e}"));
    assert_eq!(content, CONTENT, "{label}: 展開結果が元の内容と一致すべき");

    assert!(
        provider
            .read_entry(archive_path, Path::new("other.txt"), None)
            .is_err(),
        "{label}: 名前の異なるエントリの読み取りはエラーにすべき"
    );
}
