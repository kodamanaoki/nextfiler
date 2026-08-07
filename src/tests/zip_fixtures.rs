//! UTF-8 フラグを持たない ZIP（Shift-JIS 等でエントリ名が書かれた書庫）をテストから作る補助。
//!
//! `zip` クレートはエントリ名を `&str`（UTF-8）でしか受け取らず、非 ASCII なら汎用ビット
//! フラグ 11（UTF-8 フラグ）を立てる（`types.rs`: `is_utf8: !file_name.is_ascii()`）。
//! つまり日本語 Windows の書庫に多い「フラグ無し・CP932 のエントリ名」はクレートの書き込み
//! API では作れず、コードページ復号（#1283）を試すテストが書けない。**生のバイナリを組み立てる**
//! のはこのためで、閲覧側（`zip_provider`）と展開側（`local_filesystem::archive`）の双方が
//! 同じ書庫を材料にできるようにここへ置いている。

use std::path::Path;

/// エントリ名の生バイト列と内容から、UTF-8 フラグ**無し**・Stored 圧縮の ZIP を組み立てる。
pub fn build_legacy_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    // (lfh_offset, crc, size, name)
    let mut cd_records: Vec<(u32, u32, u32, &[u8])> = Vec::new();

    for &(name, content) in entries {
        let lfh_offset = data.len() as u32;
        let crc = crc32(content);
        let size = content.len() as u32;

        // Local File Header
        data.extend_from_slice(&0x04034b50u32.to_le_bytes()); // signature
        data.extend_from_slice(&0x0014u16.to_le_bytes()); // version needed (2.0)
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // gp bit flag (UTF-8 OFF)
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // compression Stored
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // mod time
        data.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date (1980-01-01)
        data.extend_from_slice(&crc.to_le_bytes());
        data.extend_from_slice(&size.to_le_bytes()); // compressed size
        data.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // extra length
        data.extend_from_slice(name);
        data.extend_from_slice(content);

        cd_records.push((lfh_offset, crc, size, name));
    }

    let cd_offset = data.len() as u32;

    for &(lfh_offset, crc, size, name) in &cd_records {
        // Central Directory File Header
        data.extend_from_slice(&0x02014b50u32.to_le_bytes()); // signature
        data.extend_from_slice(&0x0014u16.to_le_bytes()); // version made by
        data.extend_from_slice(&0x0014u16.to_le_bytes()); // version needed
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // gp bit flag (UTF-8 OFF)
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // compression Stored
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // mod time
        data.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
        data.extend_from_slice(&crc.to_le_bytes());
        data.extend_from_slice(&size.to_le_bytes());
        data.extend_from_slice(&size.to_le_bytes());
        data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // extra length
        data.extend_from_slice(&0u16.to_le_bytes()); // comment length
        data.extend_from_slice(&0u16.to_le_bytes()); // disk number
        data.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        data.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        data.extend_from_slice(&lfh_offset.to_le_bytes());
        data.extend_from_slice(name);
    }

    let cd_size = data.len() as u32 - cd_offset;
    let n_records = cd_records.len() as u16;

    // End of Central Directory Record
    data.extend_from_slice(&0x06054b50u32.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes()); // this disk
    data.extend_from_slice(&0u16.to_le_bytes()); // disk where CD starts
    data.extend_from_slice(&n_records.to_le_bytes()); // CD records on this disk
    data.extend_from_slice(&n_records.to_le_bytes()); // total CD records
    data.extend_from_slice(&cd_size.to_le_bytes());
    data.extend_from_slice(&cd_offset.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes()); // comment length

    data
}

/// [`build_legacy_zip`] の書庫を `archive_path` へ書き、**狙った形になっているか**を確かめる。
///
/// UTF-8 フラグが立ってしまうと読み手はコードページ復号を行わないので、この fixture を使う
/// テストは「何も試していないのに緑」になる。生バイト列がそのまま入っていることと、クレートの
/// 復号結果が生バイト列と一致しない（＝フラグ OFF の経路に入る）ことを毎回確かめる。
pub fn make_zip_with_raw_entry_names(archive_path: &Path, entries: &[(&[u8], &[u8])]) {
    std::fs::write(archive_path, build_legacy_zip(entries)).expect("書庫を書けない");

    let mut archive =
        zip::ZipArchive::new(std::fs::File::open(archive_path).expect("書庫を開けない")).unwrap();
    assert_eq!(archive.len(), entries.len(), "エントリ数が合わない");
    for (i, (raw, _)) in entries.iter().enumerate() {
        let file = archive.by_index(i).unwrap();
        assert_eq!(
            file.name_raw(),
            *raw,
            "エントリ {i}: 名前の生バイト列が入っていない"
        );
        assert_ne!(
            file.name().as_bytes(),
            *raw,
            "エントリ {i}: UTF-8 フラグが立っている（クレートの復号結果 == 生バイト列）。\
             この状態ではコードページ復号の経路に入らない"
        );
    }
}

/// 標準的な CRC-32 (ISO 3309 / ITU-T V.42 / 多項式 0xEDB88320)。
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFFFFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB88320 & mask);
        }
    }
    !crc
}

/// CP932 の `日本語.txt`（UTF-8 フラグ無しの ZIP に現れる生バイト列）。
pub const SJIS_NIHONGO_TXT: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
/// 上を `zip` クレートが CP437 として復号した名前（＝コードページを無視したときの化けた名前）。
pub const CP437_NIHONGO_TXT: &str = "ô·û{îΩ.txt";

/// CP932 の `表`（0x95 0x5C）。**2 バイト目が `\`** なので、CP437 として読むと名前が
/// `ò\` になり「ディレクトリ」に見える。復号後の名前で判定しているかを試すために使う。
pub const SJIS_HYOU: &[u8] = b"\x95\x5c";
/// 上を CP437 として読んだときに展開先へできるもの。復号結果は `ò\` で、末尾の `\` は
/// 区切りとして落ちるため `ò` という**ディレクトリ**になる。
pub const CP437_HYOU_DIR: &str = "ò";
