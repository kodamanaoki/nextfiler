//! A helper that builds, from tests, a ZIP without the UTF-8 flag (an archive whose entry names
//! are written in Shift-JIS and the like).
//!
//! The `zip` crate accepts an entry name only as `&str` (UTF-8), and sets general purpose bit
//! flag 11 (the UTF-8 flag) for non-ASCII names (`types.rs`: `is_utf8: !file_name.is_ascii()`).
//! So the "no flag, CP932 entry name" that is common in archives from Japanese Windows cannot be
//! made with the crate's write API, and a test that tries code-page decoding (#1283) could not be
//! written. This is why it **assembles the raw binary**, and it is placed here so that both the
//! browsing side (`zip_provider`) and the extraction side (`local_filesystem::archive`) can use
//! the same archive as material.
//!
//! The ZipCrypto archive ([`build_zipcrypto_zip`]) is also raw binary for the same reason — the
//! crate's writer is `pub(crate)`, and trying the candidates of the key encoding (#2178) needs
//! material that slips through the verification value.

use std::path::Path;

/// Assembles a Stored-compression ZIP **without** the UTF-8 flag from the raw bytes of the entry
/// names and the contents.
pub fn build_legacy_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let with_extra: Vec<(&[u8], &[u8], &[u8])> = entries
        .iter()
        .map(|&(name, content)| (name, content, &[][..]))
        .collect();
    build_legacy_zip_with_extra(&with_extra)
}

/// The Info-ZIP Unicode Path extra field (0x7075). `raw_name` is the raw name in the header, and
/// the reader takes `utf8_name` only when its CRC32 matches.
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

/// One record to write into the central directory: (lfh_offset, crc, size, name, extra).
type CdRecord<'a> = (u32, u32, u32, &'a [u8], &'a [u8]);

/// The version of [`build_legacy_zip`] that can have an extra field per entry (the same one is
/// put into both the local header and the central directory).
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

/// Writes the archive of [`build_legacy_zip`] to `archive_path` and checks that **it has the
/// intended shape**.
///
/// If the UTF-8 flag were set, the reader would not perform code-page decoding, so a test that
/// uses this fixture would be "green although it tried nothing". Every time, it checks that the
/// raw bytes are in as they are, and that the UTF-8 flag is not set (i.e. it enters the
/// flag-OFF route).
pub fn make_zip_with_raw_entry_names(archive_path: &Path, entries: &[(&[u8], &[u8])]) {
    std::fs::write(archive_path, build_legacy_zip(entries)).expect("cannot write the archive");

    let mut archive =
        zip::ZipArchive::new(std::fs::File::open(archive_path).expect("cannot open the archive"))
            .unwrap();
    assert_eq!(
        archive.len(),
        entries.len(),
        "the number of entries does not match"
    );
    for (i, (raw, _)) in entries.iter().enumerate() {
        let file = archive.by_index(i).unwrap();
        assert_eq!(
            file.name_raw(),
            *raw,
            "entry {i}: the raw bytes of the name are not in it"
        );
        assert!(
            !crate::infrastructure::zip_utils::has_utf8_flag(file.flags().as_u16()),
            "entry {i}: the UTF-8 flag is set. \
             In this state it does not enter the code-page decoding route"
        );
    }
}

/// One entry of [`build_zipcrypto_zip`].
pub struct ZipCryptoEntry<'a> {
    pub name: &'a [u8],
    pub content: &'a [u8],
    /// The bytes of this entry's key. **A ZIP key is per entry**, so an entry appended with a
    /// different tool may be encoded differently even with a key of the same spelling (PR#2179
    /// review P2).
    pub password: &'a [u8],
    /// The first 11 bytes of the encryption header (originally random). Specified to make it
    /// deterministic whether the verification value passes or not with a wrong key
    /// ([`zipcrypto_prefix_slipping_through`] / [`zipcrypto_prefix_rejecting`]).
    pub header_prefix: [u8; 11],
}

/// Assembles a ZIP of Stored entries encrypted with ZipCrypto (PKWARE's traditional encryption)
/// (#2178).
///
/// The ZipCrypto writer of the `zip` crate (`with_deprecated_encryption`) is `pub(crate)`, so a
/// test cannot make a ZipCrypto archive. An implementation that tries the key-encoding
/// candidates in turn handles the case where **a wrong candidate happens to pass the 1-byte
/// password verification value (1/256)**, so it needs material that can make that case
/// deterministically — this is why `header_prefix` can be decided here.
///
/// The verification value is the most significant byte of the CRC (a form that does not set
/// general purpose bit 3; the `zip` crate checks against that). **An entry of 0 bytes has a CRC
/// of 0 and a verification value of `0x00`** — the check at the end rejects nothing, so it
/// becomes material for testing whether the candidate may be fixed for an entry.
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
        // Local File Header (general purpose bit 0 = encrypted)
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

/// Searches for a `header_prefix` such that an entry of [`build_zipcrypto_zip`] encrypted with
/// the key `right` has **its 1-byte verification value pass even when opened with a wrong key
/// `wrong`**.
///
/// The check of the verification value is "the 12th byte of the decrypted header == the most
/// significant byte of the CRC", and the result of decrypting with the wrong key depends on the
/// leading 11 bytes, so changing the 11 bytes finds a matching set at 1/256 (filling a counter
/// in little-endian from 0 in order. If none is found, the search is broken).
pub fn zipcrypto_prefix_slipping_through(right: &[u8], wrong: &[u8], content: &[u8]) -> [u8; 11] {
    zipcrypto_prefix_where(right, wrong, content, true)
}

/// The reverse of [`zipcrypto_prefix_slipping_through`] — a `header_prefix` for which the wrong
/// key `wrong` **fails at the verification value**. Most values are like that, but this is also
/// decided by a search so that a test that presupposes "it fails" does not silently go through a
/// different route by an accidental 1/256.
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
    panic!("no header that satisfies the condition among 65537 candidates (the search is broken)");
}

/// The ZipCrypto key stream (APPNOTE 6.1 "Traditional PKWARE Encryption").
struct ZipCryptoKeys([u32; 3]);

impl ZipCryptoKeys {
    fn new(password: &[u8]) -> Self {
        let mut keys = Self([0x1234_5678, 0x2345_6789, 0x3456_7890]);
        for &b in password {
            keys.update(b);
        }
        keys
    }

    /// `crc32(crc, b)` = one step of the table lookup (`table[(crc ^ b) & 0xff] ^ (crc >> 8)`).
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

/// The standard CRC-32 (ISO 3309 / ITU-T V.42 / polynomial 0xEDB88320).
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

/// `日本語.txt` in CP932 (the raw bytes that appear in a ZIP without the UTF-8 flag).
pub const SJIS_NIHONGO_TXT: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
/// The name above as the `zip` crate decodes it as CP437 (= the garbled name when the code page
/// is ignored).
pub const CP437_NIHONGO_TXT: &str = "ô·û{îΩ.txt";

/// `表` (0x95 0x5C) in CP932. **The second byte is `\`**, so read as CP437 the name becomes
/// `ò\` and looks like a "directory". Used to test whether the decision is made on the decoded
/// name.
pub const SJIS_HYOU: &[u8] = b"\x95\x5c";
/// What the above becomes at the extraction destination when read as CP437. The decoded result
/// is `ò\`, and the trailing `\` is dropped as a separator, so it becomes a **directory** named
/// `ò`.
pub const CP437_HYOU_DIR: &str = "ò";
