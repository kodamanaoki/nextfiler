//! Writes out the `THIRD-PARTY-LICENSES.md` bundled with the release artifacts (#1513), and with
//! `--sbom` the CycloneDX SBOM next to it (#3209).
//!
//! ```text
//! cargo run --bin gen_third_party_licenses -- <output path> [repository root] [--sbom <path>] [--target <triple>]
//! ```
//!
//! The crates are those a build for `--target` compiles (the default is the host target of
//! `rustc -vV`, which is what the release build, made without `--target`, compiles for), so the
//! notice and the SBOM describe the executable they ship with. `--target all` lists every
//! platform's dependencies.
//!
//! How the contents are decided lives in [`nextfiler::third_party_licenses`]. This holds only the
//! input and output — if it held the decisions, `tests/third_party_licenses_test.rs` could not
//! call them. The notice and the SBOM are built from **one** collection, so they cannot list
//! different crates.
//!
//! On failure it **exits with exit code 1 and leaves every output path as it was** (an earlier
//! notice or SBOM is neither deleted nor half-replaced). Stopping the release is better than
//! distributing with notices missing, or with a notice whose SBOM is missing. The two outputs must
//! be different files.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nextfiler::third_party_licenses::{self, SbomMetadata};

const USAGE: &str = "usage: gen_third_party_licenses <output path> [repository root] [--sbom <path>] \
                     [--target <triple>]\n\
                     If the repository root is omitted, the current directory is used.\n\
                     If the target is omitted, the host target of `rustc -vV` is used.";

fn main() -> ExitCode {
    let mut positional = Vec::new();
    let mut sbom = None;
    let mut target = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--sbom" {
            let Some(path) = args.next() else {
                eprintln!("--sbom needs a path\n{USAGE}");
                return ExitCode::FAILURE;
            };
            sbom = Some(PathBuf::from(path));
        } else if arg == "--target" {
            let Some(triple) = args.next() else {
                eprintln!("--target needs a target triple\n{USAGE}");
                return ExitCode::FAILURE;
            };
            target = Some(triple);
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

    let target = match target.map_or_else(third_party_licenses::host_target, Ok) {
        Ok(target) => target,
        Err(why) => {
            eprintln!("cannot tell the build target: {why}");
            return ExitCode::FAILURE;
        }
    };
    let collection = match third_party_licenses::collect_graph_for(&repo_root, &target) {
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

    if let [(notice, _), (sbom, _)] = outputs.as_slice()
        && same_destination(notice, sbom)
    {
        eprintln!(
            "the notice and the SBOM would both be written to {}; give them different paths",
            notice.display()
        );
        return ExitCode::FAILURE;
    }
    if let Err(why) = install_all(&outputs) {
        eprintln!("{why}");
        return ExitCode::FAILURE;
    }

    let notices = &collection.notices;
    let synthesized = notices.iter().filter(|n| n.synthesized()).count();
    println!(
        "wrote to {}: {} crates for {target} ({synthesized} of them supplemented with the SPDX \
         standard text)",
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

/// Whether two output paths name the same file, however they are spelled (case, `.`, `..`,
/// relative or absolute). Windows file names are compared without case.
fn same_destination(a: &Path, b: &Path) -> bool {
    fn identity(path: &Path) -> String {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| {
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => {
                    let parent = if parent.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        parent
                    };
                    std::fs::canonicalize(parent)
                        .map(|parent| parent.join(name))
                        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or(path.into()))
                }
                _ => std::path::absolute(path).unwrap_or(path.into()),
            }
        });
        resolved.to_string_lossy().to_lowercase()
    }
    identity(a) == identity(b)
}

/// Puts every output in place, or leaves every destination as it was.
///
/// Each content is first written next to its destination (`<name>.partial`); only when all of
/// them are written are the destinations replaced. A file that already stands at a destination is
/// moved aside (`<name>.previous`) and put back if a later step fails, so a failed run never
/// deletes or half-replaces an earlier notice or SBOM.
fn install_all(outputs: &[(PathBuf, String)]) -> Result<(), String> {
    fn sibling(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        path.with_file_name(name)
    }

    for (path, _) in outputs {
        if path.is_dir() {
            return Err(format!("{} is a directory", path.display()));
        }
    }

    // 1. Write every content to its staging file.
    let mut staged: Vec<PathBuf> = Vec::new();
    let mut failure = None;
    for (path, content) in outputs {
        let partial = sibling(path, ".partial");
        let result = (|| {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|why| format!("cannot create {}: {why}", parent.display()))?;
            }
            std::fs::write(&partial, content)
                .map_err(|why| format!("cannot write {}: {why}", partial.display()))
        })();
        staged.push(partial);
        if let Err(why) = result {
            failure = Some(why);
            break;
        }
    }
    if let Some(why) = failure {
        for partial in &staged {
            let _ = std::fs::remove_file(partial);
        }
        return Err(why);
    }

    // 2. Move each staging file into place, keeping what stood there until all have moved.
    let mut moved_aside: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut placed: Vec<&Path> = Vec::new();
    let mut failure = None;
    for ((path, _), partial) in outputs.iter().zip(&staged) {
        if path.exists() {
            let previous = sibling(path, ".previous");
            if let Err(why) = std::fs::rename(path, &previous) {
                failure = Some(format!("cannot move {} aside: {why}", path.display()));
                break;
            }
            moved_aside.push((path.clone(), previous));
        }
        if let Err(why) = std::fs::rename(partial, path) {
            failure = Some(format!("cannot write {}: {why}", path.display()));
            break;
        }
        placed.push(path);
    }
    if let Some(why) = failure {
        for path in placed {
            let _ = std::fs::remove_file(path);
        }
        for (path, previous) in moved_aside {
            let _ = std::fs::rename(previous, path);
        }
        for partial in &staged {
            let _ = std::fs::remove_file(partial);
        }
        return Err(why);
    }
    for (_, previous) in moved_aside {
        let _ = std::fs::remove_file(previous);
    }
    Ok(())
}
