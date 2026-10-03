//! テストの i18n 初期化の共通補助（#2404）。
//!
//! 未初期化の `fl!` / `tr` は**メッセージキーをそのまま返す**。登録名・件数の差し込みや
//! 訳文の中身を検証するテストは、先頭で [`init_i18n`] を呼ぶこと。呼ばないと、同じテスト
//! バイナリの他のテストが先に初期化した順でだけ通る実行順依存になり、単独実行で落ちる
//! （#2401）。
//!
//! 期待値にキーを直書きしない規約（`tests/i18n_key_expectation_test.rs`）は、これを呼ぶ
//! テストにもそのまま掛かる。

use std::sync::Once;

static INIT: Once = Once::new();

/// i18n ローダーを初期化する（何度呼んでもよい）。
///
/// - 言語は常に `None`（OS ロケール）。テストからロケールを切り替えない。`LOADER` は
///   プロセス全体で 1 つなので、切り替えると並行に走る他のテストへ波及する
///   （`presentation/dialogs/layout_constants.rs` の `ftl_message` の注意と同じ理由）。
///   言語ごとの値が要るなら ftl を直接読む。
/// - `i18n::init` は 2 回目以降 `Err`（既に初期化済み）を返すが、それはローダーが入って
///   いる状態なので無害として捨てる。`Once` は同時呼び出しを完了まで待たせるので、戻った
///   時点で初期化済みが保証される。
pub fn init_i18n() {
    INIT.call_once(|| {
        let _ = crate::infrastructure::i18n::init(None);
    });
    assert!(
        crate::infrastructure::i18n::LOADER
            .read()
            .expect("i18n LOADER lock poisoned")
            .is_some(),
        "init_i18n の後は i18n ローダーが初期化済みでなければならない"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解決結果と比べる、ftl に実在する引数なしキー。解決も比較もこの 1 つから引く。
    const PROBE_KEY: &str = "common-ok";

    /// 2 回呼んでも壊れず、呼んだ後は実際に訳文が返る（キーのままではない）。
    /// ローダーが入っていることは `init_i18n` 自身が assert するので、ここが見るのは解決結果。
    #[test]
    fn init_i18n_leaves_the_loader_initialized() {
        init_i18n();
        init_i18n();
        let resolved = crate::infrastructure::i18n::tr(PROBE_KEY);
        assert_ne!(resolved, PROBE_KEY, "キーのままなら未初期化");
    }
}
