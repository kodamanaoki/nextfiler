//! Writes out the `THIRD-PARTY-LICENSES.md` bundled with the release artifacts (#1513), and with
//! `--sbom` the CycloneDX SBOM next to it (#3209).
//!
//! ```text
//! cargo run --bin gen_third_party_licenses -- <output path> [repository root] [--sbom <path>]
//! ```
//!
//! How the contents are decided lives in [`nextfiler::third_party_licenses`]. This holds only the
//! input and output — if it held the decisions, `tests/third_party_licenses_test.rs` could not
//! call them. The notice and the SBOM are built from **one** collection, so they cannot list
//! different crates.
//!
//! On failure it **exits with exit code 1 without leaving anything written**. Stopping the release
//! is better than distributing with notices missing, or with a notice whose SBOM is missing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nextfiler::third_party_licenses::{self, SbomMetadata};

const USAGE: &str = "usage: gen_third_party_licenses <output path> [repository root] [--sbom <path>]\n\
                     If the repository root is omitted, the current directory is used.";

fn main() -> ExitCode {
    let mut positional = Vec::new();
    let mut sbom = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--sbom" {
            let Some(path) = args.next() else {
                eprintln!("--sbom needs a path\n{USAGE}");
                return ExitCode::FAILURE;
            };
            sbom = Some(PathBuf::from(path));
        } else if arg.starts_with('-') {
            // `--sbom=path` and the like would otherwise be taken as the repository root.
            eprintln!("unknown option `{arg}`\n{USAGE}");
            return ExitCode::FAILURE;
        } else {
            positional.push(PathBuf::from(arg));
        }
    }
    if positional.is_empty() || positional.len() > 2 {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    let output = positional.remove(0);
    let repo_root = positional.pop().unwrap_or_else(|| PathBuf::from("."));

    let collection = match third_party_licenses::collect_graph(&repo_root) {
        Ok(collection) => collection,
        Err(why) => {
            eprintln!("cannot collect the license notices: {why}");
            return ExitCode::FAILURE;
        }
    };

    let rendered = match third_party_licenses::render(
        &collection.notices,
        "NextFiler",
        env!("CARGO_PKG_VERSION"),
    ) {
        Ok(rendered) => rendered,
        Err(why) => {
            eprintln!("cannot build the license notices: {why}");
            return ExitCode::FAILURE;
        }
    };

    // Everything is rendered before anything is written, so a failure leaves no half-made output.
    let mut outputs = vec![(output, rendered)];
    if let Some(sbom) = sbom {
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let serial_number = third_party_licenses::new_serial_number();
        let meta = SbomMetadata {
            product: "NextFiler",
            version: env!("CARGO_PKG_VERSION"),
            license: env!("CARGO_PKG_LICENSE"),
            repository: Some(env!("CARGO_PKG_REPOSITORY")).filter(|url| !url.is_empty()),
            tool: env!("CARGO_BIN_NAME"),
            tool_version: env!("CARGO_PKG_VERSION"),
            timestamp: &timestamp,
            serial_number: &serial_number,
        };
        match third_party_licenses::render_cyclonedx(&collection, &meta) {
            Ok(bom) => outputs.push((sbom, bom)),
            Err(why) => {
                eprintln!("cannot build the SBOM: {why}");
                return ExitCode::FAILURE;
            }
        }
    }

    let mut written: Vec<&Path> = Vec::new();
    for (path, content) in &outputs {
        if let Err(why) = write_file(path, content) {
            eprintln!("{why}");
            // Do not leave the notice behind without its SBOM (or the other way round), nor the
            // partly written file itself.
            for done in written.into_iter().chain([path.as_path()]) {
                let _ = std::fs::remove_file(done);
            }
            return ExitCode::FAILURE;
        }
        written.push(path);
    }

    let notices = &collection.notices;
    let synthesized = notices.iter().filter(|n| n.synthesized()).count();
    println!(
        "wrote to {}: {} crates ({synthesized} of them supplemented with the SPDX standard text)",
        outputs[0].0.display(),
        notices.len()
    );
    if let Some((path, _)) = outputs.get(1) {
        println!(
            "wrote the CycloneDX {} SBOM to {}: {} components",
            third_party_licenses::CYCLONEDX_SPEC_VERSION,
            path.display(),
            notices.len()
        );
    }
    ExitCode::SUCCESS
}

fn write_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|why| format!("cannot create {}: {why}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|why| format!("cannot write {}: {why}", path.display()))
}
