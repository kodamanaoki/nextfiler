//! Writes out the `THIRD-PARTY-LICENSES.md` bundled with the release artifacts (#1513).
//!
//! ```text
//! cargo run --bin gen_third_party_licenses -- <output path> [repository root]
//! ```
//!
//! How the contents are decided lives in [`nextfiler::third_party_licenses`]. This holds only the
//! input and output — if it held the decisions, `tests/third_party_licenses_test.rs` could not
//! call them.
//!
//! On failure it **exits with exit code 1 without writing anything**. Stopping the release is
//! better than distributing with notices missing.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(output) = args.next().map(PathBuf::from) else {
        eprintln!(
            "usage: gen_third_party_licenses <output path> [repository root]\n\
             If the repository root is omitted, the current directory is used."
        );
        return ExitCode::FAILURE;
    };
    let repo_root = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let notices = match nextfiler::third_party_licenses::collect(&repo_root) {
        Ok(notices) => notices,
        Err(why) => {
            eprintln!("cannot collect the license notices: {why}");
            return ExitCode::FAILURE;
        }
    };

    let rendered = match nextfiler::third_party_licenses::render(
        &notices,
        "NextFiler",
        env!("CARGO_PKG_VERSION"),
    ) {
        Ok(rendered) => rendered,
        Err(why) => {
            eprintln!("cannot build the license notices: {why}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
        && let Err(why) = std::fs::create_dir_all(parent)
    {
        eprintln!("cannot create {}: {why}", parent.display());
        return ExitCode::FAILURE;
    }
    if let Err(why) = std::fs::write(&output, rendered) {
        eprintln!("cannot write {}: {why}", output.display());
        return ExitCode::FAILURE;
    }

    let synthesized = notices.iter().filter(|n| n.synthesized()).count();
    println!(
        "wrote to {}: {} crates ({synthesized} of them supplemented with the SPDX standard text)",
        output.display(),
        notices.len()
    );
    ExitCode::SUCCESS
}
