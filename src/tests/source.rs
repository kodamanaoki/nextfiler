//! A common entry point for reading, for tests that read their own source and constrain how it
//! is written (#2039).
//!
//! `include_str!` hands over the bytes as they are. On a machine whose working tree is CRLF
//! (`core.autocrlf=true`), applying an LF-based pattern such as `"\n}\n"` directly to the result
//! of `include_str!` matches nothing. CI always runs with LF, so it stays green and only the
//! development machine turns red. What fails then is not the check target itself but a later
//! `expect`, so it takes the form "you notice that something is broken but cannot tell why".
//!
//! The working tree itself is pinned to LF by `.gitattributes` (`* text=auto eol=lf`), but that
//! does not take effect on a checkout made before the declaration (it stays CRLF until it is
//! re-expanded) or on a new file that an editor created with CRLF. So the reading side levels it
//! too — `source_of!` always levels to LF before returning. That nothing directly does
//! `include_str!("….rs")` is held down by a scan in `tests/source_reading_eol_test.rs`.

/// Returns the contents of `$file` with CRLF leveled to LF.
///
/// The relative path of `include_str!` is resolved against **the file that calls the macro**
/// (`macro_rules!` inherits the call position = `source_callsite`), so each test can pass its own
/// name (for example `"job_list.rs"`) as before.
#[macro_export]
macro_rules! source_of {
    ($file:literal) => {
        ::std::primitive::str::replace(include_str!($file), "\r\n", "\n")
    };
}

#[cfg(test)]
mod tests {
    /// That the fixture stays CRLF, and that `source_of!` really levels it to LF.
    ///
    /// If the first assert fails, it means "the fixture is no longer CRLF" (the `-text`
    /// declaration of `.gitattributes` came off, or it was flattened by re-expanding the working
    /// tree), and this check itself is in a state where it verifies nothing. If the second fails,
    /// `source_of!` is not leveling.
    #[test]
    fn the_funnel_strips_carriage_returns() {
        let raw = include_str!("fixtures/crlf_sample.txt");
        assert!(
            raw.contains("\r\n}\r\n"),
            "the fixture is not CRLF (check the `-text` declaration of `.gitattributes` or the \
             expansion of the working tree). If this breaks, this test verifies nothing: {raw:?}"
        );

        let leveled = crate::source_of!("fixtures/crlf_sample.txt");
        assert!(
            !leveled.contains('\r'),
            "source_of! did not remove all of the \\r: {leveled:?}"
        );
        assert!(
            leveled.contains("\n}\n"),
            "the result of source_of! does not contain the LF \"\\n}}\\n\": {leveled:?}"
        );
    }
}
