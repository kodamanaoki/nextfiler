//! ZIP 圧縮が入力サイズに比例したメモリを確保しないことを実測する（#1276）。
//!
//! `src/infrastructure/local_filesystem/archive.rs` の単体テスト群（ラウンドトリップ・
//! 進捗契約・キャンセル）は、`write_zip` が `read_to_end` でファイル全体を `Vec` へ
//! 読み込んでいた頃も**すべて緑**だった。結果の書庫は同一で、違うのは確保量だけだからで、
//! 「動く」ことを確かめるテストではこの穴は塞げない。
//!
//! そこで確保量そのものを観測点にする。ピーク追跡アロケータは**テストバイナリ全体**に
//! 掛かるので、他のテストを巻き込まないようこのファイルを独立したバイナリとして置き、
//! テストは 1 本だけにしてある（並行実行の割り込みでピークが揺れない）。

use nextfiler::domain::archive_format::{ArchiveFormat, CompressOptions};
use nextfiler::infrastructure::local_filesystem::archive::compress_items;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 現在の確保量とその最大値を追うアロケータ。
///
/// `peak` は `reset_peak()` 以降の最大値。`realloc` は既定実装（alloc + copy + dealloc）に
/// 任せるので、`Vec` の伸長も新旧が同時に生きる瞬間ごと `current` に乗る。
struct PeakTracking;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for PeakTracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: PeakTracking = PeakTracking;

fn reset_peak() {
    PEAK.store(CURRENT.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// 計測区間の増分ピーク（開始時点からどれだけ積み増したか）。
fn peak_since_reset(baseline: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(baseline)
}

const MIB: usize = 1024 * 1024;
/// 入力ファイルのサイズ。どんな中間バッファより十分大きく、CI でも一瞬で終わる大きさ。
const INPUT_SIZE: usize = 32 * MIB;
/// 許容する増分ピーク。実測は、ストリーミングで約 345KiB（deflate の作業領域が主）、
/// `read_to_end` 版だとちょうど入力サイズぶん上乗せされて約 32.3MiB。どちらからも
/// 十分離れた位置に置き、deflate の内部バッファが版で変わっても揺れないようにする。
const PEAK_LIMIT: usize = 8 * MIB;

#[test]
fn zip_compression_does_not_allocate_in_proportion_to_the_input_size() {
    let temp_dir = tempfile::tempdir().unwrap();
    let src = temp_dir.path().join("big.bin");
    let archive = temp_dir.path().join("big.zip");

    // 圧縮しにくい内容にする。ゼロ埋めだと deflate が潰してしまい、書き出し側の確保が
    // 減って「読み込みが全部か否か」以外の要因で数字が動く。
    let mut content = Vec::with_capacity(INPUT_SIZE);
    let mut state: u32 = 0x1234_5678;
    while content.len() < INPUT_SIZE {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        content.extend_from_slice(&state.to_le_bytes());
    }
    std::fs::write(&src, &content).unwrap();
    drop(content);

    let baseline = CURRENT.load(Ordering::Relaxed);
    reset_peak();
    compress_items(
        std::slice::from_ref(&src),
        &archive,
        &CompressOptions::plain(ArchiveFormat::Zip),
        None,
        None,
        None,
    )
    .expect("圧縮に失敗");
    let peak = peak_since_reset(baseline);

    assert!(
        archive.exists(),
        "書庫が作られていない（確保量だけ見ても意味がないので先に確かめる）"
    );
    assert!(
        peak < PEAK_LIMIT,
        "ZIP 圧縮中の増分ピークが {peak} バイト（入力 {INPUT_SIZE} バイト / 上限 {PEAK_LIMIT} バイト）。\
         入力サイズに比例して確保している＝エントリを丸ごとメモリへ読んでいる疑い"
    );
}
