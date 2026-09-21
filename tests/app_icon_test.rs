//! アプリアイコン `.ico` が壊れていないこと（#2193）。
//!
//! # 何が壊れると危ないか
//!
//! - **`.ico` が手描きで差し替えられる。** 原本は SVG（`assets/icons/nextfiler.svg`）で、
//!   `.ico` は `cargo run --bin gen_app_icon` の生成物。手で作ったファイルへ差し替えると、
//!   シェルが要求するサイズが欠けたり、ビット深度が揃わなかったりしても誰も気付けない。
//! - **SVG だけ直して再生成を忘れる。** アイコンのデザインを変えたつもりが、
//!   コミットされた `.ico` は古いラスタのままになる。
//! - **乗算済みアルファのまま書いて縁が暗く光る。** tiny-skia の画素は premultiplied
//!   だが、BMP アイコンエントリは straight alpha を要求する。戻し忘れると、半透明の
//!   縁が本来より暗い色で描画される。

use nextfiler::app_icon::{PNG_THRESHOLD, SIZES, bmp_entry, build_ico, parse_directory};

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// コミット済みの `.ico` が、シェルが要求する全サイズを備えていること。
///
/// 落ちる条件: 手描きの `.ico` で差し替えた／サイズを減らした。
#[test]
fn the_committed_ico_holds_every_size_the_shell_asks_for() {
    let ico = std::fs::read(repo_root().join("assets/icons/nextfiler.ico"))
        .expect("assets/icons/nextfiler.ico を読めない");
    let entries = parse_directory(&ico).expect("ICO ディレクトリを読めない");

    let got: std::collections::BTreeSet<(u32, u32)> =
        entries.iter().map(|e| (e.width, e.height)).collect();
    let want: std::collections::BTreeSet<(u32, u32)> = SIZES.iter().map(|&s| (s, s)).collect();
    assert_eq!(got, want, "ICO が備えるサイズが SIZES と一致しない");

    for entry in &entries {
        assert_eq!(
            entry.bit_count, 32,
            "{}x{} のビット深度が 32 でない: {}",
            entry.width, entry.height, entry.bit_count
        );
        if entry.width >= PNG_THRESHOLD {
            assert!(
                entry.is_png,
                "{}x{} は PNG_THRESHOLD 以上なのに PNG エントリでない",
                entry.width, entry.height
            );
        } else {
            assert!(
                !entry.is_png,
                "{}x{} は PNG_THRESHOLD 未満なのに PNG エントリになっている",
                entry.width, entry.height
            );
            assert_eq!(
                entry.bmp_height_doubled,
                Some(true),
                "{}x{} の BITMAPINFOHEADER.biHeight が 2 倍になっていない",
                entry.width,
                entry.height
            );
        }
    }
}

/// コミット済みの `.ico` が、今の SVG からジェネレーターがそのまま作る内容と一致すること。
///
/// resvg/tiny-skia の更新でラスタが変わればここが落ちる——そのときは
/// `cargo run --bin gen_app_icon` で作り直す。
///
/// 落ちる条件: SVG だけ直して再生成を忘れた。
#[test]
fn the_committed_ico_is_what_the_generator_writes_from_the_svg() {
    let svg = std::fs::read(repo_root().join("assets/icons/nextfiler.svg"))
        .expect("assets/icons/nextfiler.svg を読めない");
    let generated = build_ico(&svg).expect("SVG から ICO を組めない");
    let committed = std::fs::read(repo_root().join("assets/icons/nextfiler.ico"))
        .expect("assets/icons/nextfiler.ico を読めない");

    assert_eq!(
        generated, committed,
        "コミット済みの .ico が今のジェネレーターの出力と一致しない。\
         `cargo run --bin gen_app_icon` で作り直したか確認する"
    );
}

/// BMP エントリが straight alpha・ボトムアップで書かれていること。
///
/// 落ちる条件: 乗算済みのまま書いた／上下逆／AND マスクの行詰めを忘れた。
#[test]
fn the_bmp_entries_store_straight_alpha_bottom_up() {
    let mut pixmap = tiny_skia::Pixmap::new(2, 2).expect("2x2 のピクスマップを作れない");
    let px = pixmap.pixels_mut();
    // 左上 (0, 0) は premultiplied の赤、A=128。straight に戻すと R=255 になるはず。
    px[0] = tiny_skia::PremultipliedColorU8::from_rgba(128, 0, 0, 128)
        .expect("premultiplied 色を作れない");
    // 残り 3 画素は透明のまま（Pixmap::new の既定値）。

    let entry = bmp_entry(&pixmap);

    assert_eq!(&entry[0..4], &40u32.to_le_bytes(), "biSize が 40 でない");
    let header = &entry[0..40];
    let xor = &entry[40..40 + 16];
    let and = &entry[40 + 16..40 + 16 + 8];

    let bi_size_image = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    assert_eq!(bi_size_image, 16 + 8, "biSizeImage が XOR+AND の合計でない");

    // ボトムアップ: 最下行 (y=1) が先頭に来る。y=1 の画素は 2 つとも透明のはずなので
    // 先頭 8 バイトは全 0。
    assert_eq!(
        &xor[0..8],
        &[0, 0, 0, 0, 0, 0, 0, 0],
        "最下行が先頭に来ていない（ボトムアップでない）"
    );
    // 次の行 (y=0) の先頭 4 バイトが (0,0) の画素。BGRA straight alpha で
    // [0, 0, 255, 128] のはず（premultiplied の R=128, A=128 から R=255 へ戻る）。
    assert_eq!(
        &xor[8..12],
        &[0, 0, 255, 128],
        "straight alpha への戻しが違う（B,G,R,A の順で [0,0,255,128] のはず）"
    );

    assert_eq!(
        and.len(),
        8,
        "AND マスクが 2 行 x 4 バイト境界の 8 バイトでない"
    );
    assert!(and.iter().all(|&b| b == 0), "AND マスクが全ビット 0 でない");
}
