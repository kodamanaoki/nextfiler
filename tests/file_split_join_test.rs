//! 分割 → 結合で**元ファイルとバイト一致**することを、実ファイルで確かめる（#868 受け入れ基準）。
//!
//! 単体テスト（`src/application/file_split.rs`）は `MockFileSystem` 上で「規約どおりの名前・
//! 件数・進捗・後始末」を見るが、書き込んだバイトが読み側へ回らないため**往復そのものは
//! 見られない**。ここは実 FS（`LocalFileSystem` + `tempfile`）で往復させ、境界のとり方
//! （端数・ちょうど割り切れる・1 パートで収まる・空・チャンク境界）ごとに一致を確認する。

use nextfiler::application::file_split::{join_files, split_file};
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use tempfile::TempDir;

/// 決定的だが繰り返しの短くない中身。全バイト値を含むので、パートの繋ぎ順を取り違えると必ず落ちる。
fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

/// `len` バイトのファイルを `part_size` で分割し、結合して戻したバイト列を返す。
fn round_trip(len: usize, part_size: u64) -> (Vec<u8>, Vec<u8>, usize) {
    let fs = LocalFileSystem::new();
    let dir = TempDir::new().expect("一時フォルダーを作れる");
    let dir_path = dir.path();
    let name = "payload.bin";
    let src = dir_path.join(name);
    let data = payload(len);
    std::fs::write(&src, &data).expect("元ファイルを書ける");

    let parts = split_file(
        &fs,
        &src,
        name,
        dir_path,
        data.len() as u64,
        part_size,
        "test",
        None,
        None,
    )
    .expect("分割できる");

    // 分割しただけでは元ファイルは減らない（移動ではなく複製）。
    assert!(src.exists(), "元ファイルは残る");

    // 結合の入力にするため、元ファイルは退けておく（出力名が衝突する）。
    let stash = dir_path.join("original.saved");
    std::fs::rename(&src, &stash).expect("元ファイルを退避できる");

    let first_name = parts[0]
        .file_name()
        .and_then(|n| n.to_str())
        .expect("パート名を読める")
        .to_string();
    let joined = join_files(&fs, &first_name, dir_path, name, None, None).expect("結合できる");

    let restored = std::fs::read(&joined).expect("結合結果を読める");
    (data, restored, parts.len())
}

#[test]
fn a_split_followed_by_a_join_restores_the_original_bytes() {
    // (元サイズ, パートサイズ, 期待パート数)。チャンク（64 KiB）の内側・外側の両方と、
    // パート境界がチャンク境界と揃う場合・ずれる場合を通す。
    let cases: &[(usize, u64, usize)] = &[
        // 端数が出る。
        (2500, 1000, 3),
        // ちょうど割り切れる（余分な空パートを作らない）。
        (2048, 1024, 2),
        // 1 パートに収まる。
        (500, 4096, 1),
        // 空ファイル。0 バイトのパートが 1 個できて、結合で空に戻る。
        (0, 4096, 1),
        // パートが読み書きのチャンク（64 KiB）より大きい。
        (400_000, 150_000, 3),
        // パートサイズがチャンク境界とちょうど一致する。
        (200_000, 65_536, 4),
        // パートサイズがチャンクより小さい（1 回の read が複数パートに跨る）。
        (200_000, 1000, 200),
    ];

    for (len, part_size, expected_parts) in cases.iter().copied() {
        let (original, restored, parts) = round_trip(len, part_size);
        assert_eq!(
            parts, expected_parts,
            "サイズ {len} をパート {part_size} で割ったときのパート数"
        );
        assert_eq!(
            restored.len(),
            original.len(),
            "サイズ {len} / パート {part_size}: 長さが一致する"
        );
        assert!(
            restored == original,
            "サイズ {len} / パート {part_size}: 中身がバイト一致する"
        );
    }
}

/// 連番の桁が 3 桁を超えても、生成と解析が同じ規約で動く（`.999` → `.1000`）。
#[test]
fn the_sequence_keeps_working_past_three_digits() {
    let (original, restored, parts) = round_trip(1005, 1);
    assert_eq!(parts, 1005, "1 バイトずつなので入力サイズと同数");
    assert_eq!(restored, original);
}
