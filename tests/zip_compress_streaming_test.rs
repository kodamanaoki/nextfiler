//! Measures that ZIP compression does not allocate memory in proportion to the input size
//! (#1276).
//!
//! The unit tests of `src/infrastructure/local_filesystem/archive.rs` (round trip, progress
//! contract, cancellation) were **all green** even back when `write_zip` read the whole file into
//! a `Vec` with `read_to_end`. The resulting archive is identical and only the amount allocated
//! differs, so a test that checks "it works" cannot close this hole.
//!
//! So the amount allocated itself is made the observation point. A peak-tracking allocator
//! applies to the **whole test binary**, so this file is placed as an independent binary so as not
//! to involve other tests, and it has only one test (so that the peak does not wobble from the
//! interruption of parallel execution).

use nextfiler::domain::archive_format::{ArchiveFormat, CompressOptions};
use nextfiler::infrastructure::local_filesystem::archive::compress_items;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// An allocator that tracks the current amount allocated and its maximum.
///
/// `peak` is the maximum since `reset_peak()`. `realloc` is left to the default implementation
/// (alloc + copy + dealloc), so the growth of a `Vec` is also added to `current`, including the
/// moment when the old and new buffers are alive at the same time.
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

/// The incremental peak over the measurement span (how much was piled up since the start).
fn peak_since_reset(baseline: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(baseline)
}

const MIB: usize = 1024 * 1024;
/// The size of the input file. Sufficiently larger than any intermediate buffer, and small enough
/// to finish instantly even on CI.
const INPUT_SIZE: usize = 32 * MIB;
/// The permitted incremental peak. Measured: about 345KiB when streaming (mostly deflate's
/// working area), and about 32.3MiB with the `read_to_end` version, which adds exactly the input
/// size. It is placed sufficiently far from both, so that it does not wobble even if deflate's
/// internal buffers change between versions.
const PEAK_LIMIT: usize = 8 * MIB;

#[test]
fn zip_compression_does_not_allocate_in_proportion_to_the_input_size() {
    let temp_dir = tempfile::tempdir().unwrap();
    let src = temp_dir.path().join("big.bin");
    let archive = temp_dir.path().join("big.zip");

    // Make the content hard to compress. With zero fill, deflate would squash it, the allocation
    // on the writing side would shrink, and the number would move for reasons other than "whether
    // everything is read in".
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
    .expect("compression failed");
    let peak = peak_since_reset(baseline);

    assert!(
        archive.exists(),
        "the archive was not created (looking only at the amount allocated is meaningless, so \
         confirm this first)"
    );
    assert!(
        peak < PEAK_LIMIT,
        "the incremental peak during ZIP compression is {peak} bytes (input {INPUT_SIZE} bytes / \
         limit {PEAK_LIMIT} bytes). Allocating in proportion to the input size = suspected of \
         reading whole entries into memory"
    );
}
