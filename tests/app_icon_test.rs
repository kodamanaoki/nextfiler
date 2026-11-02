//! The app icon `.ico` is not broken (#2193).
//!
//! # What is dangerous when broken
//!
//! - **The `.ico` is replaced by a hand-drawn one.** The original is the SVG
//!   (`assets/icons/nextfiler.svg`), and the `.ico` is the product of
//!   `cargo run --bin gen_app_icon`. If it is replaced by a hand-made file, nobody notices even
//!   when sizes the shell asks for are missing or the bit depths are not uniform.
//! - **Only the SVG is fixed and regeneration is forgotten.** Although the icon design was meant
//!   to change, the committed `.ico` stays the old raster.
//! - **Writing premultiplied alpha as is makes the edges glow dark.** The pixels of tiny-skia are
//!   premultiplied, but a BMP icon entry requires straight alpha. If the conversion back is
//!   forgotten, the semi-transparent edges are drawn in a darker color than they should be.

use nextfiler::app_icon::{PNG_THRESHOLD, SIZES, bmp_entry, build_ico, parse_directory};

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The committed `.ico` holds every size the shell asks for.
///
/// Fails when: it was replaced by a hand-drawn `.ico` / sizes were reduced.
#[test]
fn the_committed_ico_holds_every_size_the_shell_asks_for() {
    let ico = std::fs::read(repo_root().join("assets/icons/nextfiler.ico"))
        .expect("cannot read assets/icons/nextfiler.ico");
    let entries = parse_directory(&ico).expect("cannot read the ICO directory");

    let got: std::collections::BTreeSet<(u32, u32)> =
        entries.iter().map(|e| (e.width, e.height)).collect();
    let want: std::collections::BTreeSet<(u32, u32)> = SIZES.iter().map(|&s| (s, s)).collect();
    assert_eq!(got, want, "the sizes the ICO holds do not match SIZES");

    for entry in &entries {
        assert_eq!(
            entry.bit_count, 32,
            "{}x{} has a bit depth other than 32: {}",
            entry.width, entry.height, entry.bit_count
        );
        if entry.width >= PNG_THRESHOLD {
            assert!(
                entry.is_png,
                "{}x{} is at least PNG_THRESHOLD but is not a PNG entry",
                entry.width, entry.height
            );
        } else {
            assert!(
                !entry.is_png,
                "{}x{} is below PNG_THRESHOLD but is a PNG entry",
                entry.width, entry.height
            );
            assert_eq!(
                entry.bmp_height_doubled,
                Some(true),
                "{}x{} has a BITMAPINFOHEADER.biHeight that is not doubled",
                entry.width,
                entry.height
            );
        }
    }
}

/// The committed `.ico` matches what the generator makes from the current SVG as it is.
///
/// If the raster changes with an update of resvg/tiny-skia, this fails — then regenerate with
/// `cargo run --bin gen_app_icon`.
///
/// Fails when: only the SVG was fixed and regeneration was forgotten.
#[test]
fn the_committed_ico_is_what_the_generator_writes_from_the_svg() {
    let svg = std::fs::read(repo_root().join("assets/icons/nextfiler.svg"))
        .expect("cannot read assets/icons/nextfiler.svg");
    let generated = build_ico(&svg).expect("cannot build the ICO from the SVG");
    let committed = std::fs::read(repo_root().join("assets/icons/nextfiler.ico"))
        .expect("cannot read assets/icons/nextfiler.ico");

    assert_eq!(
        generated, committed,
        "the committed .ico does not match the output of the current generator. \
         Check whether it was regenerated with `cargo run --bin gen_app_icon`"
    );
}

/// The BMP entries are written as straight alpha, bottom-up.
///
/// Fails when: written as premultiplied / upside down / the row padding of the AND mask was
/// forgotten.
#[test]
fn the_bmp_entries_store_straight_alpha_bottom_up() {
    let mut pixmap = tiny_skia::Pixmap::new(2, 2).expect("cannot create a 2x2 pixmap");
    let px = pixmap.pixels_mut();
    // The top-left (0, 0) is premultiplied red, A=128. Converted back to straight, R should be
    // 255.
    px[0] = tiny_skia::PremultipliedColorU8::from_rgba(128, 0, 0, 128)
        .expect("cannot create a premultiplied color");
    // The remaining 3 pixels stay transparent (the default of Pixmap::new).

    let entry = bmp_entry(&pixmap);

    assert_eq!(&entry[0..4], &40u32.to_le_bytes(), "biSize is not 40");
    let header = &entry[0..40];
    let xor = &entry[40..40 + 16];
    let and = &entry[40 + 16..40 + 16 + 8];

    let bi_size_image = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    assert_eq!(
        bi_size_image,
        16 + 8,
        "biSizeImage is not the sum of XOR+AND"
    );

    // Bottom-up: the bottom row (y=1) comes first. Both pixels of y=1 should be transparent, so
    // the first 8 bytes are all 0.
    assert_eq!(
        &xor[0..8],
        &[0, 0, 0, 0, 0, 0, 0, 0],
        "the bottom row does not come first (not bottom-up)"
    );
    // The first 4 bytes of the next row (y=0) are the pixel (0,0). In BGRA straight alpha it
    // should be [0, 0, 255, 128] (premultiplied R=128, A=128 converts back to R=255).
    assert_eq!(
        &xor[8..12],
        &[0, 0, 255, 128],
        "the conversion back to straight alpha is wrong (in B,G,R,A order it should be [0,0,255,128])"
    );

    assert_eq!(
        and.len(),
        8,
        "the AND mask is not 8 bytes (2 rows x 4-byte boundary)"
    );
    assert!(
        and.iter().all(|&b| b == 0),
        "the AND mask does not have all bits 0"
    );
}
