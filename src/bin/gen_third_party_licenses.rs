//! リリース成果物へ同梱する `THIRD-PARTY-LICENSES.md` を書き出す（#1513）。
//!
//! ```text
//! cargo run --bin gen_third_party_licenses -- <出力パス> [リポジトリのルート]
//! ```
//!
//! 中身の決め方は [`nextfiler::third_party_licenses`] にある。ここは入出力だけを持つ——
//! 判定を持たせると `tests/third_party_licenses_test.rs` から引けなくなる。
//!
//! 失敗したら**何も書かずに終了コード 1 で落ちる**。告知が欠けたまま配るくらいなら
//! リリースを止めるほうがよい。

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(output) = args.next().map(PathBuf::from) else {
        eprintln!(
            "使い方: gen_third_party_licenses <出力パス> [リポジトリのルート]\n\
             リポジトリのルートを省略すると、現在のディレクトリを使う。"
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
            eprintln!("ライセンス告知を集められない: {why}");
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
            eprintln!("ライセンス告知を組めない: {why}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
        && let Err(why) = std::fs::create_dir_all(parent)
    {
        eprintln!("{} を作れない: {why}", parent.display());
        return ExitCode::FAILURE;
    }
    if let Err(why) = std::fs::write(&output, rendered) {
        eprintln!("{} を書けない: {why}", output.display());
        return ExitCode::FAILURE;
    }

    let synthesized = notices.iter().filter(|n| n.synthesized()).count();
    println!(
        "{} へ {} クレートぶんを書き出した（うち {synthesized} 件は SPDX の正文で補った）",
        output.display(),
        notices.len()
    );
    ExitCode::SUCCESS
}
