//! A common helper for i18n initialization in tests (#2404).
//!
//! An uninitialized `fl!` / `tr` **returns the message key as it is**. A test that verifies the
//! interpolation of a bookmark name or a count, or the contents of a translation, must call
//! [`init_i18n`] at the start. If it does not, the test becomes order-dependent, passing only in
//! the order where another test of the same test binary initialized it first, and fails when run
//! alone (#2401).
//!
//! The convention of not writing keys directly into expected values
//! (`tests/i18n_key_expectation_test.rs`) applies as it is to the tests that call this.

use std::sync::Once;

static INIT: Once = Once::new();

/// Initializes the i18n loader (it may be called any number of times).
///
/// - The language is always `None` (the OS locale). Tests do not switch the locale. `LOADER` is
///   one for the whole process, so switching it spills over to other tests running in parallel
///   (the same reason as the note on `ftl_message` in
///   `presentation/dialogs/layout_constants.rs`). If a value per language is needed, read the ftl
///   directly.
/// - `i18n::init` returns `Err` (already initialized) from the second time on, but that is a
///   state where the loader is in, so it is discarded as harmless. `Once` makes concurrent calls
///   wait until completion, so being initialized is guaranteed at the time it returns.
pub fn init_i18n() {
    INIT.call_once(|| {
        let _ = crate::infrastructure::i18n::init(None);
    });
    assert!(
        crate::infrastructure::i18n::LOADER
            .read()
            .expect("i18n LOADER lock poisoned")
            .is_some(),
        "after init_i18n the i18n loader must be initialized"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key without arguments that really exists in the ftl, compared against the resolved
    /// result. Both the resolution and the comparison draw from this one.
    const PROBE_KEY: &str = "common-ok";

    /// It does not break when called twice, and after the call a translation is actually returned
    /// (not the key as it is). That the loader is in is asserted by `init_i18n` itself, so what
    /// this looks at is the resolved result.
    #[test]
    fn init_i18n_leaves_the_loader_initialized() {
        init_i18n();
        init_i18n();
        let resolved = crate::infrastructure::i18n::tr(PROBE_KEY);
        assert_ne!(
            resolved, PROBE_KEY,
            "if it is still the key, it is uninitialized"
        );
    }
}
