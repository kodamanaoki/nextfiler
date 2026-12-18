//! The per-user data folder has a single source (#3418).
//!
//! `infrastructure::app_paths` resolves the folder once (default, or the
//! `NEXTFILER_USER_DATA_DIR` override). A store that reads `dirs::data_dir` itself would keep
//! writing to the default folder in a process started with another one, **silently mixing two
//! data sets**. Nobody notices the bypass on their own, so a machine pins that the call appears
//! in `src/infrastructure/app_paths.rs` only.
//!
//! The target is not narrowed by extension. Only files that cannot be read as text are excluded,
//! and the test confirms all of them are under [`common::BINARY_PLACES`] and that scanned count +
//! excluded count == total count (an exclusion discards, so a miscount would pass silently).

mod common;

use std::fmt::Write as _;
use std::fs;

const FORBIDDEN: &str = "dirs::data_dir";
const SINGLE_SOURCE: &str = "src/infrastructure/app_paths.rs";

#[test]
fn only_app_paths_reads_the_platform_data_dir() {
    let files: Vec<_> = common::all_files()
        .into_iter()
        .filter(|path| common::rel(path).starts_with("src/"))
        .collect();
    assert!(!files.is_empty(), "no file under src/ was found");

    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    let mut violations = String::new();
    let mut in_single_source = 0usize;

    for path in &files {
        let rel = common::rel(path);
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(rel);
                continue;
            }
        };
        scanned += 1;
        for (i, line) in text.lines().enumerate() {
            if !line.contains(FORBIDDEN) {
                continue;
            }
            if rel == SINGLE_SOURCE {
                // Only a real read counts: the module's own doc comment names the call too, and
                // would keep this check green after the call itself moved away.
                if common::fn_scan::code_part(line).contains(FORBIDDEN) {
                    in_single_source += 1;
                }
            } else {
                let _ = writeln!(violations, "  {rel}:{}: {}", i + 1, line.trim());
            }
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "files dropped out of the scan were miscounted"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !common::is_allowed_binary(rel))
        .collect();
    assert!(
        stray.is_empty(),
        "files that cannot be read as text are outside {:?}:\n{stray:#?}",
        common::BINARY_PLACES
    );
    assert!(
        in_single_source > 0,
        "`{FORBIDDEN}` no longer appears in {SINGLE_SOURCE}; the scan or the single source moved"
    );
    assert!(
        violations.is_empty(),
        "`{FORBIDDEN}` must be read only in {SINGLE_SOURCE} (use \
         `infrastructure::app_paths::user_data_dir`):\n{violations}"
    );
}
