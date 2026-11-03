//! Pins that [`i18n::resolved_like`] holds **even when the locale switches while the value is being
//! produced** (the review finding of #1663 / PR #1679).
//!
//! # What this protects
//!
//! `fl!` returns the message ID as it is when the loader is uninitialized. `i18n::LOADER` is one
//! per process, and in the same lib test binary many tests initialize it with
//! `crate::tests::i18n::init_i18n`, so a form that draws the "resolved result" and the "expected
//! value" **once each** fails with only one of them translated if the initialization completes
//! between the two. The phenomenon at filing (`assert_eq!(labels, vec!["tree-section-wsl", …])`)
//! was the extreme case of this, and failed every time when the initialization had finished first.
//! Even building the expected value with `tr` / `fl!` only narrows the window; the race remains.
//!
//! `resolved_like` draws the expected value **twice, before and after** the production, and
//! accepts a match with either. Even when a switch falls in between, one of the two draws is
//! always made in the same state as the production.
//!
//! # Why this is a separate test file
//!
//! Here the loader is switched with `change_language`. Running in parallel with other tests in
//! the same binary would change the language they read from under them. Integration tests run as
//! separate processes per file, so this one file is given to itself to isolate it (the same reason
//! and the same shape as `tests/error_locale_deferral_test.rs` /
//! `tests/auth_callback_page_locale_test.rs`, with only one test).
//!
//! It also depends on **the process starting uninitialized**. The `None → Some` transition can be
//! made only once per process (`change_language` never returns to `None`), and the race at filing
//! was exactly that transition, so this cannot be shared with other tests.

use nextfiler::infrastructure::i18n;

/// A key whose value does not change across the production (`WSL` is common to en and ja). Used
/// for the check that spans the loader's **initialization** — the ID when uninitialized, `WSL`
/// when initialized, so they reliably differ.
const SHARED_KEY: &str = "tree-section-wsl";

/// A key whose value differs between en and ja (`Home` / `ホーム`). Used for the check that spans
/// a **language switch**.
const TRANSLATED_KEY: &str = "tree-home";

#[test]
fn the_predicate_survives_a_switch_while_the_value_is_produced() {
    // ── 1. Producing while uninitialized matches straightforwardly ───────────
    assert_eq!(
        i18n::current_language_code(),
        None,
        "this process should start uninitialized (other tests are mixed in)"
    );
    let unresolved = i18n::resolved_like(SHARED_KEY, || i18n::tr(SHARED_KEY))
        .expect("when uninitialized, both sides are the ID and match");
    assert_eq!(unresolved, SHARED_KEY);

    // ── 2. The initialization completes while producing (the race at filing itself) ──
    //
    // `None → Some` can be made only once per process, so it is used up here.
    let produced = i18n::resolved_like(SHARED_KEY, || {
        let text = i18n::tr(SHARED_KEY); // still uninitialized → ID
        i18n::change_language(Some("en".to_string())).expect("switching to en should succeed");
        text
    })
    .expect("even if the initialization completes mid-production, the value at production time should be accepted as a resolved result");

    // That the form that draws the expected value **only once after the production** (= the way
    // it was written before the fix) would have mismatched.
    // Without this, we cannot tell whether the `expect` above passed because "no switch happened
    // at all".
    assert_eq!(
        produced, SHARED_KEY,
        "it was uninitialized at production time"
    );
    assert_ne!(
        produced,
        i18n::tr(SHARED_KEY),
        "the switch did not actually happen; this check is vacuous"
    );

    // ── 3. The language switches right before the production (the "after" draw is what counts) ──
    let switched = i18n::resolved_like(TRANSLATED_KEY, || {
        i18n::change_language(Some("ja".to_string())).expect("switching to ja should succeed");
        i18n::tr(TRANSLATED_KEY) // resolved in ja
    })
    .expect("even if it switches right before the production, the value at production time should be accepted as a resolved result");
    assert_eq!(switched, i18n::tr(TRANSLATED_KEY), "it is resolved in ja");
    assert_ne!(
        switched, TRANSLATED_KEY,
        "the ja translation was not drawn (the catalog loading is not working)"
    );

    // ── 4. A value that came from a different key is not let through ─────────
    //
    // If "a match with either of before and after is enough" is loosened too much, the predicate
    // passes whatever is given.
    i18n::resolved_like(TRANSLATED_KEY, || i18n::tr(SHARED_KEY))
        .expect_err("the resolved result of a different key must not pass");
    i18n::resolved_like(TRANSLATED_KEY, || "まったく別の文字列".to_string())
        .expect_err("a string that is not a resolved result must not pass");
}
