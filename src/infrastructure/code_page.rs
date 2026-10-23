//! Windows コードページによるバイト列の復号（#1502 / #1633）。
//!
//! ファイル名の文字コードを書庫の中に持たない形式（ZIP のフラグ無しエントリ名・LZH）は、
//! 「どのコードページで書かれているか」を外から与えるしかない。その与えられた番号で実際に
//! 復号するのがここで、**どの番号を与えるか**を決めるのは
//! [`ArchiveEncoding`](crate::application::archive_encoding::ArchiveEncoding) の役目。
//!
//! # 先行バイトを知っているのはコードページ側
//!
//! LZH はパス区切り（`\` `/` `\xFF`）を**復号前のバイト列**の上で探すため、2 バイト文字の
//! 後続バイトが区切りと同じ値でも区切ってはいけない（CP932 の「表」= `0x95 0x5C`）。
//! どのバイトが先行バイトかは**コードページごとに違う**（CP932 は `0x81–0x9F` / `0xE0–0xFC`、
//! GBK / UHC / Big5 は `0x81–0xFE`、EUC-JP(20932) は `0x8E–0x8E` / `0xA1–0xFE` の 2 本）ので、
//! 番号を差し替えたら分割規則も一緒に動く必要がある。表は書かずに [`GetCPInfo`] から取る。

use windows::Win32::Globalization::{CPINFO, GetCPInfo};

/// UTF-8 を表す Windows コードページ番号 (`CP_UTF8`)。
///
/// 設定 `zip_filename_encoding` が未確定のときのフォールバック値。閲覧側
/// ([`ZipArchiveProvider`](crate::infrastructure::zip_provider::ZipArchiveProvider)) と展開側
/// ([`LocalFileSystem`](crate::infrastructure::local_filesystem::LocalFileSystem)) の双方が
/// 使うため、復号そのものと同じ場所に 1 つだけ置く。
pub const CP_UTF8: u32 = 65001;

/// 指定された Windows コードページのバイト列を UTF-8 文字列に変換する。
///
/// 復号できないバイトは `U+FFFD` に落ちる（`MB_ERR_INVALID_CHARS` を立てない）。名前を 1 つも
/// 出せないより、化けていても出して利用者が別のコードページを選べるほうがよいため。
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

/// UTF-8 文字列を指定された Windows コードページのバイト列に変換する（#2151）。
///
/// [`decode`] の逆向きだが、**表せない文字があれば `None`**（`WC_NO_BEST_FIT_CHARS` を立て、
/// 既定文字への置換が起きたかを `lpUsedDefaultChar` で見る）。復号は化けてでも出す方が
/// よいのに対し、こちらの用途は**鍵を `char*` の API へ渡す**ことで、似た文字へ黙って
/// 落とすと「別の鍵」になり、利用者は正しい鍵を入れ続けているのに「違う」と言われ続ける。
/// NUL を含む文字列も `None`（C 文字列として渡せない）。
///
/// UTF-8（65001）は `WideCharToMultiByte` が `lpUsedDefaultChar` を受け付けないので、
/// バイト列をそのまま返す（表せない文字は無い）。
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

/// コードページ 1 つ分の復号器（#1633）。番号と、そのコードページの先行バイト範囲を持つ。
///
/// **1 書庫（1 回の列挙）につき 1 つ作って使い回す。** [`GetCPInfo`] はエントリごとに呼ぶような
/// ものではないうえ、列挙の途中で規則が変わってはいけない。
#[derive(Clone, Debug)]
pub struct CodePageDecoder {
    code_page: u32,
    /// 先行バイトの範囲（含む–含む）。`CPINFO::LeadByte` は 12 バイト＝最大 6 組。
    lead_ranges: Vec<(u8, u8)>,
}

impl CodePageDecoder {
    /// コードページ番号から作る。範囲は [`GetCPInfo`] から取る（表を書き写さない）。
    ///
    /// 単一バイトのコードページ（1252 / 437 など）と UTF-8 は先行バイトを持たないため範囲は
    /// 空になる。UTF-8 はそれで正しい——多バイト列に ASCII のバイトが現れないので、パス区切りを
    /// バイト列の上で探しても 2 バイト目に当たることがない。
    ///
    /// 未導入のコードページ（設定ファイルへ手で書いた番号）では [`GetCPInfo`] が失敗する。
    /// そのときは範囲なし＝全バイトを単独として扱う。復号側も同様に
    /// [`decode`] のフォールバックへ落ちるので、名前が消えることはない。
    pub fn new(code_page: u32) -> Self {
        Self {
            code_page,
            lead_ranges: lead_byte_ranges(code_page),
        }
    }

    /// `b` が 2 バイト文字の先行バイトか。
    pub fn is_lead_byte(&self, b: u8) -> bool {
        self.lead_ranges
            .iter()
            .any(|&(low, high)| (low..=high).contains(&b))
    }

    /// バイト列をこのコードページの文字列へ復号する。
    pub fn decode(&self, bytes: &[u8]) -> String {
        decode(bytes, self.code_page)
    }
}

/// `code_page` の先行バイト範囲を [`GetCPInfo`] から取る。
///
/// `CPINFO::LeadByte` は「下限, 上限」の組が並び `0x00, 0x00` で終わる 12 バイト。単一バイトの
/// コードページでは全て 0 になる。**後続バイトの範囲は API が返さない**ので、先行バイトの次の
/// 1 バイトは値を問わず後続として扱う（呼び出し側の契約。CP932 の後続は `0x40–0xFC` だが、
/// これを表に書くと結局コードページごとの表を持つことになる）。
fn lead_byte_ranges(code_page: u32) -> Vec<(u8, u8)> {
    let mut info = CPINFO::default();
    // SAFETY: 書き込み先の CPINFO を渡すだけ。失敗時は info を読まない。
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

    /// **`encode` は表せる文字だけを通し、表せない文字があれば `None`**（#2151）。
    ///
    /// rar の鍵は libunrar の `RARSetPassword(char*)` が `CP_ACP` として読むので、UTF-8 の
    /// バイト列をそのまま渡すと ASCII 以外の鍵が別の鍵に化ける。ACP に落とす変換が
    /// [`decode`] で元に戻ること、best-fit（`秘` を `?` にする類）で黙って別の鍵を作らないこと、
    /// NUL は C 文字列にできないので拒むことを固定する。コードページは引数なので、開発機
    /// （ACP 932）でも CI（1252）でも同じ答えになる。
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
            "1252 に無い文字は best-fit で `?` にせず拒む"
        );
        assert_eq!(encode("a\u{1F511}b", 932), None, "絵文字は 932 に無い");
        assert_eq!(encode("a\0b", 932), None, "NUL は C 文字列として渡せない");
        assert_eq!(encode("a\0b", CP_UTF8), None);
        assert_eq!(
            encode("秘密\u{1F511}", CP_UTF8).as_deref(),
            Some("秘密\u{1F511}".as_bytes()),
            "UTF-8 は表せない文字が無いのでそのまま"
        );
    }

    /// **先行バイトの範囲はコードページごとに違う**（#1633）。
    ///
    /// ここは OS の表を読んでいる特性テストで、値そのものは Windows が持つ事実。押さえたいのは
    /// 「1 つの範囲を決め打ちにできない」こと——`0xA8` は CP932 では**単独の半角カナ**、GBK では
    /// 先行バイトである。LZH のパス分割はこの差にそのまま乗る（`0xA8 0x5C` が 1 文字か、
    /// 「`¨` + 区切り」かが変わる）。
    #[test]
    fn lead_byte_ranges_follow_the_code_page() {
        let cp932 = CodePageDecoder::new(932);
        assert!(cp932.is_lead_byte(0x81) && cp932.is_lead_byte(0x9F));
        assert!(cp932.is_lead_byte(0xE0) && cp932.is_lead_byte(0xFC));
        assert!(
            !cp932.is_lead_byte(0xA8),
            "CP932 の 0xA1–0xDF は単独の半角カナで先行バイトではない"
        );
        assert!(!cp932.is_lead_byte(0x41) && !cp932.is_lead_byte(0x80));

        let gbk = CodePageDecoder::new(936);
        assert!(
            gbk.is_lead_byte(0xA8),
            "GBK の先行バイトは 0x81–0xFE で 0xA8 を含む"
        );
        assert!(gbk.is_lead_byte(0xFE));
    }

    /// 単一バイトのコードページと UTF-8 は先行バイトを持たない。
    ///
    /// UTF-8 で範囲が空でよいのは、多バイト列の 2 バイト目以降が必ず `0x80–0xBF` で、パス区切り
    /// （`0x2F` / `0x5C` / `0xFF`）と衝突しないため。
    #[test]
    fn single_byte_code_pages_and_utf8_have_no_lead_bytes() {
        for code_page in [1252, 437, 850, 874, 1250, 1251, CP_UTF8] {
            let decoder = CodePageDecoder::new(code_page);
            let leads: Vec<u8> = (0u8..=0xFF).filter(|&b| decoder.is_lead_byte(b)).collect();
            assert!(
                leads.is_empty(),
                "CP{code_page} に先行バイトがある: {leads:02X?}"
            );
        }
    }

    /// 導入されていないコードページでは範囲なし・復号は代替へ落ちる（名前は消えない）。
    ///
    /// **`0`〜`3` を「無効な番号」の材料に使わない。** これらは `CP_ACP` / `CP_OEMCP` /
    /// `CP_MACCP` / `CP_THREAD_ACP` の擬似値で、[`GetCPInfo`] は実在のコードページとして
    /// 答える（日本語環境で `0` を渡すと CP932 の先行バイト範囲が返る）。
    #[test]
    fn an_unknown_code_page_degrades_instead_of_failing() {
        let decoder = CodePageDecoder::new(99999);
        assert!(!decoder.is_lead_byte(0x81));
        assert_eq!(decoder.decode(b"plain.txt"), "plain.txt");
    }

    #[test]
    fn decode_uses_the_given_code_page() {
        // 日本語.txt の CP932 バイト列
        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        assert_eq!(decode(raw, 932), "日本語.txt");
        assert_ne!(
            decode(raw, 1252),
            "日本語.txt",
            "別のコードページなら別の読みになる"
        );
        assert_eq!(decode(b"", 932), "");
    }
}
