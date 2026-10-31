//! Detection and bulk conversion of the character encoding and the line ending of text files
//! (#1369).
//!
//! All are pure functions with no I/O; reading and writing are done by jobs (`AnalyzeTextJob` /
//! `ConvertTextJob`), and the selection and confirmation of targets by the controller. The
//! vocabulary is [`TextEncoding`] (shared with #1361 of the preview).
//!
//! Design choices:
//!
//! - **Conversion is done only when it is lossless.** The decoding of the preview
//!   ([`crate::application::preview`]) replaces garbled bytes with U+FFFD and keeps displaying, but
//!   writing that back as it is would lose the original content. Here both the decoding of the
//!   source and the encoding to the destination are done as "fail if replaced" ([`decode_strict`] /
//!   [`encode_strict`]), and an item that failed is skipped without being written. The default
//!   encoding of encoding_rs replaces unrepresentable characters with `&#…;`, so it is not used.
//! - **Detection is decided by "can it be read without gaps as that encoding".** In the order BOM →
//!   the escape sequence of ISO-2022-JP → UTF-8 → the system's ANSI code page → (if ANSI is
//!   Shift_JIS) EUC-JP, the first one that could be read strictly is adopted. If none can read it,
//!   it is "undeterminable" and by default it is excluded from the targets (the user can specify
//!   the source by hand again). Unlike the detection of the preview (which looks only at the BOM
//!   and UTF-8 validity and assumes the rest to be ANSI), drawing a wrong one here would break the
//!   file on write-back.
//! - **Anything containing NUL is regarded as "binary".** UTF-16 without a BOM also falls here — if
//!   UTF-16 without a BOM were read by guess, binary of even length could happen to be rewritten as
//!   "text".
//! - **If the output is the same as the original, it is "unchanged" and not written.** If the
//!   source and destination have the same character encoding (down to the presence of a BOM) and
//!   the line ending is not changed either, it is treated as unchanged without even encoding —
//!   because there are characters that map to a different byte sequence by decoding → encoding,
//!   such as the duplicate codes of the NEC / IBM extensions of Shift_JIS, and a round trip would
//!   "rewrite the file although nothing was changed". When only the line ending is changed (CRLF →
//!   LF with Shift_JIS → Shift_JIS, etc.) it goes through encoding, so duplicate codes align to the
//!   side WHATWG chooses (`0xFA40` of the IBM extension, etc.). They are the same as characters
//!   (the Unicode read back matches), so this is accepted.

use crate::application::preview::TextEncoding;
use std::borrow::Cow;

/// The upper limit (bytes) of one file handled by detection and conversion. What exceeds this is
/// excluded from the targets without being read.
///
/// The whole text is read into memory and holds the decoded string and the encoded output at the
/// same time, so the peak is several times larger. The bulk conversion as text is really needed at
/// the scale of configuration files, sources, and CSV, and what exceeds this is mostly logs and
/// dumps (they should not be converted, or are the domain of a dedicated tool).
pub const TEXT_CONVERT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The length of the raw byte sequence kept for the "Beginning" column of the dialog. When the user
/// re-selects the source by hand, this is decoded again and shown without re-reading.
pub const SAMPLE_BYTES: usize = 4096;

/// The maximum number of characters shown in the "Beginning" column.
const SAMPLE_CHARS: usize = 80;

/// The detection result of the line ending of a file.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LineEnding {
    /// There is no line ending at all.
    None,
    Crlf,
    Lf,
    /// CR only (the old Mac format).
    Cr,
    /// Two or more kinds are mixed.
    Mixed,
}

impl LineEnding {
    /// Display name. Line ending names are treated as proper nouns and not i18n'd ("None" and
    /// "Mixed" are translated by the caller).
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Crlf => Some("CRLF"),
            Self::Lf => Some("LF"),
            Self::Cr => Some("CR"),
            Self::None | Self::Mixed => None,
        }
    }
}

/// The reason for excluding from the targets.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Exclusion {
    /// Contains NUL (including UTF-16 without a BOM).
    Binary,
    /// None of the candidates could read it without gaps. It can be brought back into the targets
    /// by specifying the source by hand.
    Undetectable,
    /// Exceeds [`TEXT_CONVERT_MAX_BYTES`].
    TooLarge,
    /// Could not be read (cannot be opened, or a failure during reading). The reason is carried
    /// separately by the job.
    Unreadable,
}

/// The detection result of one file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Detection {
    /// The detected character encoding. `None` for one that was excluded
    /// ([`exclusion`](Self::exclusion) is `Some`).
    pub encoding: Option<TextEncoding>,
    /// Whether there was a BOM of the detected character encoding at the start.
    pub bom: bool,
    /// The line ending. [`LineEnding::None`] for one that could not be determined.
    pub line_ending: LineEnding,
    pub exclusion: Option<Exclusion>,
}

impl Detection {
    /// The result when excluded.
    pub fn excluded(reason: Exclusion) -> Self {
        Self {
            encoding: None,
            bom: false,
            line_ending: LineEnding::None,
            exclusion: Some(reason),
        }
    }
}

/// The destination character encoding. The order is the display order of the UI.
///
/// UTF-16LE always gets a BOM — UTF-16 without a BOM is not recognized as text by many tools,
/// including this module itself ([`detect`] regards anything containing NUL as binary).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TargetEncoding {
    Utf8,
    Utf8Bom,
    ShiftJis,
    Utf16Le,
}

impl TargetEncoding {
    pub const ALL: [TargetEncoding; 4] = [Self::Utf8, Self::Utf8Bom, Self::ShiftJis, Self::Utf16Le];

    /// The character encoding to write out.
    pub fn encoding(self) -> TextEncoding {
        match self {
            Self::Utf8 | Self::Utf8Bom => TextEncoding::Utf8,
            Self::ShiftJis => TextEncoding::ShiftJis,
            Self::Utf16Le => TextEncoding::Utf16Le,
        }
    }

    /// Whether to put a BOM at the start.
    pub fn with_bom(self) -> bool {
        matches!(self, Self::Utf8Bom | Self::Utf16Le)
    }
}

/// The line ending after conversion.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EolTarget {
    /// Do not change.
    Keep,
    Crlf,
    Lf,
}

impl EolTarget {
    pub const ALL: [EolTarget; 3] = [Self::Keep, Self::Crlf, Self::Lf];

    /// Whether a file with this line ending can be left unchanged (`Keep` is always true).
    pub fn already(self, current: LineEnding) -> bool {
        match self {
            Self::Keep => true,
            Self::Crlf => matches!(current, LineEnding::Crlf | LineEnding::None),
            Self::Lf => matches!(current, LineEnding::Lf | LineEnding::None),
        }
    }
}

/// The reason it could not be converted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConvertError {
    /// It cannot be read without gaps as the source character encoding.
    Undecodable(TextEncoding),
    /// There is a character that cannot be represented in the destination (the first one
    /// character).
    Unmappable { ch: char, target: TargetEncoding },
}

impl TargetEncoding {
    /// Display name. Character encoding names are proper nouns, so they are not i18n'd.
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8Bom => "UTF-8 (BOM)",
            other => other.encoding().label(),
        }
    }
}

impl From<ConvertError> for crate::domain::error::AppError {
    fn from(e: ConvertError) -> Self {
        match e {
            ConvertError::Undecodable(encoding) => Self::TextUndecodable {
                encoding: encoding.label().to_string(),
            },
            ConvertError::Unmappable { ch, target } => Self::TextUnmappable {
                ch: ch.to_string(),
                target: target.label().to_string(),
            },
        }
    }
}

/// The plan of conversion.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConvertPlan {
    /// The output becomes the same as the original. Not written.
    Unchanged,
    /// Rewrite with this content.
    Rewrite(Vec<u8>),
}

/// Detects the character encoding and the line ending from the byte sequence of the whole file.
///
/// `ansi` is the system's ANSI code page ([`TextEncoding::from_ansi_codepage`]). For the order and
/// reasons, see "Detection is decided by ..." in the module documentation.
pub fn detect(bytes: &[u8], ansi: TextEncoding) -> Detection {
    let found = detect_encoding(bytes, ansi);
    let Some((encoding, bom)) = found else {
        let reason = if has_nul_without_utf16_bom(bytes) {
            Exclusion::Binary
        } else {
            Exclusion::Undetectable
        };
        return Detection::excluded(reason);
    };
    // That it can be read strictly has been confirmed in the course of detection.
    let line_ending = decode_strict(bytes, encoding)
        .map(|text| line_ending_of(&text))
        .unwrap_or(LineEnding::None);
    Detection {
        encoding: Some(encoding),
        bom,
        line_ending,
        exclusion: None,
    }
}

/// The first candidate that could be read strictly, and whether there was a BOM.
fn detect_encoding(bytes: &[u8], ansi: TextEncoding) -> Option<(TextEncoding, bool)> {
    for candidate in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
    ] {
        if let Some(bom) = candidate.bom()
            && bytes.starts_with(bom)
        {
            // Even with a BOM, if the content is broken as that character encoding it is
            // undeterminable (UTF-16 of odd length, etc.).
            return decode_strict(bytes, candidate)
                .is_ok()
                .then_some((candidate, true));
        }
    }
    if has_nul_without_utf16_bom(bytes) {
        return None;
    }
    // ISO-2022-JP is 7-bit, so it is also valid as UTF-8. Look at the escape sequence first.
    if looks_like_iso2022jp(bytes) && decode_strict(bytes, TextEncoding::Iso2022Jp).is_ok() {
        return Some((TextEncoding::Iso2022Jp, false));
    }
    if std::str::from_utf8(bytes).is_ok() {
        return Some((TextEncoding::Utf8, false));
    }
    let mut fallbacks = vec![ansi];
    if ansi == TextEncoding::ShiftJis {
        fallbacks.push(TextEncoding::EucJp);
    }
    fallbacks
        .into_iter()
        .find(|&candidate| decode_strict(bytes, candidate).is_ok())
        .map(|candidate| (candidate, false))
}

/// Whether it contains NUL although there is no BOM of UTF-16.
fn has_nul_without_utf16_bom(bytes: &[u8]) -> bool {
    let utf16_bom = [TextEncoding::Utf16Le, TextEncoding::Utf16Be]
        .into_iter()
        .filter_map(TextEncoding::bom)
        .any(|bom| bytes.starts_with(bom));
    !utf16_bom && bytes.contains(&0)
}

/// Whether it is 7-bit only and contains an escape sequence (`ESC $ B` / `ESC $ @`) that switches
/// to JIS X 0208.
fn looks_like_iso2022jp(bytes: &[u8]) -> bool {
    bytes.is_ascii() && bytes.windows(3).any(|w| w == b"\x1b$B" || w == b"\x1b$@")
}

/// Counts the line endings of a string and classifies them.
pub fn line_ending_of(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let (mut crlf, mut lf, mut cr) = (false, false, false);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf = true;
                i += 1;
            }
            b'\r' => cr = true,
            b'\n' => lf = true,
            _ => {}
        }
        i += 1;
    }
    match (crlf, lf, cr) {
        (false, false, false) => LineEnding::None,
        (true, false, false) => LineEnding::Crlf,
        (false, true, false) => LineEnding::Lf,
        (false, false, true) => LineEnding::Cr,
        _ => LineEnding::Mixed,
    }
}

/// Reads as `encoding` without gaps. If there is a BOM of that character encoding at the start, it
/// is removed.
pub fn decode_strict(bytes: &[u8], encoding: TextEncoding) -> Result<Cow<'_, str>, ConvertError> {
    let body = match encoding.bom() {
        Some(bom) => bytes.strip_prefix(bom).unwrap_or(bytes),
        None => bytes,
    };
    encoding
        .codec()
        .decode_without_bom_handling_and_without_replacement(body)
        .ok_or(ConvertError::Undecodable(encoding))
}

/// Aligns the line endings. `Keep` and ones already aligned are returned as borrowed.
pub fn normalize_eol(text: &str, target: EolTarget) -> Cow<'_, str> {
    let newline = match target {
        EolTarget::Keep => return Cow::Borrowed(text),
        EolTarget::Crlf => "\r\n",
        EolTarget::Lf => "\n",
    };
    if target.already(line_ending_of(text)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut rest = text;
    while let Some(pos) = rest.find(['\r', '\n']) {
        out.push_str(&rest[..pos]);
        out.push_str(newline);
        let skip = if rest[pos..].starts_with("\r\n") {
            2
        } else {
            1
        };
        rest = &rest[pos + skip..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Encodes to `target`. If there is a character that cannot be represented, it fails without
/// replacing.
pub fn encode_strict(text: &str, target: TargetEncoding) -> Result<Vec<u8>, ConvertError> {
    let mut out = Vec::with_capacity(text.len() + 3);
    if target.with_bom()
        && let Some(bom) = target.encoding().bom()
    {
        out.extend_from_slice(bom);
    }
    match target {
        TargetEncoding::Utf8 | TargetEncoding::Utf8Bom => out.extend_from_slice(text.as_bytes()),
        // encoding_rs does not encode to UTF-16 (`output_encoding` becomes UTF-8), so lay it out
        // ourselves.
        TargetEncoding::Utf16Le => {
            out.reserve(text.len() * 2);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        TargetEncoding::ShiftJis => {
            let codec = target.encoding().codec();
            let (bytes, _, had_unmappable) = codec.encode(text);
            if had_unmappable {
                // `encode` keeps going by replacing unrepresentable characters with `&#…;`, so
                // search for the first one character again.
                let ch = text
                    .chars()
                    .find(|c| codec.encode(c.encode_utf8(&mut [0; 4])).2)
                    .unwrap_or(char::REPLACEMENT_CHARACTER);
                return Err(ConvertError::Unmappable { ch, target });
            }
            // The Shift_JIS encoder of WHATWG has characters that it maps to a different character
            // without setting `had_unmappable` (U+00A5 ¥ → 0x5C `\`, U+203E ‾ → 0x7E `~`, U+2212 −
            // → the code of U+FF0D). If what is read back does not match the original string, the
            // first character that diverged is taken as the unrepresentable character. Duplicate
            // codes (NEC / IBM extensions) return to the same Unicode on a round trip, so they are
            // not caught here.
            let decoded = codec
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .unwrap_or_default();
            if decoded != text {
                let ch = text
                    .chars()
                    .zip(decoded.chars().map(Some).chain(std::iter::repeat(None)))
                    .find(|(a, b)| Some(*a) != *b)
                    .map_or(char::REPLACEMENT_CHARACTER, |(a, _)| a);
                return Err(ConvertError::Unmappable { ch, target });
            }
            out.extend_from_slice(&bytes);
        }
    }
    Ok(out)
}

/// Makes the plan to convert the original byte sequence `raw` (read as the source `source`) to
/// `target` / `eol`.
///
/// Whether `raw` has the BOM of `source` is read from `raw` itself (the `bom` of the detection
/// result is not trusted — even if the file was rewritten between the detection and the execution,
/// it is decided by the content just read).
pub fn plan_conversion(
    raw: &[u8],
    source: TextEncoding,
    target: TargetEncoding,
    eol: EolTarget,
) -> Result<ConvertPlan, ConvertError> {
    let text = decode_strict(raw, source)?;
    let source_bom = source.bom().is_some_and(|bom| raw.starts_with(bom));
    // If the character encoding is the same (down to the presence of a BOM) and the line ending is
    // not changed either, do not encode (module documentation).
    if source == target.encoding()
        && source_bom == target.with_bom()
        && eol.already(line_ending_of(&text))
    {
        return Ok(ConvertPlan::Unchanged);
    }
    let output = encode_strict(&normalize_eol(&text, eol), target)?;
    if output == raw {
        return Ok(ConvertPlan::Unchanged);
    }
    Ok(ConvertPlan::Rewrite(output))
}

/// One line shown in the "Beginning" column. `sample` is the raw byte sequence up to the first
/// [`SAMPLE_BYTES`].
///
/// What helps tell character encodings apart is non-ASCII characters, so the first line containing
/// them is chosen (if none, the first non-empty line). A multibyte sequence cut off midway or
/// garbled text is shown as U+FFFD — looking garbled is exactly the clue for "it is not this
/// character encoding".
pub fn sample_line(sample: &[u8], encoding: TextEncoding) -> String {
    let body = match encoding.bom() {
        Some(bom) => sample.strip_prefix(bom).unwrap_or(sample),
        None => sample,
    };
    let (text, _) = encoding.codec().decode_without_bom_handling(body);
    let mut lines = text
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let first = lines.clone().next();
    let line = lines.find(|l| !l.is_ascii()).or(first).unwrap_or("");
    line.chars().take(SAMPLE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sjis(text: &str) -> Vec<u8> {
        encoding_rs::SHIFT_JIS.encode(text).0.into_owned()
    }

    fn eucjp(text: &str) -> Vec<u8> {
        encoding_rs::EUC_JP.encode(text).0.into_owned()
    }

    /// Detection on Japanese Windows (ANSI = Shift_JIS).
    fn detect_ja(bytes: &[u8]) -> Detection {
        detect(bytes, TextEncoding::ShiftJis)
    }

    #[test]
    fn sjis_bytes_are_detected_via_ansi() {
        let d = detect_ja(&sjis("日本語のテキスト\r\n二行目\r\n"));
        assert_eq!(d.encoding, Some(TextEncoding::ShiftJis));
        assert!(!d.bom);
        assert_eq!(d.line_ending, LineEnding::Crlf);
        assert_eq!(d.exclusion, None);
    }

    #[test]
    fn utf8_without_bom_is_detected_before_ansi() {
        let d = detect_ja("日本語\n".as_bytes());
        assert_eq!(d.encoding, Some(TextEncoding::Utf8));
        assert!(!d.bom);
        assert_eq!(d.line_ending, LineEnding::Lf);
    }

    #[test]
    fn utf8_bom_is_detected_with_bom_flag() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("a\r\nb".as_bytes());
        let d = detect_ja(&bytes);
        assert_eq!(d.encoding, Some(TextEncoding::Utf8));
        assert!(d.bom);
        assert_eq!(d.line_ending, LineEnding::Crlf);
    }

    #[test]
    fn utf16le_bom_is_detected() {
        let bytes = encode_strict("あ\r\n", TargetEncoding::Utf16Le).unwrap();
        let d = detect_ja(&bytes);
        assert_eq!(d.encoding, Some(TextEncoding::Utf16Le));
        assert!(d.bom);
        assert_eq!(d.line_ending, LineEnding::Crlf);
    }

    /// The next candidate when EUC-JP cannot be read as Shift_JIS.
    #[test]
    fn eucjp_is_detected_when_sjis_fails() {
        // A character that becomes E0 FD in EUC-JP. In Shift_JIS E0 is a lead byte, but FD cannot
        // be a trail byte (most EUC-JP sequences can also be read as Shift_JIS half-width katakana
        // or 2-byte characters).
        let bytes = eucjp("\u{74D4}");
        assert!(
            decode_strict(&bytes, TextEncoding::ShiftJis).is_err(),
            "Premise: this sequence cannot be read as Shift_JIS: {bytes:02X?}"
        );
        assert_eq!(detect_ja(&bytes).encoding, Some(TextEncoding::EucJp));
    }

    /// Condition to fail: reading ANSI loosely (with replacement) and detecting "Shift_JIS".
    #[test]
    fn invalid_in_ansi_and_eucjp_is_undetectable() {
        // 0xFD cannot be a lead or a single byte in Shift_JIS, and in EUC-JP the trail is ASCII so
        // it cannot be read (0x80 cannot be used because the Shift_JIS of WHATWG reads it as
        // U+0080).
        let bytes = [b'a', 0xFD, b'b'];
        assert_eq!(
            detect_ja(&bytes),
            Detection::excluded(Exclusion::Undetectable)
        );
    }

    #[test]
    fn nul_without_bom_is_binary() {
        let bytes = [b'a', 0, b'b', 0];
        assert_eq!(detect_ja(&bytes), Detection::excluded(Exclusion::Binary));
    }

    #[test]
    fn iso2022jp_escape_is_detected() {
        let bytes = encoding_rs::ISO_2022_JP.encode("日本語").0.into_owned();
        assert!(bytes.is_ascii(), "Premise: ISO-2022-JP is 7-bit");
        assert_eq!(detect_ja(&bytes).encoding, Some(TextEncoding::Iso2022Jp));
    }

    #[test]
    fn plain_ascii_is_utf8() {
        let d = detect_ja(b"hello");
        assert_eq!(d.encoding, Some(TextEncoding::Utf8));
        assert_eq!(d.line_ending, LineEnding::None);
    }

    #[test]
    fn eol_kinds_crlf_lf_cr_mixed_none() {
        assert_eq!(line_ending_of("a\r\nb\r\n"), LineEnding::Crlf);
        assert_eq!(line_ending_of("a\nb\n"), LineEnding::Lf);
        assert_eq!(line_ending_of("a\rb\r"), LineEnding::Cr);
        assert_eq!(line_ending_of("a\r\nb\n"), LineEnding::Mixed);
        assert_eq!(line_ending_of("a\rb\n"), LineEnding::Mixed);
        assert_eq!(line_ending_of("ab"), LineEnding::None);
    }

    #[test]
    fn mixed_eol_normalizes_to_crlf() {
        assert_eq!(
            normalize_eol("a\r\nb\nc\rd", EolTarget::Crlf),
            "a\r\nb\r\nc\r\nd"
        );
        assert_eq!(normalize_eol("a\r\nb\nc\rd", EolTarget::Lf), "a\nb\nc\nd");
    }

    #[test]
    fn already_normalized_eol_is_borrowed() {
        assert!(matches!(
            normalize_eol("a\r\nb", EolTarget::Crlf),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            normalize_eol("a\nb", EolTarget::Keep),
            Cow::Borrowed(_)
        ));
    }

    /// Condition to fail: writing by replacing with `&#…;` as the default of encoding_rs does.
    #[test]
    fn sjis_unmappable_is_an_error_not_entities() {
        let result = encode_strict("あ😀い", TargetEncoding::ShiftJis);
        assert_eq!(
            result,
            Err(ConvertError::Unmappable {
                ch: '😀',
                target: TargetEncoding::ShiftJis
            })
        );
    }

    /// Condition to fail: looking only at `had_unmappable` and writing as a success the characters
    /// that the encoder of WHATWG silently maps to a different character (`¥` → `\`, `‾` → `~`, `−`
    /// → `－` (U+FF0D)).
    #[test]
    fn sjis_silent_substitutions_are_unmappable() {
        for ch in ['\u{00A5}', '\u{203E}', '\u{2212}'] {
            let text = format!("a{ch}1");
            assert_eq!(
                encode_strict(&text, TargetEncoding::ShiftJis),
                Err(ConvertError::Unmappable {
                    ch,
                    target: TargetEncoding::ShiftJis
                }),
                "U+{:04X}",
                ch as u32
            );
        }
    }

    #[test]
    fn sjis_encoding_round_trips() {
        assert_eq!(
            encode_strict("日本語", TargetEncoding::ShiftJis).unwrap(),
            sjis("日本語")
        );
    }

    #[test]
    fn utf16le_output_has_bom_and_le_units() {
        assert_eq!(
            encode_strict("aあ", TargetEncoding::Utf16Le).unwrap(),
            vec![0xFF, 0xFE, 0x61, 0x00, 0x42, 0x30]
        );
    }

    #[test]
    fn utf8_bom_output_has_bom() {
        assert_eq!(
            encode_strict("a", TargetEncoding::Utf8Bom).unwrap(),
            vec![0xEF, 0xBB, 0xBF, b'a']
        );
    }

    #[test]
    fn same_encoding_and_eol_is_unchanged() {
        let raw = sjis("日本語\r\n");
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::ShiftJis,
                TargetEncoding::ShiftJis,
                EolTarget::Keep
            ),
            Ok(ConvertPlan::Unchanged)
        );
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::ShiftJis,
                TargetEncoding::ShiftJis,
                EolTarget::Crlf
            ),
            Ok(ConvertPlan::Unchanged)
        );
    }

    /// Condition to fail: in a "conversion" to the same character encoding, a character whose
    /// round-trip mapping differs (an NEC-selected IBM extension) is rewritten.
    #[test]
    fn same_encoding_does_not_rewrite_duplicate_codes() {
        // 0xEEEF is `ⅰ` (small Roman numeral one) of the NEC-selected IBM extension. The encoder of
        // WHATWG returns 0xFA40.
        let raw = vec![0xEE, 0xEF];
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::ShiftJis,
                TargetEncoding::ShiftJis,
                EolTarget::Keep
            ),
            Ok(ConvertPlan::Unchanged)
        );
    }

    #[test]
    fn sjis_to_utf8_with_lf_rewrites() {
        let raw = sjis("日本語\r\n");
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::ShiftJis,
                TargetEncoding::Utf8,
                EolTarget::Lf
            ),
            Ok(ConvertPlan::Rewrite("日本語\n".as_bytes().to_vec()))
        );
    }

    #[test]
    fn utf8_bom_to_utf8_drops_bom() {
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice("a\n".as_bytes());
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::Utf8,
                TargetEncoding::Utf8,
                EolTarget::Keep
            ),
            Ok(ConvertPlan::Rewrite(b"a\n".to_vec()))
        );
    }

    #[test]
    fn eol_only_change_rewrites() {
        assert_eq!(
            plan_conversion(
                b"a\nb",
                TextEncoding::Utf8,
                TargetEncoding::Utf8,
                EolTarget::Crlf
            ),
            Ok(ConvertPlan::Rewrite(b"a\r\nb".to_vec()))
        );
    }

    /// Condition to fail: mixing in U+FFFD and writing when it cannot be read with the specified
    /// source.
    #[test]
    fn forced_wrong_source_fails_strict_decode() {
        let raw = sjis("日本語");
        assert_eq!(
            plan_conversion(
                &raw,
                TextEncoding::Utf8,
                TargetEncoding::Utf8Bom,
                EolTarget::Keep
            ),
            Err(ConvertError::Undecodable(TextEncoding::Utf8))
        );
    }

    #[test]
    fn unmappable_target_fails_the_plan() {
        let raw = "😀".as_bytes();
        assert!(matches!(
            plan_conversion(
                raw,
                TextEncoding::Utf8,
                TargetEncoding::ShiftJis,
                EolTarget::Keep
            ),
            Err(ConvertError::Unmappable { ch: '😀', .. })
        ));
    }

    #[test]
    fn sample_prefers_the_first_non_ascii_line() {
        let raw = sjis("header\r\n\r\n日本語の行\r\n");
        assert_eq!(sample_line(&raw, TextEncoding::ShiftJis), "日本語の行");
        assert_eq!(
            sample_line(b"\n  first  \nsecond", TextEncoding::Utf8),
            "first"
        );
    }

    #[test]
    fn sample_strips_bom_and_shows_mojibake_for_wrong_encoding() {
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice("あ".as_bytes());
        assert_eq!(sample_line(&raw, TextEncoding::Utf8), "あ");
        assert_ne!(sample_line(&sjis("日本語"), TextEncoding::Utf8), "日本語");
    }
}
