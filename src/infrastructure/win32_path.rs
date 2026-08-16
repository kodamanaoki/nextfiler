//! Win32 へパスを渡すときの UTF-16 変換（#1198 / #1327）。
//!
//! # ここが唯一の作り方
//!
//! ローカルのパスを Win32 のファイル API へ渡すときは [`file_api_wide`]（列挙パターンなら
//! [`file_api_enum_pattern`]）だけを使う。`to_wide(path.as_os_str())` を直接渡すと、その
//! 呼び出しは `MAX_PATH`(260) を超えたパスで黙って失敗する。**変換を 2 通り持つと、片方だけ
//! 直しても検査が緑になる**ため入口を 1 つにしてある。
//!
//! # API 系統で扱いが正反対（#1327 の実測）
//!
//! 300 文字の実在ディレクトリに対し、`longPathAware` マニフェストの有無を変えた 2 本の
//! プローブで測った結果:
//!
//! | API | manifest 無し・通常形式 | manifest 無し・`\\?\` | manifest 有り・通常形式 |
//! | --- | --- | --- | --- |
//! | `GetFileAttributesW` | ERR(3) | **OK** | OK |
//! | `FindFirstFileW` | ERR(3) | **OK** | OK |
//! | `CreateFileW` | ERR(3) | **OK** | OK |
//! | `GetLongPathNameW` | ERR(3) | OK（`\\?\` 付きで返る） | OK |
//! | `SHCreateItemFromParsingName` | OK | **ERR(0x80070057)** | OK |
//!
//! つまり:
//!
//! - **ファイル API（kernel32）**: `\\?\` を付ければマニフェストもレジストリも要らずに通る。
//!   ここが [`file_api_wide`] の担当。
//! - **シェル API**（`SHCreateItemFromParsingName` / `SHParseDisplayName` / `ShellExecuteW`）:
//!   `\\?\` は **長さに関係なく `E_INVALIDARG`**。短いパスでも壊れるので**絶対に渡さない**。
//!   通常形式なら長パスでも解決できる。この境界は `shell_api_rejects_verbatim_paths` で実測ごと
//!   固定してある。
//!
//! # マニフェストが効かない機械で壊れるのは「作成」だけ（#1705 の実測）
//!
//! `longPathAware` 宣言と上記レジストリの**論理積**が偽のとき（レジストリの既定は 0）、
//! 上表の「manifest 無し・通常形式」の列がそのまま起きる。ただしシェル側で実際に壊れるのは
//! `IFileOperation::NewItem`（フォルダーの新規作成）**だけ**で、リネーム・削除・コピー / 移動・
//! プロパティ・アイコン・サムネイル・同期状態はいずれも 260 超で通った。
//!
//! **8.3 短縮名への退避で説明してはいけない。** 短い名前を深く重ねて 8.3 短縮形が 314 文字に
//! なる（＝退避しても 260 を超える）木でも通り、`SIGDN_FILESYSPATH` は長形のまま返った。
//! これは実測であって契約ではないので、「長パス対応済み」とは書かない。詳細と、非シェル経路へ
//! 落とさないと決めた理由は `docs/dev/specs/filesystem/path_handling.md` §4.7。
//!
//! # verbatim を外へ漏らさない
//!
//! 変換した形は Win32 の呼び出し口の中で閉じる。`GetLongPathNameW` のように**パスを返す**
//! API は `\\?\` 付きのまま返してくるので、[`strip_verbatim_prefix`] で戻す。漏らすと
//! アプリの持つパスの形が経路ごとに変わり、パス同士の突き合わせ（`transfer::match_key` と
//! シェル捕捉側の `SIGDN_FILESYSPATH`）が一致しなくなる。

use std::path::Path;

/// パス区切り `\` の UTF-16 コードユニット。
const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
/// `\\?\`
const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];
/// `UNC\`
const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, BACKSLASH];

/// verbatim 化すると**意味が変わる**パスか（#1198・PR#1204 レビュー指摘）。
///
/// `\\?\` を付けると OS はパスを一切正規化しなくなる。通常名前空間が黙って行っている解決に
/// 依存したパスをそのまま verbatim 化すると、**別のものを照会して健在なフォルダーを消えたことに
/// してしまう**。実機で確かめた差は次のとおり（`foo\bar` だけが実在する状態での
/// `GetFileAttributesW`）:
///
/// | パス | 通常 | verbatim | `Path::exists()` |
/// | --- | --- | --- | --- |
/// | `foo.\bar`（中間の末尾ピリオド） | OK | err=3 | true |
/// | `foo \bar`（中間の末尾スペース） | err=3 | err=3 | false |
/// | `foo\bar.`（末尾ピリオド） | OK | err=2 | true |
/// | `foo\bar `（末尾スペース） | OK | err=2 | true |
/// | `foo\.\bar` | OK | err=3 | true |
///
/// 通常名前空間の結果を維持するため、**セグメントが `.` / `..` そのもの**か、**末尾がピリオド
/// またはスペース**なら変換しない。変換しなくても短いパスは通常どおり照会できる（失うのは
/// `MAX_PATH` 超での長パス対応だけで、この種の名前と長パスが同時に来ることは実質無い）。
///
/// この「変換しない」判断は**異常名（末尾ピリオド / スペース）の救済とは正面から衝突する**。
/// 救済するなら通常名前空間の解決を捨てる決定が要るので、別の Issue で扱う。
///
/// 判定に [`std::path::Path::components`] は**使えない**。途中の `.` は正規化されて列挙されない
/// ため（`C:\foo\.\bar` は `foo`, `bar` の 2 つになる）ガードを素通りする。生の UTF-16 コード単位を
/// 見るので、サロゲートを壊すこともない（区切りも `.` もスペースも ASCII なので、サロゲートの
/// 下位単位と取り違える余地が無い）。
fn relies_on_win32_normalization(units: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    units.split(|&u| u == BACKSLASH || u == SLASH).any(|seg| {
        seg == [DOT] || seg == [DOT, DOT] || matches!(seg.last(), Some(&DOT) | Some(&SPACE))
    })
}

/// パスを Win32 の**ファイル API** へ渡す UTF-16（NUL 終端）へ変換する。可能なら
/// **extended-length 形式**（`\\?\C:\…` / `\\?\UNC\server\share\…`）にする。
///
/// シェル API へは渡さないこと（モジュール冒頭を参照。`\\?\` は短いパスでも `E_INVALIDARG`）。
///
/// # 変換しない場合
///
/// verbatim パスは OS 側で正規化されない（`.` / `..` が解決されず、`/` も区切りとして扱われない）。
/// 変換すると意味が変わってしまうものはそのまま渡す:
///
/// - 相対パス（アーカイブ内部パス等）— 起点が無いので verbatim 化できない
/// - 既に `\\?\` / `\\.\` で始まるもの — 二重に付けない
/// - 通常名前空間の正規化に依存するもの（[`relies_on_win32_normalization`]）
///
/// # 組み立ては UTF-16 コード単位のまま行う
///
/// 途中で `to_string_lossy()` を挟むと、Windows で有効な**未対のサロゲート**を含むフォルダー名が
/// U+FFFD へ置換され、**存在しない別のパス**を Win32 へ渡すことになる（#1563）。接頭辞の付加も
/// `/`→`\` の置換も ASCII のコード単位だけを触るので、サロゲートに触れずに済む。
pub fn file_api_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    fn terminated(mut units: Vec<u16>) -> Vec<u16> {
        units.push(0);
        units
    }

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();

    if !path.is_absolute() {
        return terminated(units);
    }
    // 通常名前空間の正規化に依存するパスは verbatim 化すると別のものを指す。
    if relies_on_win32_normalization(&units) {
        return terminated(units);
    }

    // verbatim パスは `/` を区切りとして扱わないので `\` へ揃える。変換する場合にだけ行う
    // （既に verbatim なパスの `/` は名前の一部かもしれず、触ると別物になる）。
    let normalized = || -> Vec<u16> {
        units
            .iter()
            .map(|&u| if u == SLASH { BACKSLASH } else { u })
            .collect()
    };

    match path.components().next() {
        // `C:\foo` → `\\?\C:\foo`
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => {
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&normalized());
            terminated(out)
        }
        // `\\server\share\foo` → `\\?\UNC\server\share\foo`（先頭の `\\` を落として `UNC\` を挟む）
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(_, _)) => {
            let body = normalized();
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&UNC);
            // `Prefix::UNC` は先頭が区切り 2 つであることを保証する。
            out.extend_from_slice(&body[2..]);
            terminated(out)
        }
        // 既に verbatim（`VerbatimDisk` / `VerbatimUNC` / `Verbatim`）・デバイス名などはそのまま。
        _ => terminated(units),
    }
}

/// ディレクトリの列挙パターン `<dir>\*`（NUL 終端）を組む。
///
/// [`file_api_wide`] を通すので長パスでも `FindFirstFileW` が通る。パターンを別途
/// `encode_wide()` から組み直すと、そこだけ変換が抜けて**長いフォルダーの一覧だけが空になる**。
pub fn file_api_enum_pattern(dir: &Path) -> Vec<u16> {
    let mut units = file_api_wide(dir);
    // 末尾の NUL を外してから区切りとワイルドカードを足す。
    units.pop();
    if units.last() != Some(&BACKSLASH) {
        units.push(BACKSLASH);
    }
    units.push(u16::from(b'*'));
    units.push(0);
    units
}

/// Win32 が返したパスから `\\?\` を剥がしてアプリが持つ形へ戻す。
///
/// `GetLongPathNameW` に verbatim を渡すと **verbatim のまま**返ってくる（実測: 300 文字の
/// ディレクトリで戻り値 304 文字）。そのまま使うとアプリの持つパスの形が経路ごとに変わる。
///
/// `\\?\UNC\server\share` は `\\server\share` へ戻す（`UNC\` を落として区切りを 2 つに戻す）。
/// verbatim でないものはそのまま返す。
pub fn strip_verbatim_prefix(units: &[u16]) -> Vec<u16> {
    if !units.starts_with(&VERBATIM) {
        return units.to_vec();
    }
    let rest = &units[VERBATIM.len()..];
    if rest.starts_with(&UNC) {
        // `UNC\server\…` の `UNC` だけを落とす。残りは `\server\…` なので `\` を 1 つ足すと
        // `\\server\…` になる。
        let mut out = vec![BACKSLASH];
        out.extend_from_slice(&rest[UNC.len() - 1..]);
        return out;
    }
    rest.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NUL 終端を外して文字列で見る。
    fn text(p: &str) -> String {
        let w = file_api_wide(Path::new(p));
        assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn file_api_wide_converts_only_what_it_may() {
        // ドライブ / UNC は extended-length 形式へ。
        assert_eq!(text(r"C:\foo\bar"), r"\\?\C:\foo\bar");
        assert_eq!(text(r"\\server\share\foo"), r"\\?\UNC\server\share\foo");
        // 区切りは `\` へ揃える（verbatim パスは `/` を区切りとして扱わない）。
        assert_eq!(text("C:/foo/bar"), r"\\?\C:\foo\bar");
        // 二重付与しない。
        assert_eq!(text(r"\\?\C:\foo"), r"\\?\C:\foo");
        // `.` / `..` は verbatim では解決されないので触らない。**途中の `.` も**（`components()` は
        // これを正規化して落とすため、そちらで判定すると素通りしてしまう）。
        assert_eq!(text(r"C:\foo\..\bar"), r"C:\foo\..\bar");
        assert_eq!(text(r"C:\foo\.\bar"), r"C:\foo\.\bar");
        assert_eq!(text(r"C:/foo/./bar"), r"C:/foo/./bar");
        assert_eq!(text(r"\\server\share\.\foo"), r"\\server\share\.\foo");
        assert_eq!(text(r"C:\foo\bar\.."), r"C:\foo\bar\..");
        // **セグメント末尾のピリオド / スペースも通常名前空間で落とされる**ので変換しない。
        // verbatim 化すると `foo.` を文字どおり探して、実在する `foo` を取り逃がす。
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(text("C:\\foo \\bar"), "C:\\foo \\bar");
        // 名前の**途中**のピリオド／スペースは正規化されないので変換してよい。
        assert_eq!(text(r"C:\a.b\..c\d..e"), r"\\?\C:\a.b\..c\d..e");
        assert_eq!(text("C:\\a b\\c d"), "\\\\?\\C:\\a b\\c d");
        // 相対パス（アーカイブ内部パス等）は起点が無いので変換できない。
        assert_eq!(text(r"docs\readme.txt"), r"docs\readme.txt");
    }

    /// `MAX_PATH` 超のパスは**必ず** verbatim 化される。
    ///
    /// この検査だけは実ファイルシステムにも `longPathAware` にも依存しない。開発機は
    /// `LongPathsEnabled=1` なので、マニフェスト宣言を入れた後は FS を触る検査が
    /// **変換が無くても緑になる**（#1327）。環境に肩代わりさせない門番をここに置く。
    #[test]
    fn paths_longer_than_max_path_are_always_converted() {
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(long.len() > 260, "前提: MAX_PATH 超");
        assert!(
            text(&long).starts_with(r"\\?\C:\"),
            "MAX_PATH 超は verbatim 化する"
        );

        let unc = format!(r"\\server\share\{}", "s".repeat(300));
        assert!(text(&unc).starts_with(r"\\?\UNC\server\share\"));
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）を欠落させないこと（#1563）。
    ///
    /// 組み立ての途中で `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、**存在しない
    /// 別のパス**を Win32 へ渡す＝健在なフォルダーが消えたことになる。
    #[test]
    fn file_api_wide_keeps_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\sub`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x005C, 0x0073, 0x0075, 0x0062,
        ];
        let dir = OsString::from_wide(&raw);
        let got = file_api_wide(Path::new(&dir));

        let mut expected: Vec<u16> = r"\\?\".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.push(0);
        assert_eq!(got, expected);
        assert!(!got.contains(&0xFFFD), "置換文字が混ざってはいけない");
    }

    #[test]
    fn enum_pattern_appends_the_wildcard_to_the_converted_path() {
        fn pattern(p: &str) -> String {
            let w = file_api_enum_pattern(Path::new(p));
            assert_eq!(w.last(), Some(&0), "NUL 終端されていること");
            String::from_utf16_lossy(&w[..w.len() - 1])
        }
        assert_eq!(pattern(r"C:\foo"), r"\\?\C:\foo\*");
        // 既に区切りで終わっているなら足さない（`C:\` のルート）。
        assert_eq!(pattern(r"C:\"), r"\\?\C:\*");
        assert_eq!(pattern(r"\\server\share"), r"\\?\UNC\server\share\*");
        // 変換されないパスにもワイルドカードは付く（変換の有無と独立）。
        assert_eq!(pattern(r"C:\foo\.\bar"), r"C:\foo\.\bar\*");
        // 長パスは変換されたうえでパターンになる。
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(pattern(&long).starts_with(r"\\?\C:\"));
        assert!(pattern(&long).ends_with(r"\*"));
    }

    #[test]
    fn strip_verbatim_prefix_restores_the_ordinary_form() {
        fn strip(p: &str) -> String {
            let units: Vec<u16> = p.encode_utf16().collect();
            String::from_utf16_lossy(&strip_verbatim_prefix(&units))
        }
        assert_eq!(strip(r"\\?\C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\?\UNC\server\share\foo"), r"\\server\share\foo");
        // verbatim でないものは触らない。
        assert_eq!(strip(r"C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\server\share\foo"), r"\\server\share\foo");
        assert_eq!(strip(""), "");
    }

    /// 変換 → 剥がしで元へ戻ること（漏らさない側の往復）。
    #[test]
    fn conversion_round_trips_back_to_the_input() {
        for p in [
            r"C:\foo\bar",
            r"\\server\share\foo",
            r"C:\foo\.\bar",
            r"C:\foo\bar.",
        ] {
            let mut wide = file_api_wide(Path::new(p));
            wide.pop(); // NUL
            let back = String::from_utf16_lossy(&strip_verbatim_prefix(&wide));
            assert_eq!(back, p, "{p} は往復で元へ戻る");
        }
    }
}
