//! アプリアイコン `assets/icons/nextfiler.ico` を SVG から作り直す（#2193）。
//!
//! ```text
//! cargo run --bin gen_app_icon -- [SVG] [ICO]
//! ```
//!
//! 引数を省略すると `assets/icons/nextfiler.svg` → `assets/icons/nextfiler.ico`
//! （カレントディレクトリ相対）。中身の決め方は [`nextfiler::app_icon`] にある。ここは
//! 入出力だけを持つ——判定を持たせると `tests/app_icon_test.rs` から引けなくなる。
//!
//! 失敗したら**何も書かずに終了コード 1 で落ちる**。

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
            eprintln!("{} を読めない: {why}", svg_path.display());
            return ExitCode::FAILURE;
        }
    };

    let ico = match nextfiler::app_icon::build_ico(&svg) {
        Ok(ico) => ico,
        Err(why) => {
            eprintln!("アイコンを組めない: {why}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = ico_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(why) = std::fs::create_dir_all(parent)
    {
        eprintln!("{} を作れない: {why}", parent.display());
        return ExitCode::FAILURE;
    }
    if let Err(why) = std::fs::write(&ico_path, &ico) {
        eprintln!("{} を書けない: {why}", ico_path.display());
        return ExitCode::FAILURE;
    }

    println!(
        "{} へ {} エントリを書いた",
        ico_path.display(),
        nextfiler::app_icon::SIZES.len()
    );
    ExitCode::SUCCESS
}
