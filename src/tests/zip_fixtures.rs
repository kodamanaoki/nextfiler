//! UTF-8 フラグを持たない ZIP（Shift-JIS 等でエントリ名が書かれた書庫）をテストから作る補助。
//!
//! `zip` クレートはエントリ名を `&str`（UTF-8）でしか受け取らず、非 ASCII なら汎用ビット
//! フラグ 11（UTF-8 フラグ）を立てる（`types.rs`: `is_utf8: !file_name.is_ascii()`）。
//! つまり日本語 Windows の書庫に多い「フラグ無し・CP932 のエントリ名」はクレートだけでは
//! 作れず、コードページ復号（#1283）を試すテストが書けない。
//!
//! そこで**生バイト列と同じ長さの ASCII 名**で一度書き、出来上がったファイル上でその名前を
//! 目的のバイト列へ差し替える。長さが変わらないので各ヘッダーのオフセットは壊れない。
//! 差し替え先は**中央ディレクトリを辿って求める**——バイト列検索で「同じ綴りを全部置換」に
//! すると、短い名前が CRC やサイズのバイトと偶然一致したときだけ壊れる不安定なテストになる。

use std::fs;
use std::io::Write;
use std::path::Path;

/// `entries`（エントリ名の生バイト列, 内容）を持つ ZIP を `archive_path` へ作る。
///
/// エントリ名は UTF-8 フラグ**無し**で書かれるため、読み手は自前のコードページで復号する
/// 必要がある。
pub fn make_zip_with_raw_entry_names(archive_path: &Path, entries: &[(&[u8], &[u8])]) {
    use zip::write::SimpleFileOptions;

    {
        let file = fs::File::create(archive_path).expect("書庫を作れない");
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (raw, content) in entries {
            assert!(!raw.is_empty(), "エントリ名が空");
            // ASCII なのでクレートは UTF-8 フラグを立てない。長さは生バイト列と一致させる。
            let placeholder = "a".repeat(raw.len());
            writer
                .start_file(placeholder.as_str(), options)
                .expect("エントリを開始できない");
            writer.write_all(content).expect("内容を書けない");
        }
        writer.finish().expect("書庫を閉じられない");
    }

    let mut bytes = fs::read(archive_path).expect("書庫を読み戻せない");
    let raw_names: Vec<&[u8]> = entries.iter().map(|(raw, _)| *raw).collect();
    patch_entry_names(&mut bytes, &raw_names);
    fs::write(archive_path, &bytes).expect("書庫を書き戻せない");

    // 狙った形になっているか確かめる。UTF-8 フラグが立ったままだと読み手は復号を行わず、
    // この fixture を使うテストは「何も試していないのに緑」になる。
    let mut archive =
        zip::ZipArchive::new(fs::File::open(archive_path).expect("書庫を開けない")).unwrap();
    assert_eq!(archive.len(), entries.len(), "エントリ数が合わない");
    for (i, (raw, _)) in entries.iter().enumerate() {
        let file = archive.by_index(i).unwrap();
        assert_eq!(
            file.name_raw(),
            *raw,
            "エントリ {i}: 名前の生バイト列が差し替わっていない"
        );
        assert_ne!(
            file.name().as_bytes(),
            *raw,
            "エントリ {i}: UTF-8 フラグが立っている（クレートの復号結果 == 生バイト列）。\
             この状態ではコードページ復号の経路に入らない"
        );
    }
}

/// 中央ディレクトリを辿り、各エントリの名前（中央ディレクトリ側とローカルヘッダー側の 2 箇所）を
/// `raw_names` へ差し替える。長さは元の名前と一致していなければならない。
fn patch_entry_names(bytes: &mut [u8], raw_names: &[&[u8]]) {
    const CD_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    const LOCAL_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

    let eocd = find_eocd(bytes).expect("EOCD が見つからない（書庫が壊れている）");
    let total_entries = read_u16(bytes, eocd + 10) as usize;
    assert_eq!(
        total_entries,
        raw_names.len(),
        "中央ディレクトリのエントリ数が合わない"
    );
    let mut pos = read_u32(bytes, eocd + 16) as usize;

    for (i, raw) in raw_names.iter().enumerate() {
        assert_eq!(
            &bytes[pos..pos + 4],
            &CD_SIGNATURE,
            "エントリ {i}: 中央ディレクトリのヘッダーではない"
        );
        let name_len = read_u16(bytes, pos + 28) as usize;
        let extra_len = read_u16(bytes, pos + 30) as usize;
        let comment_len = read_u16(bytes, pos + 32) as usize;
        let local_offset = read_u32(bytes, pos + 42) as usize;
        assert_eq!(
            name_len,
            raw.len(),
            "エントリ {i}: プレースホルダと生バイト列の長さが違う"
        );

        bytes[pos + 46..pos + 46 + name_len].copy_from_slice(raw);

        assert_eq!(
            &bytes[local_offset..local_offset + 4],
            &LOCAL_SIGNATURE,
            "エントリ {i}: ローカルヘッダーではない"
        );
        let local_name_len = read_u16(bytes, local_offset + 26) as usize;
        assert_eq!(
            local_name_len,
            raw.len(),
            "エントリ {i}: ローカルヘッダーの名前長が違う"
        );
        bytes[local_offset + 30..local_offset + 30 + local_name_len].copy_from_slice(raw);

        pos += 46 + name_len + extra_len + comment_len;
    }
}

/// End of central directory record の位置を末尾から探す。
fn find_eocd(bytes: &[u8]) -> Option<usize> {
    const EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    (0..bytes.len().saturating_sub(3))
        .rev()
        .find(|&i| bytes[i..i + 4] == EOCD_SIGNATURE)
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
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
