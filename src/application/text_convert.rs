//! テキストファイルの文字コード・改行コードの判定と一括変換（#1369）。
//!
//! すべて I/O を持たない純関数で、読み書きはジョブ（`AnalyzeTextJob` / `ConvertTextJob`）が、
//! 対象の選定と確認はコントローラーが担う。語彙は [`TextEncoding`]（プレビューの #1361 と共有）。
//!
//! 設計上の選択:
//!
//! - **変換は無損失のときだけ行う。** プレビューの復号（[`crate::application::preview`]）は
//!   化けたバイトを U+FFFD に置き換えて表示を続けるが、それをそのまま書き戻すと元の内容が
//!   失われる。ここでは変換元の復号も変換先への符号化も「置き換えたら失敗」で行い
//!   （[`decode_strict`] / [`encode_strict`]）、失敗した項目は書かずに飛ばす。encoding_rs の
//!   既定の符号化は表せない文字を `&#…;` に置き換えるので使わない。
//! - **判定は「その文字コードとして欠けなく読めるか」で決める。** BOM → ISO-2022-JP の
//!   エスケープ列 → UTF-8 → システムの ANSI コードページ → （ANSI が Shift_JIS なら）EUC-JP の
//!   順で、最初に厳密に読めたものを採る。どれでも読めなければ「判定不能」として既定では
//!   対象から外す（利用者は変換元を手で指定し直せる）。プレビューの判定（BOM と UTF-8 の
//!   妥当性だけを見て、残りは ANSI と決めつける）と違って、ここで外れを引くと書き戻しで壊す。
//! - **NUL を含むものは「バイナリ」とみなす。** BOM の無い UTF-16 もここへ落ちる——BOM 無しの
//!   UTF-16 を推測で読むと、たまたま偶数長のバイナリを「テキスト」として書き換えうる。
//! - **出力が元と同じなら「変更なし」で書かない。** 変換元と変換先が同じ文字コード（BOM の
//!   有無まで）で、改行も変えないなら符号化すらせずに変更なしとする——Shift_JIS の NEC / IBM
//!   拡張の重複符号のように、復号→符号化で別のバイト列へ写る文字があり、往復すると「何も
//!   変えていないのにファイルが書き換わる」ため。改行だけを変えるとき（Shift_JIS → Shift_JIS で
//!   CRLF → LF 等）は符号化を通るので、重複符号は WHATWG の選ぶ側（IBM 拡張の `0xFA40` 等）へ
//!   そろう。文字としては同じ（読み戻した Unicode は一致する）なので、これは受け入れている。

use crate::application::preview::TextEncoding;
use std::borrow::Cow;

/// 判定・変換で扱う 1 ファイルの上限（バイト）。これを超えるものは読まずに対象から外す。
///
/// 全文をメモリへ読み、復号した文字列と符号化した出力を同時に持つので、ピークは数倍になる。
/// テキストとしての一括変換が現実に要るのは設定ファイル・ソース・CSV の規模で、これを超える
/// ものは大抵ログやダンプ（変換すべきでないか、専用の道具の領分）。
pub const TEXT_CONVERT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// ダイアログの「冒頭」列のために覚えておく生バイト列の長さ。変換元を手で選び直したとき、
/// 読み直さずにこれを復号し直して見せる。
pub const SAMPLE_BYTES: usize = 4096;

/// 「冒頭」列に出す最大文字数。
const SAMPLE_CHARS: usize = 80;

/// ファイルの改行コードの判定結果。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LineEnding {
    /// 改行が 1 つも無い。
    None,
    Crlf,
    Lf,
    /// CR だけ（古い Mac の形式）。
    Cr,
    /// 2 種類以上が混在する。
    Mixed,
}

impl LineEnding {
    /// 表示名。改行コード名は固有名詞として扱い i18n しない（「なし」「混在」は呼び出し側で訳す）。
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Crlf => Some("CRLF"),
            Self::Lf => Some("LF"),
            Self::Cr => Some("CR"),
            Self::None | Self::Mixed => None,
        }
    }
}

/// 対象から外す理由。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Exclusion {
    /// NUL を含む（BOM の無い UTF-16 を含む）。
    Binary,
    /// どの候補でも欠けなく読めなかった。変換元を手で指定すれば対象に戻せる。
    Undetectable,
    /// [`TEXT_CONVERT_MAX_BYTES`] を超える。
    TooLarge,
    /// 読めなかった（開けない・読み取り中の失敗）。理由はジョブが別に運ぶ。
    Unreadable,
}

/// 1 ファイルの判定結果。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Detection {
    /// 判定した文字コード。外したもの（[`exclusion`](Self::exclusion) が `Some`）は `None`。
    pub encoding: Option<TextEncoding>,
    /// 先頭に判定した文字コードの BOM があったか。
    pub bom: bool,
    /// 改行コード。判定できなかったものは [`LineEnding::None`]。
    pub line_ending: LineEnding,
    pub exclusion: Option<Exclusion>,
}

impl Detection {
    /// 外したときの結果。
    pub fn excluded(reason: Exclusion) -> Self {
        Self {
            encoding: None,
            bom: false,
            line_ending: LineEnding::None,
            exclusion: Some(reason),
        }
    }
}

/// 変換先の文字コード。並び順が UI の表示順。
///
/// UTF-16LE は常に BOM を付ける——BOM の無い UTF-16 はこのモジュール自身も含めて
/// 多くの道具がテキストと認めない（[`detect`] は NUL を含むものをバイナリとみなす）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TargetEncoding {
    Utf8,
    Utf8Bom,
    ShiftJis,
    Utf16Le,
}

impl TargetEncoding {
    pub const ALL: [TargetEncoding; 4] = [Self::Utf8, Self::Utf8Bom, Self::ShiftJis, Self::Utf16Le];

    /// 書き出す文字コード。
    pub fn encoding(self) -> TextEncoding {
        match self {
            Self::Utf8 | Self::Utf8Bom => TextEncoding::Utf8,
            Self::ShiftJis => TextEncoding::ShiftJis,
            Self::Utf16Le => TextEncoding::Utf16Le,
        }
    }

    /// 先頭に BOM を付けるか。
    pub fn with_bom(self) -> bool {
        matches!(self, Self::Utf8Bom | Self::Utf16Le)
    }
}

/// 変換後の改行コード。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EolTarget {
    /// 変更しない。
    Keep,
    Crlf,
    Lf,
}

impl EolTarget {
    pub const ALL: [EolTarget; 3] = [Self::Keep, Self::Crlf, Self::Lf];

    /// この改行コードのファイルを変えずに済むか（`Keep` は常に真）。
    pub fn already(self, current: LineEnding) -> bool {
        match self {
            Self::Keep => true,
            Self::Crlf => matches!(current, LineEnding::Crlf | LineEnding::None),
            Self::Lf => matches!(current, LineEnding::Lf | LineEnding::None),
        }
    }
}

/// 変換できなかった理由。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConvertError {
    /// 変換元の文字コードとして欠けなく読めない。
    Undecodable(TextEncoding),
    /// 変換先で表せない文字がある（最初の 1 文字）。
    Unmappable { ch: char, target: TargetEncoding },
}

impl TargetEncoding {
    /// 表示名。文字コード名は固有名詞なので i18n しない。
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

/// 変換の計画。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConvertPlan {
    /// 出力が元と同じになる。書かない。
    Unchanged,
    /// この内容で書き換える。
    Rewrite(Vec<u8>),
}

/// ファイル全体のバイト列から文字コードと改行コードを判定する。
///
/// `ansi` はシステムの ANSI コードページ（[`TextEncoding::from_ansi_codepage`]）。順と理由は
/// モジュールドキュメントの「判定は〜」を参照。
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
    // 判定の過程で厳密に読めることは確かめてある。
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

/// 厳密に読めた最初の候補と、BOM があったか。
fn detect_encoding(bytes: &[u8], ansi: TextEncoding) -> Option<(TextEncoding, bool)> {
    for candidate in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
    ] {
        if let Some(bom) = candidate.bom()
            && bytes.starts_with(bom)
        {
            // BOM があっても中身がその文字コードとして壊れていれば判定不能（奇数長の UTF-16 等）。
            return decode_strict(bytes, candidate)
                .is_ok()
                .then_some((candidate, true));
        }
    }
    if has_nul_without_utf16_bom(bytes) {
        return None;
    }
    // ISO-2022-JP は 7 ビットなので UTF-8 としても妥当になる。エスケープ列を先に見る。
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

/// UTF-16 の BOM が無いのに NUL を含むか。
fn has_nul_without_utf16_bom(bytes: &[u8]) -> bool {
    let utf16_bom = [TextEncoding::Utf16Le, TextEncoding::Utf16Be]
        .into_iter()
        .filter_map(TextEncoding::bom)
        .any(|bom| bytes.starts_with(bom));
    !utf16_bom && bytes.contains(&0)
}

/// 7 ビットだけで、JIS X 0208 へ切り替えるエスケープ列（`ESC $ B` / `ESC $ @`）を含むか。
fn looks_like_iso2022jp(bytes: &[u8]) -> bool {
    bytes.is_ascii() && bytes.windows(3).any(|w| w == b"\x1b$B" || w == b"\x1b$@")
}

/// 文字列の改行コードを数えて分類する。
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

/// `encoding` として欠けなく読む。先頭にその文字コードの BOM があれば取り除く。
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

/// 改行コードをそろえる。`Keep` と、既にそろっているものは借用のまま返す。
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

/// `target` へ符号化する。表せない文字があれば置き換えずに失敗する。
pub fn encode_strict(text: &str, target: TargetEncoding) -> Result<Vec<u8>, ConvertError> {
    let mut out = Vec::with_capacity(text.len() + 3);
    if target.with_bom()
        && let Some(bom) = target.encoding().bom()
    {
        out.extend_from_slice(bom);
    }
    match target {
        TargetEncoding::Utf8 | TargetEncoding::Utf8Bom => out.extend_from_slice(text.as_bytes()),
        // encoding_rs は UTF-16 へ符号化しない（`output_encoding` が UTF-8 になる）ので自前で並べる。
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
                // `encode` は表せない文字を `&#…;` に置き換えて続けるので、最初の 1 文字を探し直す。
                let ch = text
                    .chars()
                    .find(|c| codec.encode(c.encode_utf8(&mut [0; 4])).2)
                    .unwrap_or(char::REPLACEMENT_CHARACTER);
                return Err(ConvertError::Unmappable { ch, target });
            }
            // WHATWG の Shift_JIS 符号化器は `had_unmappable` を立てずに別の字へ写す文字を持つ
            // （U+00A5 ¥ → 0x5C `\`、U+203E ‾ → 0x7E `~`、U+2212 − → U+FF0D の符号）。
            // 読み戻して元の文字列と一致しなければ、最初に食い違った文字を表せない文字とする。
            // 重複符号（NEC / IBM 拡張）は往復しても同じ Unicode に戻るので、ここには掛からない。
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

/// 元のバイト列 `raw`（変換元 `source` として読む）を `target` / `eol` へ変換する計画を立てる。
///
/// `raw` に `source` の BOM があるかどうかは `raw` 自身から読む（判定結果の `bom` を信じない——
/// 判定から実行までにファイルが書き換わっていても、いま読んだ中身で決める）。
pub fn plan_conversion(
    raw: &[u8],
    source: TextEncoding,
    target: TargetEncoding,
    eol: EolTarget,
) -> Result<ConvertPlan, ConvertError> {
    let text = decode_strict(raw, source)?;
    let source_bom = source.bom().is_some_and(|bom| raw.starts_with(bom));
    // 同じ文字コード（BOM の有無まで）で改行も変えないなら、符号化しない（モジュールドキュメント）。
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

/// 「冒頭」列に出す 1 行。`sample` は先頭 [`SAMPLE_BYTES`] までの生バイト列。
///
/// 文字コードの見分けに効くのは非 ASCII の文字なので、それを含む最初の行を選ぶ（無ければ
/// 最初の空でない行）。途中で切れたマルチバイト列や化けは U+FFFD のまま見せる——化けて
/// 見えることこそが「この文字コードではない」の手がかりになる。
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

    /// 日本語 Windows（ANSI = Shift_JIS）での判定。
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

    /// EUC-JP は Shift_JIS として読めないときの次の候補。
    #[test]
    fn eucjp_is_detected_when_sjis_fails() {
        // EUC-JP で E0 FD になる文字。Shift_JIS では E0 が先行バイトだが、FD は後続バイトに
        // なれない（多くの EUC-JP の並びは Shift_JIS の半角カナや 2 バイト文字としても読めてしまう）。
        let bytes = eucjp("\u{74D4}");
        assert!(
            decode_strict(&bytes, TextEncoding::ShiftJis).is_err(),
            "前提: この並びは Shift_JIS として読めない: {bytes:02X?}"
        );
        assert_eq!(detect_ja(&bytes).encoding, Some(TextEncoding::EucJp));
    }

    /// 落ちる条件: ANSI を緩く（置き換えで）読んで「Shift_JIS」と判定する。
    #[test]
    fn invalid_in_ansi_and_eucjp_is_undetectable() {
        // 0xFD は Shift_JIS では先行にも単独にもなれず、EUC-JP では後続が ASCII なので読めない
        // （0x80 は WHATWG の Shift_JIS が U+0080 として読むので使えない）。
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
        assert!(bytes.is_ascii(), "前提: ISO-2022-JP は 7 ビット");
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

    /// 落ちる条件: encoding_rs の既定どおり `&#…;` に置き換えて書く。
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

    /// 落ちる条件: `had_unmappable` だけを見て、WHATWG の符号化器が黙って別の字へ写す文字
    /// （¥ → `\`、‾ → `~`、− → －）を成功として書く。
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

    /// 落ちる条件: 同じ文字コードへの「変換」で、往復の写りが違う文字（NEC 選定 IBM 拡張）を
    /// 書き換える。
    #[test]
    fn same_encoding_does_not_rewrite_duplicate_codes() {
        // 0xEEEF は NEC 選定 IBM 拡張の「ⅰ」。WHATWG の符号化器は 0xFA40 を返す。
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

    /// 落ちる条件: 指定された変換元で読めないのに U+FFFD を混ぜて書く。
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
