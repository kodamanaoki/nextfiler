//! The sort rule for file names (#1357). Provides a "natural order" that compares runs of digits as
//! numbers.
//!
//! The default name sort is the dictionary order of the lowercased name, so it lines up as `1.txt`
//! / `10.txt` / `2.txt`. In Explorer the natural order by `StrCmpLogicalW` is the default, and it
//! lines up as `1 / 2 / 10`. This module implements that order **by itself**.
//!
//! # Why `StrCmpLogicalW` is not called directly
//!
//! Sorting a million items takes on the order of 20 million comparisons. Calling a shlwapi function
//! for every comparison would make the existing sort (#540), which was brought down to the 300 ms
//! range with precomputed keys, worse by an order of magnitude. Instead, [`natural_key`] builds,
//! only once per item, a **collation key whose byte-wise dictionary order matches the natural
//! order**, and the comparison itself is kept at the level of `memcmp`.
//!
//! The rules were matched by measuring the real `StrCmpLogicalW` (the
//! `natural_matches_strcmplogicalw` test checks against the real Windows API as the reference
//! implementation). However, the behavior of `StrCmpLogicalW` is not a documented contract, so what
//! this module promises is the rules below themselves, not "identical to `StrCmpLogicalW` for every
//! input".
//!
//! # The ordering rules
//!
//! The lowercased name is split into "runs of ASCII digits (digit runs)" and "other characters",
//! and compared from the start.
//!
//! - Digit runs are compared with each other **as numbers** (`2 < 10`).
//! - When the numbers are equal, **the one with more leading zeros comes first** (`001 < 01 < 1`).
//! - A digit run and a non-digit character are compared as if the digits occupied the ordinal band
//!   `'0'..='9'` (`a! < a1 < ab`).
//! - Case is not distinguished (the caller passes a lowercased name).
//! - Only ASCII digits are treated as digits (full-width digits and kanji numerals are ordinary
//!   characters).

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// Whether natural-order sorting is enabled. **One per process**.
///
/// A single setting (`[sort] natural`) that affects the whole app, and it must be read both from
/// the enumeration worker thread's
/// [`sort_in_display_order`](crate::application::item_model::sort_in_display_order) and from the
/// model construction on the UI thread. If each received the flag separately, then when they
/// diverged it would be "the enumeration result in natural order, the model in dictionary order",
/// and the invariant that the binary search of differential insertion depends on (`order` is sorted
/// by the current comparison function) would be silently broken. Pulling it into a single source
/// makes them structurally unable to diverge. It has the same standing as the language setting
/// (`infrastructure::i18n::LOADER`). The initial value is the same as the default of the setting
/// (so that code running before the settings are loaded does not run with a different default).
static NATURAL_SORT: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_NATURAL_SORT);

/// Whether natural-order sorting is enabled.
pub fn natural_sort_enabled() -> bool {
    NATURAL_SORT.load(AtomicOrdering::Relaxed)
}

/// Sets whether natural-order sorting is enabled. Called when the startup settings are applied and
/// when it is changed in the settings dialog.
///
/// A model that has already been built keeps the mode from when it was created (because the way
/// keys are built changes). To reflect it in the display, the caller calls `set_natural_sort` of
/// each model or rebuilds the list.
pub fn set_natural_sort_enabled(enabled: bool) {
    NATURAL_SORT.store(enabled, AtomicOrdering::Relaxed);
}

/// An RAII guard that pins whether natural order is enabled, only for the duration of a test.
///
/// The flag is one per process, so tests that build models affect each other (`cargo test` runs
/// tests in parallel on multiple threads of the same process). This guard **serializes the tests
/// that touch the flag** with a dedicated `Mutex`, and restores the original value on `Drop`. Tests
/// that only read the flag are not covered, so tests that build models may be written assuming the
/// default value (ON).
#[cfg(test)]
pub(crate) struct NaturalSortGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl NaturalSortGuard {
    /// Pins natural order to `natural`. While the guard is alive, other guards are made to wait.
    pub(crate) fn set(natural: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // Even if another test panicked and poisoned it, what it protects is just a bool, so we can
        // continue.
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = natural_sort_enabled();
        set_natural_sort_enabled(natural);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for NaturalSortGuard {
    fn drop(&mut self) {
        set_natural_sort_enabled(self.previous);
    }
}

/// Builds the collation key of a name. `name_lower` is the **already lowercased** name.
///
/// The dictionary order of the returned bytes is the order given by the rules at the top of the
/// module. If `natural` is false, it returns the bytes of the lowercase name itself (= the same
/// order as the conventional `String` comparison), so the order with natural order OFF exactly
/// matches that before #1357.
///
/// The argument is taken by ownership rather than by borrow so that, when OFF, the lowercase name
/// is reused as is and no extra allocation is added (this function is called from generating the
/// cache keys of a million items).
pub fn name_sort_key(name_lower: String, natural: bool) -> Box<[u8]> {
    if natural {
        natural_key(&name_lower)
    } else {
        name_lower.into_bytes().into_boxed_slice()
    }
}

/// Builds the natural-order collation key from an already lowercased name.
///
/// # Encoding
///
/// Non-digit bytes are copied as is (the byte order of UTF-8 is the code point order, so non-ASCII
/// also keeps the conventional order). One digit run is encoded with the following 4 elements:
///
/// | Element | Purpose |
/// | --- | --- |
/// | `0x30` (`'0'`) | The digit band marker. It is compared with non-digit characters **by this byte**, so a digit run fits in the ordinal band `'0'..='9'` |
/// | Significant digit count (ascending encoding) | The digit count without leading zeros. If the counts differ, the magnitude of the number is decided (`2` < `10`) |
/// | ASCII of the significant digits | If the counts are the same, dictionary order = numeric order |
/// | Leading zero count (descending encoding) | A tiebreaker when the values are equal. The one with more comes first (`001` < `01` < `1`) |
///
/// The length is not squeezed into 1 byte but written with the variable-length encoding of
/// [`push_len_asc`] / [`push_len_desc`], so the order does not break even when the digit count or
/// leading zeros exceed 255.
pub fn natural_key(name_lower: &str) -> Box<[u8]> {
    let bytes = name_lower.as_bytes();
    // A digit run grows by about 3 bytes over the original with "marker + length + digits +
    // tiebreaker".
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let run = &bytes[start..i];
            let sig_start = run.iter().position(|b| *b != b'0').unwrap_or(run.len());
            let (zeros, sig) = (sig_start, &run[sig_start..]);
            out.push(b'0');
            push_len_asc(&mut out, sig.len());
            out.extend_from_slice(sig);
            push_len_desc(&mut out, zeros);
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out.into()
}

/// Writes a length `n` in a variable-length form where "the larger it is, the larger the byte
/// sequence". Lines up `n / 255` bytes of `0xFF`, then 1 byte of remainder. It is monotonic even at
/// boundaries, as in `254` -> `[0xFE]` / `255` -> `[0xFF, 0x00]`.
fn push_len_asc(out: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(0xFF);
        n -= 255;
    }
    out.push(n as u8);
}

/// Writes each byte of [`push_len_asc`] inverted (= "the larger it is, the **smaller** the byte
/// sequence"). A descending encoding is needed because the one with more leading zeros is placed
/// first.
fn push_len_desc(out: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(0x00);
        n -= 255;
    }
    out.push(!(n as u8));
}

/// Compares two lowercased names in natural order. A sequential version for callers that want to do
/// without building [`natural_key`] (a tree that holds no key, #1357).
///
/// `natural_cmp(a, b) == natural_key(a).cmp(&natural_key(b))` always holds
/// (`natural_cmp_agrees_with_natural_key` checks this).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        match (ab.get(i), bb.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&x), Some(&y)) => {
                let (dx, dy) = (x.is_ascii_digit(), y.is_ascii_digit());
                if dx && dy {
                    let (ord, ni, nj) = cmp_digit_run(ab, i, bb, j);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    i = ni;
                    j = nj;
                } else {
                    // If only one side is a digit, compare with the digit side as the start of the
                    // band `'0'` (a non-digit never becomes `'0'..='9'`, so it always settles).
                    let cx = if dx { b'0' } else { x };
                    let cy = if dy { b'0' } else { y };
                    match cx.cmp(&cy) {
                        Ordering::Equal => {
                            i += 1;
                            j += 1;
                        }
                        ord => return ord,
                    }
                }
            }
        }
    }
}

/// Compares the digit runs at the start of `ab[i..]` and `bb[j..]`, and returns `(result, i right
/// after the run, j right after the run)`. The caller must have confirmed that both are digits.
fn cmp_digit_run(ab: &[u8], i: usize, bb: &[u8], j: usize) -> (Ordering, usize, usize) {
    let ea = run_end(ab, i);
    let eb = run_end(bb, j);
    let (za, sa) = split_zeros(&ab[i..ea]);
    let (zb, sb) = split_zeros(&bb[j..eb]);
    // Significant digit count -> dictionary order of the significant digits (= magnitude of the
    // number) -> descending leading-zero count.
    let ord = sa
        .len()
        .cmp(&sb.len())
        .then_with(|| sa.cmp(sb))
        .then_with(|| zb.cmp(&za));
    (ord, ea, eb)
}

/// The end of the digit run in `bytes[from..]` (the position of the first non-digit, or the end if
/// none).
fn run_end(bytes: &[u8], from: usize) -> usize {
    let mut k = from;
    while k < bytes.len() && bytes[k].is_ascii_digit() {
        k += 1;
    }
    k
}

/// Splits a digit run into `(leading zero count, significant digits)`. If all are zeros, the
/// significant digits are empty.
fn split_zeros(run: &[u8]) -> (usize, &[u8]) {
    let z = run.iter().position(|b| *b != b'0').unwrap_or(run.len());
    (z, &run[z..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A corpus shared by the verification of the rules, the cross-check of the 2 implementations,
    /// and the comparison with `StrCmpLogicalW`. It covers the position and length of digit runs,
    /// leading zeros, the boundary with non-digits, and non-ASCII.
    const CORPUS: &[&str] = &[
        "",
        "a",
        "b",
        "z",
        "a!",
        "a1",
        "a2",
        "a9",
        "a10",
        "a11",
        "a100",
        "ab",
        "a1b",
        "a01b",
        "a001b",
        "a0001b",
        "a1b1",
        "a1b01",
        "a01b1",
        "a01b01",
        "0",
        "00",
        "000",
        "1",
        "01",
        "001",
        "2",
        "02",
        "9",
        "10",
        "099",
        "100",
        "file",
        "file1",
        "file2",
        "file10",
        "file20",
        "file9",
        "file 1",
        "file 10",
        "file-1",
        "file_1",
        "file_10.txt",
        "file_2.txt",
        "test_001.txt",
        "test_2.txt",
        "v1.9",
        "v1.10",
        "v1.9.1",
        "1e10",
        "2e2",
        "第1章",
        "第10章",
        "第2章",
        "１０",
        "９",
        "ｆile1",
    ];

    /// The dictionary order of the collation key matches [`natural_cmp`].
    ///
    /// The sequential comparison (tree) and the collation key (list) are separate implementations
    /// of the same rules, so fixing only one would make the list and the tree order differently.
    /// Cross-checking every pair prevents drift.
    #[test]
    fn natural_cmp_agrees_with_natural_key() {
        for a in CORPUS {
            let ka = natural_key(a);
            for b in CORPUS {
                let kb = natural_key(b);
                assert_eq!(
                    natural_cmp(a, b),
                    ka.cmp(&kb),
                    "natural_cmp and natural_key disagree: {a:?} vs {b:?}"
                );
            }
        }
    }

    /// The rules themselves. Numeric comparison, the leading-zero tiebreak, and the boundary
    /// between digits and non-digits.
    #[test]
    fn digit_runs_compare_as_numbers() {
        let cases: &[(&str, &str, Ordering)] = &[
            // Compared as numbers (in dictionary order it would be "a10" < "a2").
            ("a2", "a10", Ordering::Less),
            ("file9", "file10", Ordering::Less),
            ("v1.9", "v1.10", Ordering::Less),
            // When the values are equal, the one with more leading zeros comes first.
            ("001", "01", Ordering::Less),
            ("01", "1", Ordering::Less),
            ("a0001b", "a1b", Ordering::Less),
            ("000", "00", Ordering::Less),
            // A digit run occupies the ordinal band '0'..='9'.
            ("a!", "a1", Ordering::Less),
            ("a1", "ab", Ordering::Less),
            ("a 1", "a1", Ordering::Less),
            // Prefix match, empty.
            ("a", "a1", Ordering::Less),
            ("", "a", Ordering::Less),
            ("a1", "a1", Ordering::Equal),
            // The As/R example in the Issue body goes the opposite way in Explorer
            // (StrCmpLogicalW).
            ("test_2.txt", "test_001.txt", Ordering::Greater),
            // Only ASCII digits are treated as digits (full-width ones are ordinary characters).
            ("１０", "９", Ordering::Less),
        ];
        for (a, b, want) in cases {
            assert_eq!(natural_cmp(a, b), *want, "natural_cmp({a:?}, {b:?})");
            assert_eq!(
                natural_key(a).cmp(&natural_key(b)),
                *want,
                "natural_key({a:?}) vs natural_key({b:?})"
            );
        }
    }

    /// The order does not break even with digit counts and leading zeros over 255 (the boundary of
    /// the variable-length length encoding).
    #[test]
    fn long_digit_runs_keep_their_order() {
        for (la, lb) in [(254, 255), (255, 256), (509, 510), (1, 300)] {
            let a = "1".repeat(la);
            let b = "1".repeat(lb);
            assert_eq!(
                natural_cmp(&a, &b),
                Ordering::Less,
                "digit count {la} vs {lb}"
            );
            assert_eq!(natural_key(&a).cmp(&natural_key(&b)), Ordering::Less);
        }
        // The one with more leading zeros comes first. The value is the same 1.
        for (za, zb) in [(254, 255), (255, 256), (509, 510), (1, 300)] {
            let a = format!("{}1", "0".repeat(za));
            let b = format!("{}1", "0".repeat(zb));
            assert_eq!(
                natural_cmp(&a, &b),
                Ordering::Greater,
                "leading zeros {za} vs {zb}"
            );
            assert_eq!(natural_key(&a).cmp(&natural_key(&b)), Ordering::Greater);
        }
    }

    /// The collation key with natural order OFF is the lowercase name itself (= the same order as
    /// the `String` comparison before #1357).
    #[test]
    fn disabled_key_is_the_plain_lowercase_name() {
        for s in CORPUS {
            assert_eq!(&*name_sort_key(s.to_string(), false), s.as_bytes());
        }
        for a in CORPUS {
            for b in CORPUS {
                assert_eq!(
                    name_sort_key(a.to_string(), false).cmp(&name_sort_key(b.to_string(), false)),
                    a.cmp(b),
                    "the OFF order disagrees with plain dictionary order: {a:?} vs {b:?}"
                );
            }
        }
    }

    /// Confirms that sorting the whole corpus is consistent (it is a total order).
    #[test]
    fn natural_order_is_a_total_order() {
        for a in CORPUS {
            for b in CORPUS {
                assert_eq!(
                    natural_cmp(a, b),
                    natural_cmp(b, a).reverse(),
                    "antisymmetry is broken: {a:?} vs {b:?}"
                );
                for c in CORPUS {
                    if natural_cmp(a, b).is_le() && natural_cmp(b, c).is_le() {
                        assert!(
                            natural_cmp(a, c).is_le(),
                            "transitivity is broken: {a:?} <= {b:?} <= {c:?}"
                        );
                    }
                }
            }
        }
    }

    /// A "skeleton" with digit runs collapsed to `#`. Used to tell apart names where the part other
    /// than digits is identical and the positions of the digit runs are also the same (`"a1b"` ->
    /// `"a#b"` / `"ab1"` -> `"ab#"`).
    fn skeleton(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut in_digits = false;
        for c in s.chars() {
            if c.is_ascii_digit() {
                if !in_digits {
                    out.push('#');
                    in_digits = true;
                }
            } else {
                out.push(c);
                in_digits = false;
            }
        }
        out
    }

    /// Cross-checks against Windows' `StrCmpLogicalW` (the implementation of Explorer's order) as
    /// the reference implementation.
    ///
    /// It compares **only pairs with the same skeleton** -- that is, names that differ only in the
    /// content of the digit runs. What #1357 changes is only the handling of digit runs, and
    /// matching Explorer there is the goal of this Issue.
    ///
    /// Pairs with different skeletons are excluded because the **non-digit part** of
    /// `StrCmpLogicalW` is Windows' linguistic collation (equivalent to `CompareStringW`), not code
    /// point order. The disagreements confirmed by measurement:
    ///
    /// | Pair | `StrCmpLogicalW` | Code point order |
    /// | --- | --- | --- |
    /// | `"file1"` / `"file-1"` | `file1 < file-1` | `file-1 < file1` (`-` is `0x2D`) |
    /// | `"a"` / `"１０"` | `１０ < a` | `a < １０` (full-width is `0xEF..`) |
    ///
    /// NextFiler's name sort is in code point order both before and after #1357, and changing that
    /// would be a separate matter of introducing full-locale collation. In other words, what this
    /// module promises is the rules at the top of the module, not agreement with `StrCmpLogicalW`
    /// for every input.
    #[test]
    fn natural_matches_strcmplogicalw_when_only_digits_differ() {
        use windows::core::HSTRING;
        let mut compared = 0;
        for a in CORPUS {
            let ha = HSTRING::from(*a);
            for b in CORPUS {
                if skeleton(a) != skeleton(b) {
                    continue;
                }
                let hb = HSTRING::from(*b);
                let want = unsafe {
                    windows::Win32::UI::Shell::StrCmpLogicalW(
                        windows::core::PCWSTR(ha.as_ptr()),
                        windows::core::PCWSTR(hb.as_ptr()),
                    )
                };
                assert_eq!(
                    natural_cmp(a, b),
                    want.cmp(&0),
                    "disagrees with StrCmpLogicalW: {a:?} vs {b:?}"
                );
                compared += 1;
            }
        }
        // Prevents breaking the skeleton check so that it "compares zero pairs and is therefore
        // green".
        assert!(
            compared > 100,
            "too few pairs were cross-checked: {compared}"
        );
    }
}
