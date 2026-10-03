//! クラウドのプレースホルダーを expose する互換モードの切り替えが、`sync_status.rs` の
//! スレッド単位 RAII だけに閉じていること（#2397）。
//!
//! # なぜ機械で押さえるか
//!
//! 本アプリのプロセス既定は `PHCM_DISGUISE_PLACEHOLDER` で、cldflt は Cloud Files
//! （OneDrive / iCloud）のプレースホルダーから `FILE_ATTRIBUTE_REPARSE_POINT` と reparse tag
//! を隠す（フォルダーは `0x10`、ファイルはハイドレート状態によらず `0x20` 系に見える。
//! 2026-10-03 にアプリの `list_directory` で実測）。コピー・同期・エクスポート・フラット表示・
//! 検索などの再帰走査は `FileItem::is_reparse_point()` で一律に「降りない／飛ばす」が、
//! それで OneDrive の中身を取りこぼさないのは**この偽装があるから**である。
//!
//! expose モード（`PHCM_EXPOSE_PLACEHOLDERS`）では同じ項目がすべて reparse point
//! （ファイルは `FileType::Symlink`）に見え、上の走査は OneDrive の中身を**黙って落とす**。
//! 誰かがプロセス全体を expose にしても、あるいは別のスレッドで expose にしたまま列挙しても、
//! テストは緑のまま（CI に OneDrive は無い）で、利用者のコピーからファイルが欠ける。
//! 破られても何も起きない関門なので、出口で形を縛る。
//!
//! # 縛りの形
//!
//! - `RtlSetProcessPlaceholderCompatibilityMode` は `src/` のどこにも書かない。
//! - `RtlSetThreadPlaceholderCompatibilityMode` は `src/infrastructure/sync_status.rs`
//!   （属性照会 1 回だけを expose にして戻す `ExposePlaceholders`）にだけ書く。そこから
//!   消えたら赤にする——許可の行が空回りしたまま残らないように。
//!
//! 縛りはファイル単位で、`sync_status.rs` の中で `ExposePlaceholders` をどう使うかまでは見ない。
//! コメントと文字列は [`common::lex`] で潰してから見る（説明文に関数名を書いても違反にしない）。

mod common;

const PROCESS_MODE_SETTER: &str = "RtlSetProcessPlaceholderCompatibilityMode";
const THREAD_MODE_SETTER: &str = "RtlSetThreadPlaceholderCompatibilityMode";
const THREAD_MODE_ALLOWED: &str = "src/infrastructure/sync_status.rs";

/// `rel`（リポジトリ相対・`/` 区切り）のソース `src` の違反行と、許可ファイルで
/// thread 版を見たか。
fn scan(rel: &str, src: &str) -> (Vec<String>, bool) {
    let code = common::lex(src).masked;
    let mut violations = Vec::new();
    let mut allowed_seen = false;
    for (byte, _) in code.match_indices(PROCESS_MODE_SETTER) {
        violations.push(format!(
            "{rel}:{}: {PROCESS_MODE_SETTER}（プロセス全体の互換モード変更）",
            common::line_of(src, byte)
        ));
    }
    for (byte, _) in code.match_indices(THREAD_MODE_SETTER) {
        if rel == THREAD_MODE_ALLOWED {
            allowed_seen = true;
        } else {
            violations.push(format!(
                "{rel}:{}: {THREAD_MODE_SETTER}（{THREAD_MODE_ALLOWED} 以外）",
                common::line_of(src, byte)
            ));
        }
    }
    (violations, allowed_seen)
}

#[test]
fn placeholder_expose_is_confined_to_sync_status() {
    let mut violations = Vec::new();
    let mut allowed_seen = false;
    for path in common::rust_files() {
        let rel = common::rel(&path);
        if !rel.starts_with("src/") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read source");
        let (found, seen) = scan(&rel, &src);
        violations.extend(found);
        allowed_seen |= seen;
    }
    assert!(
        violations.is_empty(),
        "プレースホルダーの互換モードを変えている箇所がある。expose にすると OneDrive / iCloud の\n\
         項目が reparse point に見え、is_reparse_point() で止める再帰走査が中身を黙って落とす\n\
         （#2397）:\n{}",
        violations.join("\n")
    );
    assert!(
        allowed_seen,
        "{THREAD_MODE_ALLOWED} から {THREAD_MODE_SETTER} が消えた。許可の行を外すこと"
    );
}

/// 判定そのものの陽性・陰性。落ちる条件: 禁じた呼び出しを見逃す／コメント・文字列中の
/// 名前を違反にする／許可ファイルの thread 版を違反にする。
#[test]
fn scan_flags_calls_but_not_comments_or_strings() {
    let calls = "fn f() {\n    unsafe { RtlSetProcessPlaceholderCompatibilityMode(2) };\n    \
                 unsafe { RtlSetThreadPlaceholderCompatibilityMode(2) };\n}\n";
    let (v, seen) = scan("src/domain/x.rs", calls);
    assert_eq!(v.len(), 2, "{v:?}");
    assert!(v[0].contains(":2:") && v[0].contains(PROCESS_MODE_SETTER));
    assert!(v[1].contains(":3:") && v[1].contains(THREAD_MODE_SETTER));
    assert!(!seen);

    let mentions = "// RtlSetProcessPlaceholderCompatibilityMode\n\
                    /// RtlSetThreadPlaceholderCompatibilityMode\n\
                    const S: &str = \"RtlSetProcessPlaceholderCompatibilityMode\";\n";
    assert_eq!(scan("src/domain/x.rs", mentions), (vec![], false));

    let thread = "fn g() { unsafe { RtlSetThreadPlaceholderCompatibilityMode(2) }; }\n";
    assert_eq!(scan(THREAD_MODE_ALLOWED, thread), (vec![], true));
}
