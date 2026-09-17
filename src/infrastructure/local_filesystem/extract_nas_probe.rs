//! 展開先が NAS のときの書き出しを実際に測るライブ検証（#2081。`#[ignore]`・CI 非対象）。
//!
//! # なぜ残すのか
//!
//! `extract_output.rs` の再開規則は「NO_BUFFERING で開いた `write` の `Ok` はサーバーの ack」
//! という **SMB リダイレクタの挙動に乗った規約**で、単体テストはモックでその規約を前提に
//! している。規約そのものが成り立っているか（＝一過性のネットワークエラーが出ても展開が完走し、
//! 出力がバイト一致するか）は、瞬断を起こす実機の NAS でしか測れない。#2074 の時点で
//! `L:`→`L:` は 2/6 だった（`shell_action_delete_probe` / `transfer_outcome_probe` と同じ構え）。
//!
//! # 測っていること
//!
//! 1. 40 × 1 MiB（格納）の zip を NAS 上に作り、同じ NAS 上へ N 回展開して**成功数**
//! 2. 展開された 40 件の **SHA-256 が元データと一致**すること（再開が穴・重複を作っていない）
//! 3. 失敗した run で**書きかけが残っていない**こと
//! 4. 書き出し側の再開ログ（`extract_output` の `warn`）の件数と、1 run の所要時間
//!
//! 実行（`NF_NAS_PROBE_DIR` は NAS 上の作業ディレクトリ。無ければ何もせず終わる）:
//!
//! ```text
//! $env:NF_NAS_PROBE_DIR = 'L:\nf2081_probe'
//! cargo test --lib extract_nas_probe -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 回数は `NF_NAS_PROBE_RUNS`（既定 6）。

use crate::infrastructure::code_page::CP_UTF8;
use crate::infrastructure::local_filesystem::archive::extract_items;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use zip::write::SimpleFileOptions;

const FILES: usize = 40;
const FILE_LEN: usize = 1024 * 1024;

/// `extract_output` / `archive` の `warn` を数える（再開が実際に起きた run を見分ける）。
struct CountingLogger {
    resumes: AtomicUsize,
    lines: Mutex<Vec<String>>,
}

impl log::Log for CountingLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = format!("{}", record.args());
        if text.contains("一過性のネットワークエラー") {
            self.resumes.fetch_add(1, Ordering::Relaxed);
        }
        self.lines.lock().unwrap().push(text);
    }

    fn flush(&self) {}
}

static LOGGER: CountingLogger = CountingLogger {
    resumes: AtomicUsize::new(0),
    lines: Mutex::new(Vec::new()),
};

fn pseudo_random_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// 検証のための読み戻し。NAS の瞬断は検証読みにも掛かる（実際に `fs::read` が 59 で落ちた）
/// ので、被テストと同じ規則で 3 回までやり直す——検証器の失敗を被テストの失敗に数えない。
fn read_with_retry(path: &Path) -> Vec<u8> {
    let mut last = None;
    for _ in 0..4 {
        match fs::read(path) {
            Ok(data) => return data,
            Err(e) => {
                eprintln!("  検証読みが失敗（やり直す）: {} ({e})", path.display());
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
    panic!("検証読みが 4 回とも失敗: {} ({:?})", path.display(), last);
}

/// 40 × 1 MiB の格納 zip を `path` に作り、各エントリの SHA-256 を返す。
fn make_archive(path: &Path) -> Vec<(String, [u8; 32])> {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut digests = Vec::with_capacity(FILES);
    for i in 0..FILES {
        let name = format!("f{i:02}.bin");
        let data = pseudo_random_bytes(0x2081 + i as u64, FILE_LEN);
        writer.start_file(&name, options).unwrap();
        writer.write_all(&data).unwrap();
        digests.push((name, sha256(&data)));
    }
    writer.finish().unwrap().flush().unwrap();
    digests
}

#[test]
#[ignore]
fn extract_to_nas_completes_despite_transient_network_errors() {
    let Ok(root) = std::env::var("NF_NAS_PROBE_DIR") else {
        eprintln!("NF_NAS_PROBE_DIR が無いので何もしない");
        return;
    };
    let runs: usize = std::env::var("NF_NAS_PROBE_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6);
    let root = PathBuf::from(root);
    fs::create_dir_all(&root).unwrap();
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Warn);

    let archive = root.join("nf2081_probe.zip");
    let expected = make_archive(&archive);
    eprintln!(
        "書庫を作成: {} ({} × {} bytes)",
        archive.display(),
        FILES,
        FILE_LEN
    );

    let mut successes = 0usize;
    let mut leftovers = 0usize;
    let mut mismatches = 0usize;
    for run in 0..runs {
        let dest = root.join(format!("out_{run}"));
        let _ = fs::remove_dir_all(&dest);
        let before = LOGGER.resumes.load(Ordering::Relaxed);
        let started = Instant::now();
        let result = extract_items(
            &archive,
            &dest,
            None,
            CP_UTF8,
            None,
            Default::default(),
            None,
            None,
        );
        let elapsed = started.elapsed();
        let resumes = LOGGER.resumes.load(Ordering::Relaxed) - before;
        match &result {
            Ok(()) => {
                successes += 1;
                for (name, digest) in &expected {
                    let actual = read_with_retry(&dest.join(name));
                    if sha256(&actual) != *digest {
                        mismatches += 1;
                        eprintln!("  内容不一致: {name} ({} bytes)", actual.len());
                    }
                }
            }
            Err(e) => {
                // 失敗した run では書きかけが残っていないこと（完成したファイルは残ってよいので、
                // 長さが 1 MiB でないものを数える）。
                if let Ok(entries) = fs::read_dir(&dest) {
                    for entry in entries.flatten() {
                        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        if len != FILE_LEN as u64 {
                            leftovers += 1;
                            eprintln!(
                                "  書きかけが残った: {} ({len} bytes)",
                                entry.path().display()
                            );
                        }
                    }
                }
                eprintln!("  失敗: {e}");
            }
        }
        eprintln!(
            "run {run}: {} in {:.2}s ({:.1} MiB/s), 再開ログ {resumes} 件",
            if result.is_ok() { "ok" } else { "FAILED" },
            elapsed.as_secs_f64(),
            (FILES * FILE_LEN) as f64 / 1024.0 / 1024.0 / elapsed.as_secs_f64(),
        );
        let _ = fs::remove_dir_all(&dest);
    }
    let _ = fs::remove_file(&archive);

    eprintln!("--- warn ログ ---");
    for line in LOGGER.lines.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    eprintln!(
        "結果: 成功 {successes}/{runs}, 内容不一致 {mismatches}, 書きかけの残骸 {leftovers}, 再開ログ合計 {}",
        LOGGER.resumes.load(Ordering::Relaxed)
    );
    assert_eq!(mismatches, 0, "再開後の出力が元データと一致しない");
    assert_eq!(leftovers, 0, "失敗した run に書きかけが残った");
    // 「一過性エラーがあっても完走する」が主題なので、完走数そのものを関門にする
    // （PR#2123 レビュー P2。表示だけだと全 run が失敗しても残骸 0 で緑になる）。
    assert_eq!(successes, runs, "完走しなかった run がある");
}
