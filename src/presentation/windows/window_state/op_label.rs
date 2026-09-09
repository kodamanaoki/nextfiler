//! ジョブ投入の操作ラベル（#2018）。
//!
//! 「動詞」（`progress-operation-copy` のような汎用文言）と「対象の要約」（「report.txt ほか
//! 3 件 → D:\backup」のような、何を・どこへ扱っているかの一言）を分けて持つ。
//!
//! **文言の組み立てが presentation 側にある理由**: `JobManager`（application 層）はジョブの
//! 種別を `op_type: usize` としてしか持たない（`define_file_ops!` が単一ソースの数値表を
//! 宣言し、`completion_route` がそこから完了時の扱いを引く）。文言そのもの（`fl!` の解決）は
//! Fluent ローダーという UI の関心事で、application 層へ持ち込むと `fl!` への依存が
//! ビジネスロジックへ漏れる。動詞・対象名の**組み立て**は投入する側（このモジュール）が持ち、
//! `JobManager` はそれを不透明な文字列として運ぶだけにしてある。
//!
//! **進捗ダイアログには `operation` だけを出す。** `target` は高さ 20px の単一行 STATIC
//! （[`OPERATION_LABEL_H`](crate::presentation::dialogs::file_progress_dialog)）に収まらない
//! 長さになりうるため、[`Self::describe`] が組む「動詞: 対象」の全文はこの PR の時点では
//! どこからも呼ばれない——#2019 のジョブ一覧が読む先として用意してある。

/// 投入済みジョブ 1 件の操作ラベル。
///
/// `PartialEq` があるのは、投入経路に入ったかを「ラベルが消費されたか」で見るテスト
/// （`src/presentation/command_handler/tests.rs` の `assert_eq!(current_op_label, None)`）が
/// `Option<OpLabel>` の等価比較を使うため。
#[derive(Clone, Debug, PartialEq)]
pub struct OpLabel {
    /// 操作の汎用文言（`progress-operation-copy` など）。進捗ダイアログが出すのはこれだけ。
    pub operation: String,
    /// 対象の要約（「report.txt ほか 3 件 → D:\backup」）。持たない操作もある。
    pub target: Option<String>,
}

impl OpLabel {
    /// 動詞だけを持つラベルを作る。
    pub fn new(operation: String) -> Self {
        Self {
            operation,
            target: None,
        }
    }

    /// 対象の要約を足す（builder）。
    pub fn with_target(mut self, target: String) -> Self {
        self.target = Some(target);
        self
    }

    /// 「動詞: 対象」の全文。#2019 のジョブ一覧が読む API で、この PR の時点では本番の
    /// 呼び出し元はまだ無い。
    pub fn describe(&self) -> String {
        match &self.target {
            Some(target) => crate::fl!(
                "op-label-with-target",
                operation = self.operation.clone(),
                target = target.clone()
            ),
            None => self.operation.clone(),
        }
    }
}

/// 対象の要約を組む。
///
/// - 名前も**宛先も必ず** [`display_safe`](crate::domain::suspicious_name::display_safe) を通す
///   （#1987）。`fl!` は `set_use_isolating(false)` のため、残った双方向制御文字（`U+202E` 等）は
///   **自分より後ろの並びまで**見た目を反転させうる。**宛先を素通しにしてはいけない**——
///   呼び出し側が渡すのは手入力の書庫名や `VirtualPath::address_bar_path()` で、どちらも
///   任意の綴りを含みうる。名前側だけ開いても、宛先側から同じ表示偽装が入る。
/// - `names` が 1 件なら、開いた名前そのもの。
/// - `names` が複数件なら、先頭の開いた名前 ＋ `op-target-many`（`count` は「ほか N 件」の
///   `N` なので `names.len() - 1`）。
/// - `names` が空なら空文字。
/// - `dest` が `Some` なら、上で組んだ文字列を `op-target-to-dest` で `dest` と連結する。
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
    fn describe_without_a_target_is_just_the_operation() {
        let label = OpLabel::new("動詞".to_string());
        assert_eq!(label.describe(), "動詞");
    }

    #[test]
    fn describe_with_a_target_uses_the_with_target_message() {
        let label = OpLabel::new("動詞".to_string()).with_target("対象".to_string());
        assert_eq!(
            label.describe(),
            crate::fl!(
                "op-label-with-target",
                operation = "動詞".to_string(),
                target = "対象".to_string()
            )
        );
    }

    #[test]
    fn summarize_targets_uses_the_name_alone_for_a_single_item() {
        let names = vec!["report.txt".to_string()];
        assert_eq!(summarize_targets(&names, None), "report.txt");
    }

    #[test]
    fn summarize_targets_folds_the_rest_into_a_count() {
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
            "display_safe を通していないと生の U+202E が残る: {result:?}"
        );
    }

    /// 宛先が `fl!` の引数として合成される検査には、**ローダーの初期化が要る**。
    ///
    /// `fl!` は未初期化ならメッセージ ID をそのまま返す（#1663）ので、引数に何を渡したかは
    /// 出力に現れない。それを知らずに「生の `U+202E` を含まないこと」だけを書くと、
    /// **`display_safe` を外す変異でも緑のまま**になる（PR#2031 のレビュー対応中に実測）。
    ///
    /// **陽性対照は「開いた綴りが載っていること」で兼ねる。** 合成が起きていなければ
    /// `<U+202E>` を含む綴りは現れず、合成が起きていて開いていなければ生の制御文字が残る
    /// ——どちらも 1 つの assert が捉える。
    fn safe_spelling(s: &str) -> String {
        crate::domain::suspicious_name::display_safe(s).into_owned()
    }

    /// 宛先の側からも表示偽装は入る（PR#2031 のレビュー指摘）。呼び出し側が渡すのは手入力の
    /// 書庫名や `address_bar_path()` で、名前と同じく任意の綴りを含みうる。
    #[test]
    fn summarize_targets_opens_bidi_controls_in_the_destination() {
        let _ = crate::infrastructure::i18n::init(None);
        let dest = "D:\\back\u{202E}pud";
        let names = vec!["report.txt".to_string()];
        let result = summarize_targets(&names, Some(dest));
        assert!(
            result.contains(&safe_spelling(dest)),
            "宛先が display_safe を通った綴りで載っていること（載っていなければ合成が\
             起きていないか、開いていない）: {result:?}"
        );
        assert!(
            !result.contains('\u{202E}'),
            "宛先を display_safe に通していないと生の U+202E が残る: {result:?}"
        );
    }

    /// 名前も宛先も**両方**開くこと。片方だけ通す実装で緑にならないよう、同時に含める。
    #[test]
    fn summarize_targets_opens_bidi_controls_on_both_sides() {
        let _ = crate::infrastructure::i18n::init(None);
        let first = "photo\u{202E}exe.png";
        let dest = "D:\\back\u{202E}pud";
        let names = vec![first.to_string(), "b.txt".to_string()];
        let result = summarize_targets(&names, Some(dest));
        assert!(
            result.contains(&safe_spelling(first)) && result.contains(&safe_spelling(dest)),
            "名前と宛先の双方が display_safe を通った綴りで載っていること: {result:?}"
        );
        assert!(
            !result.contains('\u{202E}'),
            "名前と宛先の双方を display_safe に通すこと: {result:?}"
        );
    }
}
