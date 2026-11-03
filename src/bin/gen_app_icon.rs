//! Rebuilds the app icon `assets/icons/nextfiler.ico` from the SVG (#2193).
//!
//! ```text
//! cargo run --bin gen_app_icon -- [SVG] [ICO]
//! ```
//!
//! If the arguments are omitted, it is `assets/icons/nextfiler.svg` ->
//! `assets/icons/nextfiler.ico` (relative to the current directory). How the contents are decided
//! lives in [`nextfiler::app_icon`]. This holds only the input and output — if it held the
//! decisions, `tests/app_icon_test.rs` could not call them.
//!
//! On failure it **exits with exit code 1 without writing anything**.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let svg_path = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("assets/icons/nextfiler.svg"));
    let ico_path = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("assets/icons/nextfiler.ico"));

    let svg = match std::fs::read(&svg_path) {
        Ok(svg) => svg,
        Err(why) => {
            eprintln!("cannot read {}: {why}", svg_path.display());
            return ExitCode::FAILURE;
        }
    };

    let ico = match nextfiler::app_icon::build_ico(&svg) {
        Ok(ico) => ico,
        Err(why) => {
            eprintln!("cannot build the icon: {why}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = ico_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(why) = std::fs::create_dir_all(parent)
    {
        eprintln!("cannot create {}: {why}", parent.display());
        return ExitCode::FAILURE;
    }
    // Write everything to a temporary file in the same directory and then swap it in. `fs::write`
    // first truncates the existing `.ico`, so an I/O error midway (disk full and the like) leaves
    // the correct existing asset empty or as a partial file. On failure the existing `.ico` is
    // not touched.
    let dir = ico_path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut tmp = match tempfile::NamedTempFile::new_in(dir.unwrap_or(std::path::Path::new("."))) {
        Ok(tmp) => tmp,
        Err(why) => {
            eprintln!(
                "cannot create a temporary file next to {}: {why}",
                ico_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    if let Err(why) =
        std::io::Write::write_all(&mut tmp, &ico).and_then(|()| tmp.as_file().sync_all())
    {
        eprintln!("cannot write {}: {why}", ico_path.display());
        return ExitCode::FAILURE;
    }
    if let Err(why) = tmp.persist(&ico_path) {
        eprintln!("cannot swap it into {}: {}", ico_path.display(), why.error);
        return ExitCode::FAILURE;
    }

    println!(
        "wrote to {}: {} entries",
        ico_path.display(),
        nextfiler::app_icon::SIZES.len()
    );
    ExitCode::SUCCESS
}
