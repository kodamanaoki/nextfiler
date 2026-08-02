//! アーカイブプロバイダーの列挙結果を比較するためのテスト共通ヘルパー（#710）。
//!
//! `list_entries` / `list_directory` の検証は「返ってきた `ArchiveEntry` の並びが期待どおりか」に
//! 尽きるが、`ArchiveEntry` は `PartialEq` を持たず `last_modified` のように形式ごとに有無が
//! 変わるフィールドも含む。そのままでは `assert_eq!` 一発で比べられず、フィールドごとの
//! `assert!` を並べる書き方になって「どの条件が成立したときに何を見たのか」が読めなくなる。
//!
//! そこで比較したい 5 つのフィールドだけをタプルへ落とし、期待値との**丸ごと一致**で見る。
//! 件数・並び順・各フィールドが 1 つの `assert_eq!` に収まり、差分もそのまま失敗出力に出る。

use crate::domain::archive_provider::ArchiveEntry;

/// 比較対象に落とした 1 エントリ分の情報: `(name, path, is_dir, size, compressed_size)`。
///
/// `last_modified` は含めない。形式によって `Some` / `None` が分かれ（ISO は持つが、
/// MS-DOS 時刻が未設定の LZH は `None`）、日時そのものの検証は専用のテストが受け持つ。
pub type EntrySummary<'a> = (&'a str, &'a str, bool, u64, u64);

/// 列挙結果を期待値と突き合わせられる形へ落とす。
pub fn summarize(entries: &[ArchiveEntry]) -> Vec<EntrySummary<'_>> {
    entries
        .iter()
        .map(|e| {
            (
                e.name.as_str(),
                e.path.as_str(),
                e.is_dir,
                e.size,
                e.compressed_size,
            )
        })
        .collect()
}
