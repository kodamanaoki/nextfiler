//! 偽装を狙って組まれたファイル名の検出（#1372）。
//!
//! 「拡張子が実際とは違って見えるように**作り込まれた**名前」だけを拾う。判定は名前の
//! 文字列走査だけで完結し、FS への問い合わせも属性の参照も行わない（呼び出し元の
//! [`RowDecorator`] は可視行ごと・再描画ごとに走るため）。
//!
//! [`RowDecorator`]: crate::application::item_model::RowDecorator
//!
//! # 拾うもの・拾わないもの
//!
//! 3 つの規則はいずれも「うっかり生まれた名前」ではなく「**騙すために組んだ名前**」に
//! 当たるよう、意図的に狭く書いてある。誤検出を出すと利用者が警告色を無視するようになり、
//! 本当に危ないファイルが埋もれる——網を広げるより、外さないことを優先する。
//!
//! | 規則 | 例（拾う） | 例（拾わない） |
//! | --- | --- | --- |
//! | [`BidiControl`](SuspicionKind::BidiControl) | `photo\u{202E}gnp.exe` | — |
//! | [`PaddedExtension`](SuspicionKind::PaddedExtension) | `document.txt          .exe` | `my file .txt`（空白 1 個） |
//! | [`DoubleExtension`](SuspicionKind::DoubleExtension) | `invoice.pdf.exe` / `invoice.pdf.lnk` | `setup.v1.exe` / `data.tar.gz` |
//!
//! 2 つの拡張子規則は**隙間を作らないよう組んである**。拡張子の周りの空白は
//! [`normalized`] が落とすので、`invoice.pdf .exe`（空白 1 個＝詰め物の閾値未満）も
//! 二重拡張子として拾う。ここを繋がないと、`invoice.pdf.exe` に空白を 1 つ足すだけで
//! 両方の規則をすり抜けられる。
//!
//! # 名前は「パス」ではない
//!
//! 拡張子の切り出しに [`std::path::Path`] を通さない。`Path` は `/` と `\` をセパレーターと
//! 解釈するが、ここへ来るのは 1 項目の**表示名**で、フラット ID の FS（Google Drive / Box）では
//! 名前にセパレーター相当の文字が入り得る。`Path` に食わせると名前の一部が「親ディレクトリ」
//! として捨てられ、その項目だけ判定が静かに変わる。

use std::borrow::Cow;

use crate::domain::file_type_group::FileTypeGroup;

/// 拡張子の直前にこれだけ空白が連なっていたら偽装とみなす。
///
/// 1〜3 個は「`report .txt`」のように手で打った名前にも現れる。4 個以上を拡張子の直前に
/// 置く理由は、**一覧の幅から本当の拡張子を押し出す**以外に無い。値を下げると誤検出が、
/// 上げると `document.txt   .exe` のような短い詰め物が漏れる。
const MIN_PADDING: usize = 4;

/// 二重拡張子の**外側**に来たら危険とみなす拡張子（小文字・ドットなし）。
///
/// # なぜ [`FileTypeGroup::Executable`] をそのまま使わないか
///
/// あちらは**色分けと `type=` 検索のための見た目のグループ**で、`lnk` / `js` / `hta` のような
/// 「実行はされるがファイル種別としては実行ファイルに見せたくないもの」を持たない。
/// そこへ相乗りすると 2 方向に壊れる——(1) 最も多い手口である `invoice.pdf.lnk` /
/// `請求書.pdf.js` を丸ごと取り逃がす、(2) 誰かが色分けの都合で `Executable` から語を抜いた
/// 瞬間に、**セキュリティ規則が静かに狭まる**。表を分けたうえで
/// `risky_extensions_cover_every_executable_group_extension` が包含を門にしてある
/// （`Executable` に語を足すとここで落ちる）。
///
/// # 収録の基準
///
/// 「Windows でダブルクリックすると実行され、かつ `<無害な拡張子>.<これ>` という綴りに
/// 正当な用途が無い」もの。`py` / `sh` のように関連付け次第で実行される拡張子は入れない
/// （関連付けの有無を名前からは知り得ないため、誤検出が誤実行より確実に増える）。
const RISKY_FINAL_EXTENSIONS: &[&str] = &[
    // FileTypeGroup::Executable と同じ 12 語（包含は門番テストが守る）。
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "msi",
    "msix",
    "appx",
    "scr",
    "vbs",
    "vbe",
    "wsf",
    // ショートカット・スクリプト・システム設定——見た目の「実行ファイル」ではないが実行される。
    "lnk",
    "pif",
    "scf",
    "url",
    "hta",
    "js",
    "jse",
    "wsh",
    "msc",
    "cpl",
    "reg",
    "msp",
    "jar",
    // ClickOnce。`application` は配置マニフェスト、`appref-ms` はインストール済みアプリの
    // 起動用ファイルで、どちらもダブルクリックで `dfshim` 経由の起動になる。拡張子に
    // ハイフンを含む唯一の組で、`rsplit_once('.')` で切る限りは他と同じに扱える。
    "application",
    "appref-ms",
];

/// 偽装の種類。1 つの名前が複数に当たり得るため、[`suspicion`] は**欺瞞の強い順**
/// （この enum の定義順）に 1 つだけ返す。
///
/// 現在の用途（警告色を 1 色だけ塗る #1372）では種類を区別しないが、どの規則が当たったかを
/// 返すことで**テストが規則ごとに落ちる**ようになる。将来ツールチップで理由を出すときも
/// ここが供給元になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspicionKind {
    /// Unicode の双方向制御文字を含む。表示順を反転させて拡張子そのものを化けさせるため、
    /// 3 つの中で最も強い欺瞞であり、**フォルダー名でも成立する**。
    BidiControl,
    /// 最終拡張子の直前が [`MIN_PADDING`] 個以上の空白。本当の拡張子を一覧の右端の外へ
    /// 押し出す手口。
    PaddedExtension,
    /// 「無害に見える拡張子 + 実行系拡張子」の二重拡張子（`invoice.pdf.exe`）。
    DoubleExtension,
}

/// `name` が偽装を狙って組まれているか。無害なら `None`。
///
/// `is_dir` が真のときは拡張子由来の 2 規則を見ない。フォルダーの `.` 以降は中身の種別を
/// 表さないため（拡張子別色分けが `is_dir` を除くのと同じ判断）。双方向制御文字だけは
/// フォルダーでも判定する——`重要な資料\u{202E}` のようなフォルダー名は、それだけで
/// 同じ階層の他の行の表示順まで壊す。
pub fn suspicion(name: &str, is_dir: bool) -> Option<SuspicionKind> {
    if name.chars().any(is_bidi_control) {
        return Some(SuspicionKind::BidiControl);
    }
    if is_dir {
        return None;
    }
    let (stem, ext) = split_extension(name)?;
    if trailing_whitespace(stem) >= MIN_PADDING {
        return Some(SuspicionKind::PaddedExtension);
    }
    // 判定は**必ず最終拡張子から**行う。外側は [`RISKY_FINAL_EXTENSIONS`] の 27 語を引くだけで
    // 済み、ここで外れれば内側のグループ引き（`FileTypeGroup::for_extension` は表全体＝約 90 語の
    // 線形走査）へ進まない。逆順にすると、ごく普通の `report.2026.pdf` でも表を丸ごと舐める
    // ことになる——`decorate` は可視行ごと・再描画ごとに走るので、その差がそのまま効く。
    if is_risky_final(ext)
        && let Some(inner) = inner_extension(stem)
        && group_of(inner).is_some()
        && !is_risky_final(inner)
    {
        return Some(SuspicionKind::DoubleExtension);
    }
    None
}

/// Unicode の Bidi_Control 特性を持つ文字か。
///
/// 表示順を変える力を持つのはこの 12 文字だけで、Unicode 側でも固定された集合（新しい
/// 双方向制御文字は追加されない）。「見えない文字すべて」へ広げないのは、結合文字や
/// ゼロ幅接合子まで拾うと日本語・絵文字を含む正当な名前が大量に警告色になるため。
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// 表示専用に、双方向制御文字を `<U+202E>` のような見える綴りへ置き換える（#1987）。
///
/// 制御文字を含まない名前——ほぼすべて——は借用のまま返るので、可視行ごと・再描画ごとに
/// 呼んでも確保は起きない。
///
/// # 「実名」へ流してはいけない
///
/// 戻り値は**画面へ出す文字列**であって名前ではない。インラインリネームの原本
/// （`state.inline.original`）・即時フィルターの照合対象・D&D の判定材料へ混ぜると、
/// F2 で開いた名前をそのまま確定した瞬間にファイルが `photo<U+202E>gnp.exe` という
/// 別名になる。#1372 が色分けだけで止めたのはこれが理由で、無害化は**描く直前**にだけ効かせる。
///
/// # なぜ省略名（`<RLO>`）ではないか
///
/// 12 文字の標準略号のうち `U+202C` は **`PDF`**（Pop Directional Formatting）で、
/// ファイル一覧に `photo<PDF>gnp.exe` と出す。拡張子の偽装を伝えるための表示が
/// 別の拡張子を騙る形になるため、綴りは符号位置へ統一する。
///
/// # なぜ除去ではないか
///
/// 落とすと表示名と実名が黙って食い違い、「見えているとおりの名前」を打ち込んだ利用者が
/// 存在しないファイルを探すことになる。埋まっているものは埋まっていると見せる。
pub fn display_safe(name: &str) -> Cow<'_, str> {
    if !name.chars().any(is_bidi_control) {
        return Cow::Borrowed(name);
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if is_bidi_control(c) {
            // `{:04X}` は U+10000 以上でも桁を切らない（最小幅の指定）。Bidi_Control は
            // すべて BMP だが、書式の性質としてここへ依存を作らない。
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// `name` を「最終拡張子より前」と「最終拡張子」へ割る。拡張子が無ければ `None`。
///
/// `.gitignore`（先頭のドット＝拡張子ではない）と `foo.`（空の拡張子）はどちらも `None`。
/// **先頭ドット・末尾ドットの扱いだけ**は [`std::path::Path::extension`] と同じ規約に
/// 揃えてある（色分けが使う
/// [`FileItem::extension_str`](crate::domain::file_system::FileItem::extension_str) が
/// `Path` 経由なので、そこだけは食い違わせない）。セパレーターの扱いは**意図的に違う**
/// ——モジュール冒頭のとおり、ここは名前を 1 つの文字列として扱う。
fn split_extension(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((stem, ext))
}

/// 最終拡張子を落とした残り `stem` から、**内側の**拡張子を取る。無ければ `None`。
///
/// [`split_extension`] と違い「先頭ドットは拡張子ではない」を**当てない**。`.gitignore` を
/// 拾わないための規約は最終拡張子にだけ意味があり、内側へ持ち込むと `.pdf.exe` が
/// 「内側が取れない」で無警告になる——先頭ドット付きの二重拡張子は正当な名前ではない。
fn inner_extension(stem: &str) -> Option<&str> {
    let (_, inner) = stem.rsplit_once('.')?;
    (!inner.is_empty()).then_some(inner)
}

/// `s` の末尾に連なる空白の文字数。
///
/// 半角スペースだけでなく Unicode の White_Space すべてを数える。詰め物に使えるのは
/// U+00A0（NBSP）や U+3000（全角空白）も同じで、半角に限ると同じ手口をそのまま素通しする。
fn trailing_whitespace(s: &str) -> usize {
    s.chars().rev().take_while(|c| c.is_whitespace()).count()
}

/// 拡張子を照合用に正規化する（前後の空白を落とし、ASCII 大文字を畳む）。
///
/// **空白を落とすのが要**。落とさないと `invoice.pdf .exe` の内側が `"pdf "` になって表に
/// 当たらず、`invoice.pdf.exe` に空白を 1 つ足すだけで二重拡張子の検出をすり抜ける
/// （空白 1〜3 個は [`MIN_PADDING`] にも届かないので、2 つの規則の隙間になる）。
/// 拡張子の周りの空白は**それ自体が偽装の一部**であって、無視してよい飾りではない。
///
/// 静的表は ASCII 小文字なので、大文字を含むときだけ確保する（`FileColorTable` と同じ、
/// 1 行ごとの確保を避ける引き方）。
fn normalized(ext: &str) -> Cow<'_, str> {
    let trimmed = ext.trim();
    if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        Cow::Borrowed(trimmed)
    }
}

/// 二重拡張子の外側に来たら危険な拡張子か（[`RISKY_FINAL_EXTENSIONS`]）。
fn is_risky_final(ext: &str) -> bool {
    RISKY_FINAL_EXTENSIONS.contains(&normalized(ext).as_ref())
}

/// 拡張子（ドットなし・大小任意）が属するグループ。表に無ければ `None`。
fn group_of(ext: &str) -> Option<FileTypeGroup> {
    FileTypeGroup::for_extension(&normalized(ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ファイルとして判定する（大半のケース）。
    fn file(name: &str) -> Option<SuspicionKind> {
        suspicion(name, false)
    }

    #[test]
    fn bidi_controls_are_flagged_everywhere() {
        // 12 文字すべてが単独で当たること。1 つでも漏らすと、その文字だけを使った偽装が
        // 素通りする。
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let name = format!("photo{c}gnp.exe");
            assert_eq!(
                file(&name),
                Some(SuspicionKind::BidiControl),
                "U+{:04X} が検出されない",
                c as u32
            );
        }
    }

    #[test]
    fn display_safe_opens_every_bidi_control() {
        // 検出（`suspicion`）と無害化（`display_safe`）が同じ 12 文字を見ていること。片方だけに
        // 語を足すと「警告色は付くのに反転したまま」「開かれるのに無警告」のどちらかになる。
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let name = format!("photo{c}gnp.exe");
            let safe = display_safe(&name);
            assert!(
                !safe.chars().any(is_bidi_control),
                "U+{:04X} が残っている",
                c as u32
            );
            assert!(
                safe.contains(&format!("<U+{:04X}>", c as u32)),
                "U+{:04X} の綴りが出ていない: {safe}",
                c as u32
            );
        }
    }

    #[test]
    fn display_safe_keeps_the_rest_of_the_name_in_place() {
        // 開くのは制御文字だけ。前後の文字と**実際の拡張子**がそのまま並んで見えることが
        // この機能の目的（実体 `photo\u{202E}gnp.exe` が `photoexe.png` に化けるのを止める）。
        assert_eq!(display_safe("photo\u{202E}gnp.exe"), "photo<U+202E>gnp.exe");
        assert_eq!(display_safe("資料\u{202E}"), "資料<U+202E>");
        // 1 つの名前に複数入っていても全部開く。
        assert_eq!(display_safe("\u{202B}a\u{202C}b"), "<U+202B>a<U+202C>b");
    }

    #[test]
    fn display_safe_does_not_allocate_for_ordinary_names() {
        // 可視行ごと・再描画ごとに呼ぶ（`item_list_view::display_name`）。ほぼすべての名前が
        // 通る枝で確保すると、そのまま `WM_PAINT` の代償になる。
        for name in ["報告書.pdf", "写真📷.jpg", "a\u{200B}b.txt", ""] {
            assert!(
                matches!(display_safe(name), Cow::Borrowed(_)),
                "{name} で確保している"
            );
        }
    }

    #[test]
    fn display_safe_does_not_spell_a_control_as_a_file_extension() {
        // Unicode の標準略号では U+202C が `PDF`（Pop Directional Formatting）で、一覧に
        // `photo<PDF>gnp.exe` と出る。拡張子の偽装を伝える表示が別の拡張子を騙るので、
        // 綴りは符号位置へ統一してある。
        let safe = display_safe("photo\u{202C}gnp.exe");
        assert!(!safe.contains("PDF"), "{safe} が拡張子らしい語を含む");
    }

    #[test]
    fn bidi_controls_are_flagged_on_directories_too() {
        // フォルダーは拡張子由来の規則から外すが、双方向制御文字だけは別（表示順そのものを
        // 壊すため）。`is_dir` の早期 return をこの規則より前に置くと落ちる。
        assert_eq!(
            suspicion("資料\u{202E}", true),
            Some(SuspicionKind::BidiControl)
        );
    }

    #[test]
    fn ordinary_names_are_not_bidi_flagged() {
        // 日本語・絵文字・結合文字は制御文字ではない。「見えない文字すべて」へ広げると
        // ここが落ちる。
        for name in [
            "報告書.pdf",
            "写真📷.jpg",
            "cafe\u{0301}.txt", // e + 結合アクセント
            "a\u{200B}b.txt",   // ZWSP（White_Space でも Bidi_Control でもない）
        ] {
            assert_eq!(file(name), None, "{name} を誤検出した");
        }
    }

    #[test]
    fn padding_before_the_extension_is_flagged() {
        assert_eq!(
            file("document.txt          .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
        // 実行系でなくても、詰め物そのものが偽装の意図を表す。
        assert_eq!(file("readme    .pdf"), Some(SuspicionKind::PaddedExtension));
        // 全角空白・NBSP でも同じ手口が成立する。
        assert_eq!(
            file("請求書\u{3000}\u{3000}\u{3000}\u{3000}.exe"),
            Some(SuspicionKind::PaddedExtension)
        );
        assert_eq!(
            file("invoice\u{00A0}\u{00A0}\u{00A0}\u{00A0}.exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }

    #[test]
    fn padding_below_the_threshold_is_not_flagged() {
        // 閾値ちょうど手前まではうっかり打ち得る名前として通す。`MIN_PADDING` を下げると
        // ここが落ちる。
        assert_eq!(file("my file .txt"), None);
        assert_eq!(file("my file   .txt"), None);
        assert_eq!(
            file("my file    .txt"),
            Some(SuspicionKind::PaddedExtension),
            "閾値ちょうどで当たらない"
        );
    }

    #[test]
    fn padding_without_an_extension_is_not_flagged() {
        // 拡張子が無ければ「拡張子を押し出す」偽装は成立しない。
        assert_eq!(file("spaces          "), None);
        assert_eq!(file("          "), None);
    }

    #[test]
    fn executable_hidden_behind_a_harmless_extension_is_flagged() {
        for name in [
            "invoice.pdf.exe",
            "photo.jpg.scr",
            "report.docx.bat",
            "backup.zip.vbs",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} が検出されない"
            );
        }
        // 大小は畳む。
        assert_eq!(
            file("INVOICE.PDF.EXE"),
            Some(SuspicionKind::DoubleExtension)
        );
    }

    #[test]
    fn risky_extensions_cover_every_executable_group_extension() {
        // 表を分けた代償として、`FileTypeGroup::Executable` に語を足したときに
        // セキュリティ規則が追随しない、という食い違いが起こり得る。ここが門になる。
        for ext in FileTypeGroup::Executable.extensions() {
            assert!(
                RISKY_FINAL_EXTENSIONS.contains(ext),
                "{ext} が RISKY_FINAL_EXTENSIONS に無い（Executable から漏れている）"
            );
        }
    }

    #[test]
    fn risky_extensions_are_lowercase_and_unique() {
        // 引く側は小文字へ畳んでから照合するので、表に大文字が混じるとその行だけ
        // 永久に一致しない（`FileTypeGroup` の同型テストと同じ狙い）。
        let mut seen = std::collections::HashSet::new();
        for ext in RISKY_FINAL_EXTENSIONS {
            assert!(
                !ext.is_empty() && !ext.starts_with('.') && ext.to_ascii_lowercase() == **ext,
                "{ext} は小文字・ドットなしでない"
            );
            assert!(seen.insert(*ext), "{ext} が重複している");
        }
    }

    #[test]
    fn shortcut_and_script_extensions_are_flagged() {
        // `FileTypeGroup::Executable` に無い（＝色分けでは実行ファイル扱いされない）が、
        // ダブルクリックで実行される拡張子。実際に最も多い手口がここに集まっている。
        for name in [
            "invoice.pdf.lnk",
            "invoice.pdf.js",
            "photo.jpg.hta",
            "report.docx.url",
            "backup.zip.jar",
            "notes.txt.reg",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} が検出されない"
            );
        }
    }

    #[test]
    fn clickonce_launch_extensions_are_flagged() {
        // ClickOnce は「ダブルクリックで実行される」のに拡張子が実行ファイルらしく見えない
        // 典型（PR#1986 レビュー P1）。`appref-ms` はハイフンを含むので、正規化や切り出しで
        // 落ちていないことも同時に見る。
        for name in [
            "invoice.pdf.application",
            "invoice.pdf.appref-ms",
            "photo.jpg.APPLICATION",
            "photo.jpg.Appref-MS",
            // 拡張子の前後に空白を挟む回避も塞がっていること。
            "invoice.pdf .appref-ms",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} が検出されない"
            );
        }
    }

    #[test]
    fn a_single_space_between_extensions_does_not_open_a_gap() {
        // 空白 1〜3 個は詰め物の閾値（4）に届かない。拡張子の周りの空白を落とさないと、
        // ここが 2 つの規則の隙間になり `invoice.pdf.exe` に空白を 1 つ足すだけで
        // 完全に無警告になる。
        for name in [
            "invoice.pdf .exe",
            "invoice.pdf  .exe",
            "invoice.pdf   .exe",
            "invoice.pdf\u{3000}.exe",
            "invoice.pdf\u{00A0}.exe",
            "invoice. pdf.exe",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} が検出されない（規則の隙間）"
            );
        }
        // 空白 4 個以上は詰め物のほうが先に当たる（どちらでも警告される）。
        assert_eq!(
            file("invoice.pdf    .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }

    #[test]
    fn a_leading_dot_does_not_hide_a_double_extension() {
        // 先頭ドットを「拡張子ではない」とみなす規約は最終拡張子にだけ意味がある。
        // 内側へ持ち込むと `.pdf.exe` が無警告になる（正当な名前ではない）。
        assert_eq!(file(".pdf.exe"), Some(SuspicionKind::DoubleExtension));
        assert_eq!(file(".jpg.scr"), Some(SuspicionKind::DoubleExtension));
    }

    #[test]
    fn double_extension_needs_a_known_inner_extension() {
        // 版番号やドット区切りの命名を実行ファイルに使うのは普通のことで、これを拾うと
        // 誤検出だらけになる。内側が**既知の拡張子**のときだけ「隠している」と読む。
        for name in ["setup.v1.exe", "python3.11.exe", "node.20.bat"] {
            assert_eq!(file(name), None, "{name} を誤検出した");
        }
    }

    #[test]
    fn double_extension_needs_an_executable_outer_extension() {
        // 最終拡張子が実行系でなければ、二重拡張子そのものは危険ではない。
        for name in ["data.tar.gz", "archive.zip.001", "report.pdf", "photo.jpg"] {
            assert_eq!(file(name), None, "{name} を誤検出した");
        }
    }

    #[test]
    fn executable_hiding_an_executable_is_not_flagged() {
        // 内側も実行系なら「無害に見せかける」構図になっていない。
        assert_eq!(file("installer.msi.exe"), None);
    }

    #[test]
    fn directories_skip_extension_rules() {
        // フォルダーの `.` 以降は中身の種別を表さない（拡張子別色分けと同じ判断）。
        assert_eq!(suspicion("invoice.pdf.exe", true), None);
        assert_eq!(suspicion("backup.txt          .exe", true), None);
    }

    #[test]
    fn dotfiles_and_trailing_dots_have_no_extension() {
        // `Path::extension` と同じ規約。ここがずれると、色分けが見る拡張子と
        // 警告が見る拡張子が食い違う。
        assert_eq!(file(".gitignore"), None);
        assert_eq!(file("foo."), None);
        assert_eq!(file("."), None);
        assert_eq!(file(""), None);
    }

    #[test]
    fn separators_in_the_name_are_not_treated_as_a_path() {
        // フラット ID の FS では名前にセパレーター相当の文字が入り得る。`Path` へ通すと
        // `a/b` の `a/` が親として捨てられ、`b.pdf.exe` として見えなくなる……のではなく、
        // 逆に「拡張子より前」が変わって規則の当たり方が静かに変わる。ここは名前を
        // 1 つの文字列として扱う。
        assert_eq!(
            file("2026/01\\invoice.pdf.exe"),
            Some(SuspicionKind::DoubleExtension)
        );
    }

    #[test]
    fn the_strongest_deception_wins() {
        // 3 つ全部に当たる名前。返るのは定義順の先頭（`BidiControl`）。
        assert_eq!(
            file("photo\u{202E}gnp.pdf          .exe"),
            Some(SuspicionKind::BidiControl)
        );
        // 双方向制御文字を抜くと、次に強い `PaddedExtension`。
        assert_eq!(
            file("photognp.pdf          .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }
}
