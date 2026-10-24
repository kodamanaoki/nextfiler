//! UTF-8 フラグを持たない ZIP（Shift-JIS 等でエントリ名が書かれた書庫）をテストから作る補助。
//!
//! `zip` クレートはエントリ名を `&str`（UTF-8）でしか受け取らず、非 ASCII なら汎用ビット
//! フラグ 11（UTF-8 フラグ）を立てる（`types.rs`: `is_utf8: !file_name.is_ascii()`）。
//! つまり日本語 Windows の書庫に多い「フラグ無し・CP932 のエントリ名」はクレートの書き込み
//! API では作れず、コードページ復号（#1283）を試すテストが書けない。**生のバイナリを組み立てる**
//! のはこのためで、閲覧側（`zip_provider`）と展開側（`local_filesystem::archive`）の双方が
//! 同じ書庫を材料にできるようにここへ置いている。
//!
//! ZipCrypto の書庫（[`build_zipcrypto_zip`]）も同じ理由で生のバイナリ——クレートの書き出しは
//! `pub(crate)` で、鍵の符号化の候補（#2178）を試すには検証値をすり抜ける材料が要る。

use std::path::Path;

/// エントリ名の生バイト列と内容から、UTF-8 フラグ**無し**・Stored 圧縮の ZIP を組み立てる。
pub fn build_legacy_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let with_extra: Vec<(&[u8], &[u8], &[u8])> = entries
        .iter()
        .map(|&(name, content)| (name, content, &[][..]))
        .collect();
    build_legacy_zip_with_extra(&with_extra)
}

/// Info-ZIP Unicode Path 拡張フィールド（0x7075）。`raw_name` はヘッダーの生の名前で、
/// その CRC32 が一致したときだけ読み手は `utf8_name` を採る。
pub fn unicode_path_extra(raw_name: &[u8], utf8_name: &str) -> Vec<u8> {
    let mut body = vec![1u8]; // version
    body.extend_from_slice(&crc32(raw_name).to_le_bytes());
    body.extend_from_slice(utf8_name.as_bytes());
    let mut field = Vec::new();
    field.extend_from_slice(&0x7075u16.to_le_bytes());
    field.extend_from_slice(&(body.len() as u16).to_le_bytes());
    field.extend_from_slice(&body);
    field
}

/// セントラルディレクトリへ書く 1 件: (lfh_offset, crc, size, name, extra)。
type CdRecord<'a> = (u32, u32, u32, &'a [u8], &'a [u8]);

/// [`build_legacy_zip`] の、エントリごとに拡張フィールド（ローカルヘッダーとセントラル
/// ディレクトリの両方へ同じものを入れる）を持てる版。
pub fn build_legacy_zip_with_extra(entries: &[(&[u8], &[u8], &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    let mut cd_records: Vec<CdRecord<'_>> = Vec::new();

    for &(name, content, extra) in entries {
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
        data.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(extra);
        data.extend_from_slice(content);

        cd_records.push((lfh_offset, crc, size, name, extra));
    }

    let cd_offset = data.len() as u32;

    for &(lfh_offset, crc, size, name, extra) in &cd_records {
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
        data.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // comment length
        data.extend_from_slice(&0u16.to_le_bytes()); // disk number
        data.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        data.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        data.extend_from_slice(&lfh_offset.to_le_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(extra);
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
/// テストは「何も試していないのに緑」になる。生バイト列がそのまま入っていることと、
/// UTF-8 フラグが立っていない（＝フラグ OFF の経路に入る）ことを毎回確かめる。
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
        assert!(
            !crate::infrastructure::zip_utils::has_utf8_flag(file.flags().as_u16()),
            "エントリ {i}: UTF-8 フラグが立っている。\
             この状態ではコードページ復号の経路に入らない"
        );
    }
}

/// [`build_zipcrypto_zip`] のエントリ 1 件。
pub struct ZipCryptoEntry<'a> {
    pub name: &'a [u8],
    pub content: &'a [u8],
    /// このエントリの鍵のバイト列。**ZIP の鍵はエントリ単位**なので、別のツールで追記した
    /// エントリは同じ綴りの鍵でも符号化が違いうる（PR#2179 レビュー P2）。
    pub password: &'a [u8],
    /// 暗号化ヘッダーの先頭 11 バイト（本来は乱数）。誤鍵で検証値が通る／通らないを
    /// 決定的にするために指定する（[`zipcrypto_prefix_slipping_through`] /
    /// [`zipcrypto_prefix_rejecting`]）。
    pub header_prefix: [u8; 11],
}

/// ZipCrypto（PKWARE の伝統的な暗号）で暗号化した Stored エントリの ZIP を組み立てる
/// （#2178）。
///
/// `zip` クレートの ZipCrypto 書き出し（`with_deprecated_encryption`）は `pub(crate)` で、
/// テストから ZipCrypto の書庫を作れない。鍵の符号化の候補を順に試す実装は、**誤った候補が
/// 1 バイトのパスワード検証値をたまたま通る（1/256）**場合を扱うので、その場合を決定的に
/// 作れる材料が要る——`header_prefix` をこちらで決められるのはそのため。
///
/// 検証値は CRC の最上位バイト（汎用ビット 3 を立てない形。`zip` クレートはそれと照合する）。
/// **0 バイトのエントリは CRC が 0 で検証値も `0x00`**——末尾の照合が何も弾かないので、
/// 候補を固定してよいエントリかを試す材料になる。
pub fn build_zipcrypto_zip(entries: &[ZipCryptoEntry<'_>]) -> Vec<u8> {
    let mut data = Vec::new();
    // (lfh_offset, crc, csize, usize, name)
    let mut cd_records: Vec<(u32, u32, u32, u32, &[u8])> = Vec::new();

    for entry in entries {
        let crc = crc32(entry.content);
        let mut plain = entry.header_prefix.to_vec();
        plain.push((crc >> 24) as u8);
        plain.extend_from_slice(entry.content);
        let body = ZipCryptoKeys::new(entry.password).encrypt(&plain);
        let csize = body.len() as u32;
        let usize_ = entry.content.len() as u32;
        let name = entry.name;

        let lfh_offset = data.len() as u32;
        // Local File Header（汎用ビット 0 = 暗号化）
        data.extend_from_slice(&0x04034b50u32.to_le_bytes());
        data.extend_from_slice(&0x0014u16.to_le_bytes());
        data.extend_from_slice(&0x0001u16.to_le_bytes());
        data.extend_from_slice(&0x0000u16.to_le_bytes()); // Stored
        data.extend_from_slice(&0x0000u16.to_le_bytes());
        data.extend_from_slice(&0x0021u16.to_le_bytes());
        data.extend_from_slice(&crc.to_le_bytes());
        data.extend_from_slice(&csize.to_le_bytes());
        data.extend_from_slice(&usize_.to_le_bytes());
        data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(&body);

        cd_records.push((lfh_offset, crc, csize, usize_, name));
    }

    let cd_offset = data.len() as u32;
    for &(lfh_offset, crc, csize, usize_, name) in &cd_records {
        data.extend_from_slice(&0x02014b50u32.to_le_bytes());
        data.extend_from_slice(&0x0014u16.to_le_bytes());
        data.extend_from_slice(&0x0014u16.to_le_bytes());
        data.extend_from_slice(&0x0001u16.to_le_bytes());
        data.extend_from_slice(&0x0000u16.to_le_bytes());
        data.extend_from_slice(&0x0000u16.to_le_bytes());
        data.extend_from_slice(&0x0021u16.to_le_bytes());
        data.extend_from_slice(&crc.to_le_bytes());
        data.extend_from_slice(&csize.to_le_bytes());
        data.extend_from_slice(&usize_.to_le_bytes());
        data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&lfh_offset.to_le_bytes());
        data.extend_from_slice(name);
    }
    let cd_size = data.len() as u32 - cd_offset;
    let n_records = cd_records.len() as u16;

    data.extend_from_slice(&0x06054b50u32.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&n_records.to_le_bytes());
    data.extend_from_slice(&n_records.to_le_bytes());
    data.extend_from_slice(&cd_size.to_le_bytes());
    data.extend_from_slice(&cd_offset.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data
}

/// 鍵 `right` で暗号化した [`build_zipcrypto_zip`] のエントリを、**誤った鍵 `wrong` で開いても
/// 1 バイトの検証値が通ってしまう** `header_prefix` を探す。
///
/// 検証値の照合は「復号したヘッダー 12 バイト目 == CRC の最上位バイト」で、誤鍵での復号結果は
/// 先行 11 バイトに依存するので、11 バイトを変えていけば 1/256 で一致する組が見つかる
/// （計数を little-endian で埋めて 0 から順に。見つからなければ検索が壊れている）。
pub fn zipcrypto_prefix_slipping_through(right: &[u8], wrong: &[u8], content: &[u8]) -> [u8; 11] {
    zipcrypto_prefix_where(right, wrong, content, true)
}

/// [`zipcrypto_prefix_slipping_through`] の逆——誤った鍵 `wrong` が**検証値で落ちる**
/// `header_prefix`。ほとんどの値がそうだが、「落ちる」を前提にするテストが偶然の 1/256 で
/// 黙って別の経路を通らないよう、こちらも探索で決める。
pub fn zipcrypto_prefix_rejecting(right: &[u8], wrong: &[u8], content: &[u8]) -> [u8; 11] {
    zipcrypto_prefix_where(right, wrong, content, false)
}

fn zipcrypto_prefix_where(right: &[u8], wrong: &[u8], content: &[u8], slips: bool) -> [u8; 11] {
    let check = (crc32(content) >> 24) as u8;
    for counter in 0u64..=65536 {
        let mut prefix = [0u8; 11];
        prefix[..8].copy_from_slice(&counter.to_le_bytes());
        let mut plain = prefix.to_vec();
        plain.push(check);
        let encrypted = ZipCryptoKeys::new(right).encrypt(&plain);
        let decrypted_with_wrong = ZipCryptoKeys::new(wrong).decrypt(&encrypted);
        if (decrypted_with_wrong[11] == check) == slips {
            return prefix;
        }
    }
    panic!("条件を満たすヘッダーが 65537 通りで見つからない（探索が壊れている）");
}

/// ZipCrypto の鍵ストリーム（APPNOTE 6.1「Traditional PKWARE Encryption」）。
struct ZipCryptoKeys([u32; 3]);

impl ZipCryptoKeys {
    fn new(password: &[u8]) -> Self {
        let mut keys = Self([0x1234_5678, 0x2345_6789, 0x3456_7890]);
        for &b in password {
            keys.update(b);
        }
        keys
    }

    /// `crc32(crc, b)`＝表引きの 1 段（`table[(crc ^ b) & 0xff] ^ (crc >> 8)`）。
    fn crc32_step(crc: u32, b: u8) -> u32 {
        let mut entry = (crc ^ b as u32) & 0xff;
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(entry & 1);
            entry = (entry >> 1) ^ (0xEDB88320 & mask);
        }
        entry ^ (crc >> 8)
    }

    fn update(&mut self, c: u8) {
        let k = &mut self.0;
        k[0] = Self::crc32_step(k[0], c);
        k[1] = k[1].wrapping_add(k[0] & 0xff);
        k[1] = k[1].wrapping_mul(134_775_813).wrapping_add(1);
        k[2] = Self::crc32_step(k[2], (k[1] >> 24) as u8);
    }

    fn stream_byte(&self) -> u8 {
        let t = (self.0[2] | 2) & 0xffff;
        ((t.wrapping_mul(t ^ 1)) >> 8) as u8
    }

    fn encrypt(mut self, plain: &[u8]) -> Vec<u8> {
        plain
            .iter()
            .map(|&c| {
                let t = self.stream_byte();
                self.update(c);
                c ^ t
            })
            .collect()
    }

    fn decrypt(mut self, encrypted: &[u8]) -> Vec<u8> {
        encrypted
            .iter()
            .map(|&c| {
                let p = c ^ self.stream_byte();
                self.update(p);
                p
            })
            .collect()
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
