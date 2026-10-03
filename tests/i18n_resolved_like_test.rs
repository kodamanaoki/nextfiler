//! [`i18n::resolved_like`] が**値を産出している最中にロケールが切り替わっても**成立すること
//! を固定する（#1663 / PR #1679 のレビュー指摘）。
//!
//! # 何を守るか
//!
//! `fl!` はローダー未初期化ならメッセージ ID をそのまま返す。`i18n::LOADER` はプロセス全体で
//! 1 つで、同じ lib テストバイナリでは多くのテストが `crate::tests::i18n::init_i18n` で
//! 初期化するため、「解決結果」と「期待値」を**1 回ずつ引く**形は、その合間に初期化が完了すると片方だけ
//! 訳文になって落ちる。起票時の現象（`assert_eq!(labels, vec!["tree-section-wsl", …])`）は
//! その極端な場合で、初期化が先に済んでいれば毎回落ちた。期待値を `tr` / `fl!` で作っても、
//! 窓が狭くなるだけで競合は残る。
//!
//! `resolved_like` は期待値を産出の**前後 2 回**引き、どちらかと一致すればよいとする。
//! 切り替えが挟まっても、2 回のうち一方は必ず産出と同じ状態で引けている。
//!
//! # なぜ独立したテストファイルなのか
//!
//! ここでは `change_language` でローダーを切り替える。同じバイナリ内の他のテストと並行に
//! 走ると、相手が読む言語を横から変えてしまう。結合テストはファイルごとに別プロセスなので、
//! この 1 ファイルを専有させて隔離する（`tests/error_locale_deferral_test.rs` /
//! `tests/auth_callback_page_locale_test.rs` と同じ理由・同じ形で、テストは 1 本だけ）。
//!
//! **プロセスが未初期化で始まる**ことにも依存している。`None → Some` の遷移は 1 プロセスに
//! 1 回しか作れず（`change_language` は `None` へ戻さない）、起票時の競合はまさにその遷移
//! なので、ここを他のテストと共有するわけにいかない。

use nextfiler::infrastructure::i18n;

/// 産出の前後で値が変わらないキー（`WSL` は en / ja 共通）。ローダーの**初期化**を跨ぐ
/// 検査に使う——未初期化なら ID、初期化済みなら `WSL` で、確実に食い違う。
const SHARED_KEY: &str = "tree-section-wsl";

/// en と ja で値が違うキー（`Home` / `ホーム`）。**言語の切り替え**を跨ぐ検査に使う。
const TRANSLATED_KEY: &str = "tree-home";

#[test]
fn the_predicate_survives_a_switch_while_the_value_is_produced() {
    // ── 1. 未初期化のまま産出すれば、素直に一致する ──────────────────────
    assert_eq!(
        i18n::current_language_code(),
        None,
        "このプロセスは未初期化で始まるはず（他のテストが混ざっている）"
    );
    let unresolved = i18n::resolved_like(SHARED_KEY, || i18n::tr(SHARED_KEY))
        .expect("未初期化なら両辺とも ID で一致する");
    assert_eq!(unresolved, SHARED_KEY);

    // ── 2. 産出の最中に初期化が完了する（起票時の競合そのもの）──────────
    //
    // `None → Some` は 1 プロセスに 1 回しか作れないので、ここで使い切る。
    let produced = i18n::resolved_like(SHARED_KEY, || {
        let text = i18n::tr(SHARED_KEY); // まだ未初期化 → ID
        i18n::change_language(Some("en".to_string())).expect("en へ切り替えられるはず");
        text
    })
    .expect("産出の最中に初期化が完了しても、産出時点の値は解決結果と認められるはず");

    // 期待値を**産出の後に 1 回だけ**引く形（＝直す前の書き方）なら食い違っていたこと。
    // これが無いと、上の `expect` が「そもそも切り替えが起きていない」ために通ったのか
    // 区別できない。
    assert_eq!(produced, SHARED_KEY, "産出時点は未初期化だった");
    assert_ne!(
        produced,
        i18n::tr(SHARED_KEY),
        "切り替えが実際に起きていない。この検査が空回りしている"
    );

    // ── 3. 産出の直前に言語が切り替わる（期待値の「後」の側が効く）────────
    let switched = i18n::resolved_like(TRANSLATED_KEY, || {
        i18n::change_language(Some("ja".to_string())).expect("ja へ切り替えられるはず");
        i18n::tr(TRANSLATED_KEY) // ja で解決
    })
    .expect("産出の直前に切り替わっても、産出時点の値は解決結果と認められるはず");
    assert_eq!(switched, i18n::tr(TRANSLATED_KEY), "ja で解決されている");
    assert_ne!(
        switched, TRANSLATED_KEY,
        "ja の訳文が引けていない（カタログの読み込みが効いていない）"
    );

    // ── 4. 別のキーから来た値は通さない ────────────────────────────────
    //
    // 「前後どちらかと一致すればよい」を緩めすぎると、何を渡しても通る述語になる。
    i18n::resolved_like(TRANSLATED_KEY, || i18n::tr(SHARED_KEY))
        .expect_err("別のキーの解決結果を通してはならない");
    i18n::resolved_like(TRANSLATED_KEY, || "まったく別の文字列".to_string())
        .expect_err("解決結果でない文字列を通してはならない");
}
