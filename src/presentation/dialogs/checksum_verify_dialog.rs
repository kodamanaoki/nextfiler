//! #1391 チェックサムファイルで検証の結果ダイアログ。
//!
//! 行・文言の組み立ては純関数にしてユニットテストで押さえる（`file_verify_dialog` と同じ形）。

use crate::application::checksum_file::{
    ChecksumSourceProblem, ChecksumVerdict, ChecksumVerifyOutcome,
};

/// 状態の重い順の並び位置（小さいほど先頭）。
fn severity(verdict: &ChecksumVerdict) -> u8 {
    match verdict {
        ChecksumVerdict::Mismatch => 0,
        ChecksumVerdict::Missing => 1,
        ChecksumVerdict::Unreadable(_) => 2,
        ChecksumVerdict::Unresolvable => 3,
        ChecksumVerdict::Match => 4,
    }
}

fn verdict_text(verdict: &ChecksumVerdict) -> String {
    match verdict {
        ChecksumVerdict::Match => crate::fl!("checksum-verify-status-match"),
        ChecksumVerdict::Mismatch => crate::fl!("checksum-verify-status-mismatch"),
        ChecksumVerdict::Missing => crate::fl!("checksum-verify-status-missing"),
        ChecksumVerdict::Unreadable(message) if message.is_empty() => {
            crate::fl!("checksum-verify-status-unreadable-plain")
        }
        ChecksumVerdict::Unreadable(message) => {
            crate::fl!(
                "checksum-verify-status-unreadable",
                message = message.as_str()
            )
        }
        ChecksumVerdict::Unresolvable => crate::fl!("checksum-verify-status-unresolvable"),
    }
}

fn problem_text(problem: &ChecksumSourceProblem) -> String {
    match problem {
        ChecksumSourceProblem::ReadFailed(message) => {
            crate::fl!(
                "checksum-verify-source-read-failed",
                message = message.as_str()
            )
        }
        ChecksumSourceProblem::TooLarge => crate::fl!("checksum-verify-source-too-large"),
        ChecksumSourceProblem::NoEntries => crate::fl!("checksum-verify-source-no-entries"),
    }
}

/// 一覧の行（列: 結果 / ファイル / 方式）。チェックサムファイル自体の問題を先頭に、
/// 続いて行を状態の重い順（同じ状態内は元の順）に並べる。
pub fn verify_rows(outcome: &ChecksumVerifyOutcome) -> Vec<[String; 3]> {
    let mut rows: Vec<[String; 3]> = outcome
        .sources
        .iter()
        .filter_map(|source| {
            source.problem.as_ref().map(|problem| {
                [
                    problem_text(problem),
                    source.source_name.clone(),
                    crate::fl!("file-verify-no-algorithm"),
                ]
            })
        })
        .collect();
    let mut sorted: Vec<_> = outcome.rows.iter().collect();
    sorted.sort_by_key(|row| severity(&row.verdict));
    rows.extend(sorted.into_iter().map(|row| {
        [
            verdict_text(&row.verdict),
            row.raw_path.clone(),
            row.algorithm.label().to_string(),
        ]
    }));
    rows
}

/// 状態ごとの件数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyCounts {
    pub matched: usize,
    pub mismatched: usize,
    pub missing: usize,
    pub unreadable: usize,
    pub unresolvable: usize,
    /// チェックサムファイル内の読めなかった行（全 source の合計）。
    pub unreadable_lines: usize,
}

pub fn verify_counts(outcome: &ChecksumVerifyOutcome) -> VerifyCounts {
    let mut counts = VerifyCounts::default();
    for row in &outcome.rows {
        match row.verdict {
            ChecksumVerdict::Match => counts.matched += 1,
            ChecksumVerdict::Mismatch => counts.mismatched += 1,
            ChecksumVerdict::Missing => counts.missing += 1,
            ChecksumVerdict::Unreadable(_) => counts.unreadable += 1,
            ChecksumVerdict::Unresolvable => counts.unresolvable += 1,
        }
    }
    counts.unreadable_lines = outcome.sources.iter().map(|s| s.unreadable_lines).sum();
    counts
}

/// 要約 1 行。0 件のときは付加文言を出さない。
pub fn summary_text(outcome: &ChecksumVerifyOutcome) -> String {
    let counts = verify_counts(outcome);
    let mut text = crate::fl!(
        "checksum-verify-summary",
        matched = counts.matched,
        mismatch = counts.mismatched,
        missing = counts.missing,
        unreadable = counts.unreadable
    );
    if counts.unresolvable > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = counts.unresolvable
        ));
    }
    if counts.unreadable_lines > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = counts.unreadable_lines
        ));
    }
    text
}

/// クリップボード用。列見出し、行（タブ区切り・CRLF）、空行、要約の順。
pub fn copy_text(outcome: &ChecksumVerifyOutcome) -> String {
    let mut text = format!(
        "{}\t{}\t{}\r\n",
        crate::fl!("checksum-verify-col-status"),
        crate::fl!("checksum-verify-col-file"),
        crate::fl!("checksum-verify-col-algorithm")
    );
    for row in verify_rows(outcome) {
        text.push_str(&row.join("\t"));
        text.push_str("\r\n");
    }
    text.push_str("\r\n");
    text.push_str(&summary_text(outcome));
    text
}

/// 一致以外の行、またはチェックサムファイル自体の問題があるか。
pub fn has_problems(outcome: &ChecksumVerifyOutcome) -> bool {
    outcome
        .rows
        .iter()
        .any(|row| row.verdict != ChecksumVerdict::Match)
        || outcome.sources.iter().any(|s| s.problem.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::checksum_file::{ChecksumSourceReport, ChecksumVerifyRow};
    use crate::application::file_hash::HashAlgorithm;

    fn row(path: &str, verdict: ChecksumVerdict) -> ChecksumVerifyRow {
        ChecksumVerifyRow {
            source_name: "a.sha256".to_string(),
            line_no: 1,
            raw_path: path.to_string(),
            algorithm: HashAlgorithm::Sha256,
            verdict,
        }
    }

    fn source(
        name: &str,
        unreadable_lines: usize,
        problem: Option<ChecksumSourceProblem>,
    ) -> ChecksumSourceReport {
        ChecksumSourceReport {
            source_name: name.to_string(),
            entries: 1,
            unreadable_lines,
            problem,
        }
    }

    fn outcome(
        rows: Vec<ChecksumVerifyRow>,
        sources: Vec<ChecksumSourceReport>,
    ) -> ChecksumVerifyOutcome {
        ChecksumVerifyOutcome { rows, sources }
    }

    #[test]
    fn verify_rows_sorts_problems_first_stably() {
        let o = outcome(
            vec![
                row("ok", ChecksumVerdict::Match),
                row("a", ChecksumVerdict::Mismatch),
                row("gone", ChecksumVerdict::Missing),
                row("b", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["a", "b", "gone", "ok"]);
    }

    #[test]
    fn verify_rows_orders_every_status_by_severity() {
        let o = outcome(
            vec![
                row("m", ChecksumVerdict::Match),
                row("x", ChecksumVerdict::Unresolvable),
                row("u", ChecksumVerdict::Unreadable(String::new())),
                row("s", ChecksumVerdict::Missing),
                row("d", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["d", "s", "u", "x", "m"]);
    }

    #[test]
    fn source_problems_come_first() {
        let o = outcome(
            vec![row("bad", ChecksumVerdict::Mismatch)],
            vec![
                source("ok.sha256", 0, None),
                source("big.sha256", 0, Some(ChecksumSourceProblem::TooLarge)),
                source("e.sha1", 0, Some(ChecksumSourceProblem::NoEntries)),
                source(
                    "r.md5",
                    0,
                    Some(ChecksumSourceProblem::ReadFailed("denied".into())),
                ),
            ],
        );
        let rows = verify_rows(&o);
        let dash = crate::fl!("file-verify-no-algorithm");
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            [
                crate::fl!("checksum-verify-source-too-large"),
                "big.sha256".to_string(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[1],
            [
                crate::fl!("checksum-verify-source-no-entries"),
                "e.sha1".to_string(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[2],
            [
                crate::fl!("checksum-verify-source-read-failed", message = "denied"),
                "r.md5".to_string(),
                dash
            ]
        );
        assert_eq!(rows[3][1], "bad");
        assert_eq!(rows[3][2], HashAlgorithm::Sha256.label());
    }

    #[test]
    fn unreadable_message_is_shown_when_present() {
        let o = outcome(
            vec![
                row("p", ChecksumVerdict::Unreadable(String::new())),
                row("q", ChecksumVerdict::Unreadable("locked".into())),
            ],
            vec![],
        );
        let rows = verify_rows(&o);
        assert_eq!(
            rows[0][0],
            crate::fl!("checksum-verify-status-unreadable-plain")
        );
        assert_eq!(
            rows[1][0],
            crate::fl!("checksum-verify-status-unreadable", message = "locked")
        );
    }

    #[test]
    fn summary_counts_each_status() {
        let o = outcome(
            vec![
                row("1", ChecksumVerdict::Match),
                row("2", ChecksumVerdict::Match),
                row("3", ChecksumVerdict::Mismatch),
                row("4", ChecksumVerdict::Missing),
                row("5", ChecksumVerdict::Unreadable(String::new())),
            ],
            vec![source("a", 0, None)],
        );
        assert_eq!(
            verify_counts(&o),
            VerifyCounts {
                matched: 2,
                mismatched: 1,
                missing: 1,
                unreadable: 1,
                unresolvable: 0,
                unreadable_lines: 0
            }
        );
        // 0 件のときは付加文言が出ない（要約は基本文だけ）。
        assert_eq!(
            summary_text(&o),
            crate::fl!(
                "checksum-verify-summary",
                matched = 2,
                mismatch = 1,
                missing = 1,
                unreadable = 1
            )
        );

        let o = outcome(
            vec![row("x", ChecksumVerdict::Unresolvable)],
            vec![source("a", 2, None), source("b", 3, None)],
        );
        let counts = verify_counts(&o);
        assert_eq!((counts.unresolvable, counts.unreadable_lines), (1, 5));
        let text = summary_text(&o);
        assert!(text.ends_with(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = 5
        )));
        assert!(text.contains(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = 1
        )));
    }

    #[test]
    fn copy_text_has_header_rows_and_summary() {
        let o = outcome(
            vec![
                row("f", ChecksumVerdict::Mismatch),
                row("g", ChecksumVerdict::Match),
            ],
            vec![],
        );
        let text = copy_text(&o);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(
            lines[0],
            format!(
                "{}\t{}\t{}",
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm")
            )
        );
        assert_eq!(lines[1], verify_rows(&o)[0].join("\t"));
        assert_eq!(lines[2], verify_rows(&o)[1].join("\t"));
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], summary_text(&o));
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn has_problems_is_false_only_when_everything_matches() {
        assert!(!has_problems(&outcome(
            vec![row("a", ChecksumVerdict::Match)],
            vec![source("s", 0, None)]
        )));
        for verdict in [
            ChecksumVerdict::Mismatch,
            ChecksumVerdict::Missing,
            ChecksumVerdict::Unreadable(String::new()),
            ChecksumVerdict::Unresolvable,
        ] {
            assert!(has_problems(&outcome(vec![row("a", verdict)], vec![])));
        }
        assert!(has_problems(&outcome(
            vec![row("a", ChecksumVerdict::Match)],
            vec![source("s", 0, Some(ChecksumSourceProblem::NoEntries))]
        )));
    }
}
