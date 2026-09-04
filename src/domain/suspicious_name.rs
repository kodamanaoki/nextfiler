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
//! | [`DoubleExtension`](SuspicionKind::DoubleExtension) | `invoice.pdf.exe` | `setup.v1.exe` / `data.tar.gz` |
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
    // 判定は**必ず最終拡張子から**行う。実行系は 12 語しかなく、ここで外れれば
    // 内側のグループ引き（`FileTypeGroup::for_extension` は表全体の線形走査）へ進まない。
    // 逆順にすると、ごく普通の `report.2026.pdf` でも表を丸ごと舐めることになる。
    if group_of(ext) == Some(FileTypeGroup::Executable)
        && let Some((_, inner)) = split_extension(stem)
        && matches!(group_of(inner), Some(g) if g != FileTypeGroup::Executable)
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

/// `name` を「最終拡張子より前」と「最終拡張子」へ割る。拡張子が無ければ `None`。
///
/// `.gitignore`（先頭のドット＝拡張子ではない）と `foo.`（空の拡張子）はどちらも `None`。
/// これは [`std::path::Path::extension`] と同じ規約で、色分けが使う
/// [`FileItem::extension_str`](crate::domain::file_system::FileItem::extension_str) と
/// 食い違わないようにしてある。
fn split_extension(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((stem, ext))
}

/// `s` の末尾に連なる空白の文字数。
///
/// 半角スペースだけでなく Unicode の White_Space すべてを数える。詰め物に使えるのは
/// U+00A0（NBSP）や U+3000（全角空白）も同じで、半角に限ると同じ手口をそのまま素通しする。
fn trailing_whitespace(s: &str) -> usize {
    s.chars().rev().take_while(|c| c.is_whitespace()).count()
}

/// 拡張子（ドットなし・大小任意）が属するグループ。表に無ければ `None`。
///
/// 静的表は ASCII 小文字なので、まずそのまま引き、大文字を含むときだけ小文字化する
/// （`FileColorTable::color_for_extension` と同じ、1 行ごとの確保を避ける引き方）。
fn group_of(ext: &str) -> Option<FileTypeGroup> {
    let key: Cow<'_, str> = if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(ext.to_ascii_lowercase())
    } else {
        Cow::Borrowed(ext)
    };
    FileTypeGroup::for_extension(&key)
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
