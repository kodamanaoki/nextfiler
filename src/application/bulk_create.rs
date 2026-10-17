//! ファイル一括作成（#2678）の名前の組み立てと、作成前の判定。
//!
//! 名前は「前置き + ゼロ埋めの番号 + 後置き + 拡張子」。連番の考え方は一括リネームの
//! [`SequenceNumber`](crate::application::batch_rename::SequenceNumber)（#937）に合わせてある
//! ——桁数はゼロ埋めの**最小**桁数で、溢れた番号は切り詰めない。
//!
//! 番号は 1 つずつ異なるので、同じバッチの中で名前が重なることは無い。判定が見るのは
//! 「既にある名前と重なるか」と「作れる綴りか」の 2 つだけ。
//!
//! 既にある名前の集合は呼び出し側が渡す（[`ExistingNames`]）。ここでは I/O をしない——
//! ローカルの物理フォルダーには SMB の共有も含まれ、名前ごとに `exists` を叩くと UI が
//! 数十秒止まりうる（`project_ui_thread_stall`）。集合に無い既存ファイルは、作成ジョブの
//! 排他的な作成が既存を変えずに失敗として数える。

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
use std::collections::HashSet;

/// 1 回に作れる件数の上限。
///
/// 上限が無いと、桁を打ち間違えただけで数十万件の作成を投げられる。プレビューも件数ぶんの
/// 行を作るので、ここで頭打ちにする。
pub const MAX_BULK_CREATE_COUNT: usize = 1000;

/// 一括作成の名前の書式と件数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkCreateSpec {
    /// 番号の前に置く文字列。
    pub prefix: String,
    /// 番号の後ろ（拡張子の手前）に置く文字列。
    pub suffix: String,
    /// 先頭ドット付きの拡張子（`".txt"`）か空。[`normalize_extension`] を通した値を渡すこと。
    pub extension: String,
    /// 最初の番号。
    pub start: u64,
    /// ゼロ埋めの最小桁数（`0` ならゼロ埋めしない）。[`MAX_ZERO_PAD_WIDTH`] で頭打ち。
    pub width: usize,
    /// 作る件数（1〜[`MAX_BULK_CREATE_COUNT`]）。
    pub count: usize,
}

/// 書式そのものが受け付けられない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkCreateSpecError {
    /// 件数が 0 か上限を超える。
    CountOutOfRange,
    /// 開始値から件数ぶん進めると番号が `u64` を溢れる。
    NumberOverflow,
}

/// 1 件の名前の判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkNameStatus {
    /// 作れる。
    Create,
    /// 既にある名前と重なる。
    Exists,
    /// Windows のファイル名にならない（使えない文字・予約デバイス名・末尾のドット／空白・長すぎる）。
    Invalid,
}

/// プレビューの 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkNamePlanEntry {
    pub name: String,
    pub status: BulkNameStatus,
}

/// 作成先に既にある名前の集合。大文字小文字を区別せずに照合する（Windows の名前の同一性）。
#[derive(Debug, Clone, Default)]
pub struct ExistingNames(HashSet<String>);

impl ExistingNames {
    pub fn from_names<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self(
            names
                .into_iter()
                .map(|n| n.as_ref().to_lowercase())
                .collect(),
        )
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains(&name.to_lowercase())
    }
}

/// 利用者が打った拡張子を `".txt"` の形へそろえる。前後の空白を落とし、ドットが無ければ
/// 付ける。空（ドットだけを含む）なら空。
pub fn normalize_extension(input: &str) -> String {
    let trimmed = input.trim();
    let body = trimmed.trim_start_matches('.');
    if body.is_empty() {
        String::new()
    } else {
        format!(".{body}")
    }
}

impl BulkCreateSpec {
    /// 作る名前を番号順に返す。
    pub fn names(&self) -> Result<Vec<String>, BulkCreateSpecError> {
        if self.count == 0 || self.count > MAX_BULK_CREATE_COUNT {
            return Err(BulkCreateSpecError::CountOutOfRange);
        }
        // 最後の番号が溢れる書式は受け付けない。一括リネームの連番のように飽和させると、上限で
        // 同じ番号が続き、モジュール doc の「バッチ内で名前が重ならない」が崩れる——プレビューは
        // 全行「作成」なのに、ジョブが 2 件目以降を `AlreadyExists` で落とす。
        if self.start.checked_add(self.count as u64 - 1).is_none() {
            return Err(BulkCreateSpecError::NumberOverflow);
        }
        let width = self.width.min(MAX_ZERO_PAD_WIDTH);
        Ok((0..self.count)
            .map(|i| {
                let n = self.start + i as u64;
                format!(
                    "{}{n:0width$}{}{}",
                    self.prefix, self.suffix, self.extension
                )
            })
            .collect())
    }
}

/// 書式から名前を組み、1 件ずつ判定する。
///
/// 使えない綴りを先に見る（[`is_generatable_name`]）——既にある名前と重なっていても、
/// 作れない名前であることのほうが直し方を語る。
///
/// [`is_generatable_name`]: crate::domain::file_name::is_generatable_name
pub fn plan(
    spec: &BulkCreateSpec,
    existing: &ExistingNames,
) -> Result<Vec<BulkNamePlanEntry>, BulkCreateSpecError> {
    Ok(spec
        .names()?
        .into_iter()
        .map(|name| {
            let status = if !crate::domain::file_name::is_generatable_name(&name) {
                BulkNameStatus::Invalid
            } else if existing.contains(&name) {
                BulkNameStatus::Exists
            } else {
                BulkNameStatus::Create
            };
            BulkNamePlanEntry { name, status }
        })
        .collect())
}

/// プレビューのとおりに実行してよいか。1 件でも作れない行があれば偽。
///
/// 作れる分だけ作る形にはしない——利用者が見たプレビューと結果の件数が食い違い、番号の
/// 抜けた連番が黙って残る。
pub fn is_executable(plan: &[BulkNamePlanEntry]) -> bool {
    !plan.is_empty() && plan.iter().all(|e| e.status == BulkNameStatus::Create)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(prefix: &str, start: u64, width: usize, count: usize) -> BulkCreateSpec {
        BulkCreateSpec {
            prefix: prefix.to_string(),
            suffix: String::new(),
            extension: ".txt".to_string(),
            start,
            width,
            count,
        }
    }

    #[test]
    fn names_pad_and_join_parts() {
        let s = BulkCreateSpec {
            suffix: "_draft".to_string(),
            ..spec("memo_", 9, 3, 3)
        };
        assert_eq!(
            s.names().unwrap(),
            vec![
                "memo_009_draft.txt",
                "memo_010_draft.txt",
                "memo_011_draft.txt"
            ]
        );
        // 桁数 0 はゼロ埋めしない。拡張子が空なら付けない。
        let s = BulkCreateSpec {
            extension: String::new(),
            ..spec("a", 1, 0, 2)
        };
        assert_eq!(s.names().unwrap(), vec!["a1", "a2"]);
    }

    /// 桁数を超えた番号は切り詰めない（一括リネームの連番と同じ）。
    #[test]
    fn width_overflow_keeps_digits() {
        assert_eq!(
            spec("f", 99, 2, 2).names().unwrap(),
            vec!["f99.txt", "f100.txt"]
        );
    }

    /// 番号が溢れる書式は拒否する（飽和させると同じ名前が続き、プレビューと結果が食い違う）。
    /// 最後の番号がちょうど上限なら受け付ける。
    #[test]
    fn overflowing_numbers_are_rejected_instead_of_repeating() {
        assert_eq!(
            spec("f", u64::MAX, 0, 2).names(),
            Err(BulkCreateSpecError::NumberOverflow)
        );
        assert_eq!(
            plan(&spec("f", u64::MAX - 1, 0, 3), &ExistingNames::default()),
            Err(BulkCreateSpecError::NumberOverflow)
        );
        let names = spec("f", u64::MAX - 1, 0, 2).names().unwrap();
        assert_ne!(names[0], names[1]);
    }

    #[test]
    fn exists_is_case_insensitive_and_marked() {
        let existing = ExistingNames::from_names(["MEMO_02.TXT", "other.txt"]);
        let p = plan(&spec("memo_", 1, 2, 3), &existing).unwrap();
        let statuses: Vec<_> = p.iter().map(|e| e.status).collect();
        assert_eq!(
            statuses,
            vec![
                BulkNameStatus::Create,
                BulkNameStatus::Exists,
                BulkNameStatus::Create
            ]
        );
        assert!(!is_executable(&p));
    }

    #[test]
    fn reserved_or_trailing_dot_is_invalid() {
        let existing = ExistingNames::default();
        // `COM` + 1 は予約デバイス名 `COM1`（拡張子付きでも作れない）。
        let p = plan(&spec("COM", 1, 1, 2), &existing).unwrap();
        assert_eq!(p[0].status, BulkNameStatus::Invalid);
        // `COM10` は予約名ではない。
        assert_eq!(
            plan(&spec("COM", 10, 1, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Create
        );
        // 拡張子が空で後置きが `.` で終わると、末尾のドットを通常名前空間が落とす。
        let s = BulkCreateSpec {
            suffix: ".".to_string(),
            extension: String::new(),
            ..spec("a", 1, 0, 1)
        };
        assert_eq!(
            plan(&s, &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
        // 使えない文字。
        assert_eq!(
            plan(&spec("a?", 1, 0, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
    }

    /// 既存と重なり、かつ作れない名前は「作れない」を示す（直し方を語るのはそちら）。
    #[test]
    fn invalid_wins_over_exists() {
        let existing = ExistingNames::from_names(["com1.txt"]);
        assert_eq!(
            plan(&spec("COM", 1, 0, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
    }

    #[test]
    fn count_bounds_rejected() {
        let existing = ExistingNames::default();
        assert_eq!(
            plan(&spec("a", 1, 0, 0), &existing),
            Err(BulkCreateSpecError::CountOutOfRange)
        );
        assert_eq!(
            plan(&spec("a", 1, 0, MAX_BULK_CREATE_COUNT + 1), &existing),
            Err(BulkCreateSpecError::CountOutOfRange)
        );
        assert_eq!(
            plan(&spec("a", 1, 0, MAX_BULK_CREATE_COUNT), &existing)
                .unwrap()
                .len(),
            MAX_BULK_CREATE_COUNT
        );
    }

    #[test]
    fn executable_only_when_every_row_creates() {
        let existing = ExistingNames::default();
        assert!(is_executable(
            &plan(&spec("a", 1, 0, 3), &existing).unwrap()
        ));
        assert!(!is_executable(&[]));
    }

    #[test]
    fn normalize_extension_adds_a_single_dot() {
        assert_eq!(normalize_extension("txt"), ".txt");
        assert_eq!(normalize_extension(" .md "), ".md");
        assert_eq!(normalize_extension("..cfg"), ".cfg");
        assert_eq!(normalize_extension(""), "");
        assert_eq!(normalize_extension("."), "");
    }
}
