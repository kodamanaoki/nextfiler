//! Do not let each test write the deadline for waiting on an asynchronous result in seconds
//! (#1689).
//!
//! # Why a machine enforces this
//!
//! With `recv_timeout(Duration::from_secs(5))` waiting for a worker thread's result, the writer's
//! intent is only "do not wait forever if it is broken", but **in practice it is a latency check
//! of "it must arrive within 5 seconds"**. Measured on a 20-core machine, the time until the
//! completion notification arrives is at most 92ms with no load, stretches to 2.3s when the CPU is
//! saturated, and with still more load it exceeded 5 seconds and **the test actually failed**.
//!
//! The set of tests that fail changes from run to run, and a run in isolation is always green, so
//! a red of this shape takes the most effort to isolate the cause of. Even if one place is fixed,
//! **it comes back with the same probability from the next line written the same way**, so the
//! way of writing is what gets restricted.
//!
//! # The shape of the restriction
//!
//! - **Do not pass `Duration::from_secs(<literal>)` to `recv_timeout`.** Waiting in seconds has
//!   no use other than "waiting for a result to arrive", and its upper bound is consolidated in
//!   [`nextfiler::tests::wait::ASYNC_RESULT_TIMEOUT`].
//! - **Do not build a deadline with `Instant::now() + Duration::from_secs(<literal>)`.** A
//!   hand-written polling loop also uses the same upper bound and measures the deadline by elapsed
//!   time (addition can panic on overflow; #1155). [`nextfiler::tests::wait::until`] is that form.
//!
//! # What it does not cover
//!
//! - **Waits with `from_millis`.** A negative check that looks for "does not come" (expecting
//!   `Err(Timeout)` from `recv_timeout(200ms)`) has **the wait time itself as the content of the
//!   check**, so it must not be extended.
//! - **A deadline passed as a variable** (`recv_timeout(Duration::from_secs(secs))` /
//!   `recv_timeout(remaining)`). Either the caller makes "after how many seconds it gives up" the
//!   subject of the check (the junction cycle detection of #1516, for one), or it is a remaining
//!   time decided at run time. Both differ in intent from a hard-coded literal.
//! - **`wait_until_armed(Duration::from_secs(10))`.** There is a negative side that says the
//!   watcher **does not start up** (`assert!(!watcher.wait_until_armed(…))`), and there the short
//!   upper bound is the content of the check.

mod common;
use common::{lex, line_of, rel, rust_files};

/// Returns the position (the index of `)`) where the match of `open` closes, in `haystack` from
/// `from` on.
fn matching_paren(haystack: &str, open: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The form with all whitespace dropped. Spellings like `Duration :: from_secs ( 5 )` give the same
/// form.
fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Whether the argument is `Duration::from_secs(<numeric literal>)` (the `std::time::` prefixed
/// form is also checked).
fn is_literal_secs(arg: &str) -> bool {
    let arg = squeeze(arg);
    let arg = arg.strip_prefix("std::time::").unwrap_or(&arg);
    let Some(inner) = arg
        .strip_prefix("Duration::from_secs(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit() || c == '_')
}

/// Lists the arguments of `recv_timeout(…)` from `masked` (`(position, argument)`).
fn recv_timeout_args(masked: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("recv_timeout(") {
        let open = from + hit + "recv_timeout".len();
        if let Some(close) = matching_paren(masked, open) {
            out.push((open, masked[open + 1..close].to_string()));
            from = close;
        } else {
            from = open + 1;
        }
    }
    out
}

/// No literal deadline in seconds is passed straight to `recv_timeout`.
#[test]
fn recv_timeout_does_not_take_a_literal_second_budget() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("cannot read the Rust source");
        let lexed = lex(&src);
        for (at, arg) in recv_timeout_args(&lexed.masked) {
            if is_literal_secs(&arg) {
                violations.push(format!(
                    "{}:{} — recv_timeout({})",
                    rel(&path),
                    line_of(&src, at),
                    squeeze(&arg)
                ));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "the deadline for waiting on a result is hard-coded in seconds (fails under load). \
         Use `nextfiler::tests::wait::ASYNC_RESULT_TIMEOUT`:\n  {}",
        violations.join("\n  ")
    );
}

/// A hand-written polling loop does not build its deadline with `Instant::now() + <seconds
/// literal>`.
#[test]
fn hand_rolled_deadlines_do_not_add_a_literal_second_budget() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("cannot read the Rust source");
        let lexed = lex(&src);
        let squeezed = squeeze(&lexed.masked);
        // Search the whitespace-dropped form, and on a hit look through the original sequence too,
        // to print the line on the original source side.
        if !squeezed.contains("Instant::now()+Duration::from_secs(")
            && !squeezed.contains("Instant::now()+std::time::Duration::from_secs(")
        {
            continue;
        }
        let mut from = 0usize;
        while let Some(hit) = lexed.masked[from..].find("Instant::now()") {
            let at = from + hit;
            // `masked` is the result of collapsing comments and literals into blanks, so it is
            // effectively ASCII, but the slice is cut after backing up to a character boundary
            // (splitting a boundary panics).
            let mut end = (at + 80).min(lexed.masked.len());
            while !lexed.masked.is_char_boundary(end) {
                end -= 1;
            }
            let tail = squeeze(&lexed.masked[at..end]);
            let tail = tail.strip_prefix("Instant::now()+").unwrap_or("");
            let tail = tail.strip_prefix("std::time::").unwrap_or(tail);
            if let Some(rest) = tail.strip_prefix("Duration::from_secs(")
                && rest
                    .split(')')
                    .next()
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            {
                violations.push(format!("{}:{}", rel(&path), line_of(&src, at)));
            }
            from = at + "Instant::now()".len();
        }
    }
    assert!(
        violations.is_empty(),
        "a deadline is built with `Instant::now() + <seconds>`. Use `nextfiler::tests::wait::until` \
         (the upper bound is shared, and the deadline is measured by elapsed time):\n  {}",
        violations.join("\n  ")
    );
}

/// A pinning test for the scan itself. It pins **both the forms that pass and the forms that
/// fail** — with only the failing side, making the decision "always false" would still be green.
#[test]
fn the_scan_distinguishes_literal_budgets_from_the_allowed_forms() {
    let bad = "rx.recv_timeout(Duration::from_secs(5)).unwrap();";
    assert!(
        recv_timeout_args(&lex(bad).masked)
            .iter()
            .any(|(_, arg)| is_literal_secs(arg))
    );

    for good in [
        // The shared upper bound
        "rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT).unwrap();",
        // A negative check (looking for "does not come")
        "rx.recv_timeout(Duration::from_millis(200)).unwrap_err();",
        // The caller decides the number of seconds
        "rx.recv_timeout(std::time::Duration::from_secs(secs)).unwrap();",
        // A remaining time decided at run time
        "rx.recv_timeout(remaining).ok();",
    ] {
        assert!(
            !recv_timeout_args(&lex(good).masked)
                .iter()
                .any(|(_, arg)| is_literal_secs(arg)),
            "a form that should pass was reported as a violation: {good}"
        );
    }

    // An example inside a comment is masked out (the job of `lex`).
    let commented = "// rx.recv_timeout(Duration::from_secs(5));";
    assert!(recv_timeout_args(&lex(commented).masked).is_empty());
}
