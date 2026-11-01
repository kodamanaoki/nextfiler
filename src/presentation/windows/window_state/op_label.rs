//! Operation labels for submitted jobs (#2018).
//!
//! It keeps the "verb" (a generic text such as `progress-operation-copy`) and the "target
//! summary" (a one-line statement of what is being handled and where to, such as "report.txt and
//! 3 more → D:\backup") separately.
//!
//! **Why the wording is assembled on the presentation side**: `JobManager` (the application
//! layer) holds a job's kind only as `op_type: usize` (`define_file_ops!` declares the numeric
//! table as the single source, and `completion_route` looks up from it how to handle the job on
//! completion). The wording itself (resolving `fl!`) is a UI concern of the Fluent loader, and
//! bringing it into the application layer would leak the dependency on `fl!` into the business
//! logic. The **assembly** of the verb and the target name is owned by the submitting side (this
//! module), and `JobManager` only carries it as an opaque string.
//!
//! **The progress dialog shows only `operation`.** That is because `target` can be too long to
//! fit in the single-line STATIC that is 20px high
//! ([`OPERATION_LABEL_H`](crate::presentation::dialogs::file_progress_dialog)). It is the job
//! list of #2019 that reads `target`, and that list shows it in **separate columns** (kind /
//! target) — there is no API that folds the verb and the target into one sentence. No consumer of
//! the folded form actually appeared, so an unused assembly is not left behind.

/// The operation label of one submitted job.
///
/// `PartialEq` exists because the test that checks whether the submission route was entered by
/// "whether the label was consumed" (`assert_eq!(current_op_label, None)` in
/// `src/presentation/command_handler/tests.rs`) uses an equality comparison of
/// `Option<OpLabel>`.
#[derive(Clone, Debug, PartialEq)]
pub struct OpLabel {
    /// The generic text of the operation (such as `progress-operation-copy`). This is all the
    /// progress dialog shows.
    pub operation: String,
    /// The target summary ("report.txt and 3 more → D:\backup"). Some operations have none.
    pub target: Option<String>,
}

impl OpLabel {
    /// Creates a label that holds only the verb.
    pub fn new(operation: String) -> Self {
        Self {
            operation,
            target: None,
        }
    }

    /// Adds the target summary (builder).
    pub fn with_target(mut self, target: String) -> Self {
        self.target = Some(target);
        self
    }
}

/// Assembles the target summary.
///
/// - Both the names and **the destination always** go through
///   [`display_safe`](crate::domain::suspicious_name::display_safe) (#1987). Because `fl!` uses
///   `set_use_isolating(false)`, a remaining bidirectional control character (such as `U+202E`)
///   can flip the appearance of **the sequence after itself as well**. **The destination must
///   not be passed through untouched** — what the caller passes is a hand-typed archive name or
///   `VirtualPath::address_bar_path()`, and both can contain any spelling. Even if only the name
///   side is expanded, the same display spoofing gets in from the destination side.
/// - If `names` has one entry, it is the expanded name itself ("expanded" = the bidirectional
///   controls are written out as `<U+XXXX>`).
/// - If `names` has several entries, it is the first expanded name plus `op-target-many`
///   (`count` is the `N` of "and N more", so it is `names.len() - 1`).
/// - If `names` is empty, it is an empty string.
/// - If `dest` is `Some`, the string assembled above is joined with `dest` by
///   `op-target-to-dest`.
pub fn summarize_targets(names: &[String], dest: Option<&str>) -> String {
    let safe = |s: &str| crate::domain::suspicious_name::display_safe(s).into_owned();
    let joined = match names {
        [] => String::new(),
        [only] => safe(only),
        [first, rest @ ..] => crate::fl!(
            "op-target-many",
            name = safe(first),
            count = rest.len().to_string()
        ),
    };
    match dest {
        Some(dest) => crate::fl!("op-target-to-dest", target = joined, dest = safe(dest)),
        None => joined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_label_new_has_no_target() {
        let label = OpLabel::new("動詞".to_string());
        assert!(label.target.is_none());
        assert_eq!(label.operation, "動詞");
    }

    #[test]
    fn with_target_sets_the_target() {
        let label = OpLabel::new("動詞".to_string()).with_target("対象".to_string());
        assert_eq!(label.target.as_deref(), Some("対象"));
    }

    #[test]
    fn summarize_targets_uses_the_name_alone_for_a_single_item() {
        let names = vec!["report.txt".to_string()];
        assert_eq!(summarize_targets(&names, None), "report.txt");
    }

    #[test]
    fn summarize_targets_folds_the_rest_into_a_count() {
        crate::tests::i18n::init_i18n();
        let names = vec![
            "report.txt".to_string(),
            "photo.png".to_string(),
            "notes.md".to_string(),
        ];
        let expected = crate::fl!(
            "op-target-many",
            name = "report.txt".to_string(),
            count = "2".to_string()
        );
        assert_eq!(summarize_targets(&names, None), expected);
    }

    #[test]
    fn summarize_targets_appends_the_destination() {
        crate::tests::i18n::init_i18n();
        let names = vec!["report.txt".to_string()];
        let expected = crate::fl!(
            "op-target-to-dest",
            target = "report.txt".to_string(),
            dest = "D:\\backup".to_string()
        );
        assert_eq!(summarize_targets(&names, Some("D:\\backup")), expected);
    }

    #[test]
    fn summarize_targets_opens_bidi_controls_in_names() {
        let names = vec!["photo\u{202E}exe.png".to_string()];
        let result = summarize_targets(&names, None);
        assert!(
            !result.contains('\u{202E}'),
            "a raw U+202E remains unless display_safe is applied: {result:?}"
        );
    }

    /// A check that the destination is composed as an argument of `fl!` **needs the loader to be
    /// initialized**.
    ///
    /// `fl!` returns the message ID as it is when uninitialized (#1663), so what was passed as
    /// an argument does not appear in the output. If one writes only "does not contain a raw
    /// `U+202E`" without knowing that, it **stays green even under a mutation that removes
    /// `display_safe`** (measured while handling the review of PR#2031).
    ///
    /// **The positive control is covered by "the expanded spelling is present".** If the
    /// composition did not happen, the spelling containing `<U+202E>` does not appear, and if it
    /// happened but did not expand, the raw control character remains — a single assert catches
    /// both.
    fn safe_spelling(s: &str) -> String {
        crate::domain::suspicious_name::display_safe(s).into_owned()
    }

    /// Display spoofing also gets in from the destination side (a PR#2031 review finding). What
    /// the caller passes is a hand-typed archive name or `address_bar_path()`, which can contain
    /// any spelling just like a name.
    #[test]
    fn summarize_targets_opens_bidi_controls_in_the_destination() {
        crate::tests::i18n::init_i18n();
        let dest = "D:\\back\u{202E}pud";
        let names = vec!["report.txt".to_string()];
        let result = summarize_targets(&names, Some(dest));
        assert!(
            result.contains(&safe_spelling(dest)),
            "the destination is present in its display_safe spelling (if it is not, the \
             composition did not happen or the controls were not expanded): {result:?}"
        );
        assert!(
            !result.contains('\u{202E}'),
            "a raw U+202E remains unless the destination goes through display_safe: {result:?}"
        );
    }

    /// Both the name and the destination are expanded — **both**. They are included together so
    /// that an implementation that applies it to only one side does not go green.
    #[test]
    fn summarize_targets_opens_bidi_controls_on_both_sides() {
        crate::tests::i18n::init_i18n();
        let first = "photo\u{202E}exe.png";
        let dest = "D:\\back\u{202E}pud";
        let names = vec![first.to_string(), "b.txt".to_string()];
        let result = summarize_targets(&names, Some(dest));
        assert!(
            result.contains(&safe_spelling(first)) && result.contains(&safe_spelling(dest)),
            "both the name and the destination are present in their display_safe spelling: {result:?}"
        );
        assert!(
            !result.contains('\u{202E}'),
            "both the name and the destination go through display_safe: {result:?}"
        );
    }
}
