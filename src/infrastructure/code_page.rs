//! Decoding byte strings with a Windows code page (#1502 / #1633).
//!
//! Formats that do not carry the character encoding of file names inside the archive (ZIP entry
//! names without the flag, LZH) have no choice but to be told from outside "which code page this
//! was written in". This module does the actual decoding with the number it is given; deciding
//! **which number to give** is the job of
//! [`ArchiveEncoding`](crate::application::archive_encoding::ArchiveEncoding).
//!
//! # The code page, not the caller, knows the lead bytes
//!
//! LZH looks for path separators (`\`, `/`, `\xFF`) in the **byte string before decoding**, so it
//! must not split at a trail byte of a 2-byte character even when that byte has the same value as
//! a separator (the CP932 character `表` = `0x95 0x5C`). Which bytes are lead bytes **differs per
//! code page** (CP932 has `0x81–0x9F` / `0xE0–0xFC`, GBK / UHC / Big5 have `0x81–0xFE`, and
//! EUC-JP (20932) has two ranges, `0x8E–0x8E` / `0xA1–0xFE`), so when the number is swapped the
//! splitting rule has to move with it. The table is not written out here; it is taken from
//! [`GetCPInfo`].

use windows::Win32::Globalization::{CPINFO, GetCPInfo};

/// The Windows code page number for UTF-8 (`CP_UTF8`).
///
/// The fallback value while the setting `zip_filename_encoding` is undecided. Both the browsing
/// side ([`ZipArchiveProvider`](crate::infrastructure::zip_provider::ZipArchiveProvider)) and the
/// extraction side ([`LocalFileSystem`](crate::infrastructure::local_filesystem::LocalFileSystem))
/// use it, so it lives in exactly one place, next to the decoding itself.
pub const CP_UTF8: u32 = 65001;

/// Converts a byte string in the given Windows code page to a UTF-8 string.
///
/// Bytes that cannot be decoded fall to `U+FFFD` (`MB_ERR_INVALID_CHARS` is not set). Showing a
/// garbled name is better than showing no name at all, because the user can then pick another code
/// page.
pub fn decode(bytes: &[u8], code_page: u32) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

    if bytes.is_empty() {
        return String::new();
    }

    unsafe {
        let wide_len =
            MultiByteToWideChar(code_page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if wide_len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }

        let mut wide_buf = vec![0u16; wide_len as usize];
        MultiByteToWideChar(
            code_page,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide_buf),
        );

        String::from_utf16_lossy(&wide_buf)
    }
}

/// Converts a UTF-8 string to a byte string in the given Windows code page (#2151).
///
/// The reverse of [`decode`], but **it returns `None` if any character cannot be represented**
/// (`WC_NO_BEST_FIT_CHARS` is set, and `lpUsedDefaultChar` tells whether a replacement with the
/// default character happened). Decoding is better off showing garbled text, whereas this is used
/// to **pass a key to an API that takes `char*`**: silently falling to a similar character would
/// produce "a different key", and the user who keeps typing the correct key would keep being told
/// it is "wrong". A string that contains NUL is also `None` (it cannot be passed as a C string).
///
/// For UTF-8 (65001), `WideCharToMultiByte` does not accept `lpUsedDefaultChar`, so the byte
/// string is returned as is (there is no character that cannot be represented).
pub fn encode(text: &str, code_page: u32) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
    use windows_core::{BOOL, PCSTR};

    if text.contains('\0') {
        return None;
    }
    if text.is_empty() {
        return Some(Vec::new());
    }
    if code_page == CP_UTF8 {
        return Some(text.as_bytes().to_vec());
    }

    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let len = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            None,
            PCSTR::null(),
            None,
        );
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let mut used_default = BOOL(0);
        let written = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            Some(&mut buf),
            PCSTR::null(),
            Some(&mut used_default),
        );
        if written <= 0 || used_default.as_bool() {
            return None;
        }
        buf.truncate(written as usize);
        Some(buf)
    }
}

/// A decoder for one code page (#1633). It holds the number and the lead-byte ranges of that code
/// page.
///
/// **Create one per archive (per listing) and reuse it.** [`GetCPInfo`] is not something to call
/// per entry, and the rule must not change in the middle of a listing.
#[derive(Clone, Debug)]
pub struct CodePageDecoder {
    code_page: u32,
    /// The lead-byte ranges (inclusive–inclusive). `CPINFO::LeadByte` is 12 bytes = at most 6
    /// pairs.
    lead_ranges: Vec<(u8, u8)>,
}

impl CodePageDecoder {
    /// Creates a decoder from a code page number. The ranges are taken from [`GetCPInfo`] (the
    /// table is not copied out).
    ///
    /// Single-byte code pages (1252 / 437 and so on) and UTF-8 have no lead bytes, so the ranges
    /// are empty. That is correct for UTF-8: an ASCII byte never appears in a multi-byte sequence,
    /// so searching for a path separator in the byte string can never hit a second byte.
    ///
    /// For a code page that is not installed (a number written by hand into the config file),
    /// [`GetCPInfo`] fails. Then there are no ranges, i.e. every byte is treated as standalone. The
    /// decoding side likewise falls to the fallback of [`decode`], so the name never disappears.
    pub fn new(code_page: u32) -> Self {
        Self {
            code_page,
            lead_ranges: lead_byte_ranges(code_page),
        }
    }

    /// Whether `b` is a lead byte of a 2-byte character.
    pub fn is_lead_byte(&self, b: u8) -> bool {
        self.lead_ranges
            .iter()
            .any(|&(low, high)| (low..=high).contains(&b))
    }

    /// Decodes a byte string into a string of this code page.
    pub fn decode(&self, bytes: &[u8]) -> String {
        decode(bytes, self.code_page)
    }
}

/// Takes the lead-byte ranges of `code_page` from [`GetCPInfo`].
///
/// `CPINFO::LeadByte` is 12 bytes: a sequence of "lower bound, upper bound" pairs ending with
/// `0x00, 0x00`. For a single-byte code page it is all 0. **The API does not return the range of
/// trail bytes**, so the byte following a lead byte is treated as a trail byte whatever its value
/// (the caller's contract. The CP932 trail byte is `0x40–0xFC`, but writing that into a table would
/// mean keeping a per-code-page table after all).
fn lead_byte_ranges(code_page: u32) -> Vec<(u8, u8)> {
    let mut info = CPINFO::default();
    // SAFETY: only passes the CPINFO to write into. On failure, info is not read.
    if unsafe { GetCPInfo(code_page, &mut info) }.is_err() {
        return Vec::new();
    }

    info.LeadByte
        .as_chunks::<2>()
        .0
        .iter()
        .take_while(|pair| pair[0] != 0 || pair[1] != 0)
        .map(|pair| (pair[0], pair[1]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **`encode` lets through only representable characters, and returns `None` if any character
    /// cannot be represented** (#2151).
    ///
    /// The rar key is read by libunrar's `RARSetPassword(char*)` as `CP_ACP`, so passing the UTF-8
    /// byte string as is turns a non-ASCII key into a different key. This pins down that the
    /// conversion to the ACP is undone by [`decode`], that best-fit (the kind that turns `秘` into
    /// `?`) does not silently build a different key, and that NUL is refused because it cannot
    /// be a C string. The code page is an argument, so the answer is the same whatever the
    /// machine's ACP is (932, 1252, ...).
    #[test]
    fn encode_round_trips_representable_text_and_refuses_the_rest() {
        assert_eq!(
            encode("秘密", 932).as_deref(),
            Some(&[0x94, 0xE9, 0x96, 0xA7][..])
        );
        assert_eq!(decode(&encode("秘密", 932).unwrap(), 932), "秘密");
        assert_eq!(
            encode("pass word", 1252).as_deref(),
            Some(b"pass word".as_slice())
        );
        assert_eq!(encode("", 932).as_deref(), Some(&[][..]));

        assert_eq!(
            encode("秘密", 1252),
            None,
            "a character missing from 1252 is refused, not turned into `?` by best-fit"
        );
        assert_eq!(
            encode("a\u{1F511}b", 932),
            None,
            "emoji does not exist in 932"
        );
        assert_eq!(
            encode("a\0b", 932),
            None,
            "NUL cannot be passed as a C string"
        );
        assert_eq!(encode("a\0b", CP_UTF8), None);
        assert_eq!(
            encode("秘密\u{1F511}", CP_UTF8).as_deref(),
            Some("秘密\u{1F511}".as_bytes()),
            "UTF-8 has no unrepresentable characters, so the text goes through as is"
        );
    }

    /// **The lead-byte ranges differ per code page** (#1633).
    ///
    /// This is a characterization test that reads the OS table; the values themselves are facts
    /// Windows holds. What it pins down is that "a single range cannot be hard-coded" — `0xA8` is
    /// a **standalone half-width katakana** in CP932 but a lead byte in GBK. LZH path splitting
    /// rides directly on this difference (whether `0xA8 0x5C` is one character or "`¨` + a
    /// separator" changes).
    #[test]
    fn lead_byte_ranges_follow_the_code_page() {
        let cp932 = CodePageDecoder::new(932);
        assert!(cp932.is_lead_byte(0x81) && cp932.is_lead_byte(0x9F));
        assert!(cp932.is_lead_byte(0xE0) && cp932.is_lead_byte(0xFC));
        assert!(
            !cp932.is_lead_byte(0xA8),
            "CP932 0xA1–0xDF are standalone half-width katakana, not lead bytes"
        );
        assert!(!cp932.is_lead_byte(0x41) && !cp932.is_lead_byte(0x80));

        let gbk = CodePageDecoder::new(936);
        assert!(
            gbk.is_lead_byte(0xA8),
            "GBK lead bytes are 0x81–0xFE, which includes 0xA8"
        );
        assert!(gbk.is_lead_byte(0xFE));
    }

    /// Single-byte code pages and UTF-8 have no lead bytes.
    ///
    /// The ranges may be empty for UTF-8 because the second and later bytes of a multi-byte
    /// sequence are always `0x80–0xBF`, which never collide with the path separators (`0x2F` /
    /// `0x5C` / `0xFF`).
    #[test]
    fn single_byte_code_pages_and_utf8_have_no_lead_bytes() {
        for code_page in [1252, 437, 850, 874, 1250, 1251, CP_UTF8] {
            let decoder = CodePageDecoder::new(code_page);
            let leads: Vec<u8> = (0u8..=0xFF).filter(|&b| decoder.is_lead_byte(b)).collect();
            assert!(
                leads.is_empty(),
                "CP{code_page} has lead bytes: {leads:02X?}"
            );
        }
    }

    /// For a code page that is not installed there are no ranges, and decoding falls to the
    /// fallback (the name does not disappear).
    ///
    /// **Do not use `0`–`3` as material for an "invalid number".** They are the pseudo values
    /// `CP_ACP` / `CP_OEMCP` / `CP_MACCP` / `CP_THREAD_ACP`, and [`GetCPInfo`] answers for them as
    /// real code pages (passing `0` on a Japanese system returns the CP932 lead-byte ranges).
    #[test]
    fn an_unknown_code_page_degrades_instead_of_failing() {
        let decoder = CodePageDecoder::new(99999);
        assert!(!decoder.is_lead_byte(0x81));
        assert_eq!(decoder.decode(b"plain.txt"), "plain.txt");
    }

    #[test]
    fn decode_uses_the_given_code_page() {
        // The CP932 byte string of `日本語.txt`
        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        assert_eq!(decode(raw, 932), "日本語.txt");
        assert_ne!(
            decode(raw, 1252),
            "日本語.txt",
            "a different code page gives a different reading"
        );
        assert_eq!(decode(b"", 932), "");
    }
}
