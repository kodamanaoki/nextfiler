//! パスの同一性（#1502 / PR#1631 レビュー）。
//!
//! 「この 2 つのパスは同じファイルを指すか」を、**ファイルシステムへ触らずに**判定する。
//! Windows のパスは大文字小文字を区別しないため、綴りが違うだけの 2 つの表記
//! （`C:\Ärchiv\a.zip` と `C:\ärchiv\a.zip`）は同じファイルを指す。
//!
//! # 判定は `CompareStringOrdinal(.., TRUE)` に委ねる
//!
//! ファイル名は言語的な文字列ではないので、比較は**序数（ordinal）**でなければならない。
//! Microsoft はまさにこの用途に `CompareStringOrdinal` の大文字小文字非区別モードを挙げている
//! （[Handling Sorting in Your Applications]）。`CharUpperBuffW` で大文字へ畳んだ列を突き合わせる
//! 実装でも**測った範囲では同じ答えになった**が、それは実測であって保証ではない——「大文字へ
//! 変換する API」と「ファイル名の同一性」は別の約束なので、後者を名乗る API を使う。
//!
//! [Handling Sorting in Your Applications]:
//!     https://learn.microsoft.com/en-us/windows/win32/intl/handling-sorting-in-your-applications
//!
//! # `String` を経由しない（#1563 の契約）
//!
//! Windows のファイル名は UTF-16 コードユニット列であって、**妥当な UTF-16 である必要が無い**。
//! `to_string_lossy()` を挟むと未対サロゲートがすべて `U+FFFD` へ潰れ、**別々のファイルが同じ
//! ものに見える**。ここは `encode_wide()` のまま扱う（`local_filesystem/tests.rs` の #1563 契約が、
//! そういう名前が現に一覧から流れてくることを固定している）。`CompareStringOrdinal` は長さを
//! 明示して渡せば未対サロゲートもコードユニットとして区別する。
//!
//! # ファイルシステムへ触らない
//!
//! `GetLongPathNameW` / `canonicalize` で実体の表記へ寄せれば 8.3 短縮名やジャンクション越しの
//! 別名まで畳めるが、**到達不能なパス 1 件で数十秒ブロックする**（#1192 / #1198。NAS 実測で
//! 最悪 47 秒）。この判定は書庫を列挙するたびに引かれるため、I/O を持ち込まない。
//! 畳めるのは**同じ綴りの大文字小文字違い**まで、というのが明示的な線引きである。

use std::path::Path;

/// パスの UTF-16 コードユニット列。**変換も畳み込みもしない**（#1563）。
///
/// 保存しておいて後から [`same_wide`] で突き合わせるために使う。
pub fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}

/// 2 つの UTF-16 列が同じファイル名を指すか（序数・大文字小文字非区別）。
pub fn same_wide(left: &[u16], right: &[u16]) -> bool {
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    // 長さを明示して渡す（`-1` の null 終端任せにしない）。パスに `\0` は現れないが、
    // 明示のほうが「コードユニット列をそのまま比べる」という意図に忠実で、未対サロゲートを
    // 含む列でも取り違えない。
    // SAFETY: どちらも有効なスライスで、長さはその実長。
    let result = unsafe { CompareStringOrdinal(left, right, true) };
    result == CSTR_EQUAL
}

/// 2 つのパスが同じファイルを指すか。
pub fn same_path(left: &Path, right: &Path) -> bool {
    same_wide(&wide(left), &wide(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    /// 未対サロゲート `lead` を含むパス。`lead` を変えると、`String` を経由する実装では
    /// **同じ `U+FFFD` へ潰れて区別できなくなる**別々のパスになる（#1563 の
    /// `lone_surrogate_name_with` と同じ材料）。
    fn lone_surrogate_path(lead: u16) -> PathBuf {
        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(OsString::from_wide(&wide))
    }

    /// ASCII の大文字小文字は畳む（ドライブ文字・拡張子の綴り揺れ）。
    #[test]
    fn ascii_case_is_folded() {
        assert!(same_path(
            Path::new(r"C:\Temp\Sample.ZIP"),
            Path::new(r"c:\temp\sample.zip")
        ));
    }

    /// **非 ASCII の大文字小文字も畳む。** Windows は `C:\Ärchiv\a.zip` と `C:\ärchiv\a.zip` を
    /// 同じファイルとして開くので、同一性もそれに合わせる（PR#1631 の再レビュー指摘）。
    #[test]
    fn non_ascii_case_is_folded() {
        assert!(same_path(
            Path::new(r"C:\Ärchiv\a.zip"),
            Path::new(r"C:\ärchiv\a.zip")
        ));
        assert!(same_path(
            Path::new(r"C:\Привет\a.zip"),
            Path::new(r"C:\привет\a.zip")
        ));
        assert!(same_path(
            Path::new(r"C:\Ǳ\a.zip"),
            Path::new(r"C:\ǳ\a.zip")
        ));
    }

    /// **大文字小文字の対応がある文字すべてが同一視されるわけではない。**
    ///
    /// ここに挙げた組は、この開発機で **NTFS が別のファイルとして扱う**ことを実測して選んで
    /// いる（同名で作ったファイルへ他方の綴りで到達できない）。`CompareStringOrdinal` の
    /// 答えも実測と一致していた。「非 ASCII も畳めている」と一般化しないための境界で、
    /// **ここが変わったら同一性の土台が変わった合図**になる。
    ///
    /// - `σίσυφος` / `ΣΊΣΥΦΟΣ`: 語末シグマ `ς`(U+03C2) は `Σ` と同一視されない
    /// - `straße` / `STRASSE`: `ß` は `SS` へ展開されない（1 対 1 の対応のみ）
    /// - `ﬁle` / `FILE`: 合字 `ﬁ`(U+FB01) は分解されない
    /// - `ı` / `I`: トルコ語の点無し i は `I` と同一視されない
    #[test]
    fn identity_is_not_full_unicode_case_mapping() {
        for (left, right) in [
            (r"C:\σίσυφος\a.zip", r"C:\ΣΊΣΥΦΟΣ\a.zip"),
            (r"C:\straße\a.zip", r"C:\STRASSE\a.zip"),
            (r"C:\ﬁle\a.zip", r"C:\FILE\a.zip"),
            (r"C:\ı\a.zip", r"C:\I\a.zip"),
        ] {
            assert!(
                !same_path(Path::new(left), Path::new(right)),
                "{left} と {right} が同一視された。NTFS の実測と食い違うので同一性の土台を見直すこと"
            );
        }
    }

    /// **未対サロゲートは潰さない。** 該当コードユニットだけが違う 2 つのパスは別物のまま。
    #[test]
    fn lone_surrogates_survive_and_stay_distinct() {
        let a = lone_surrogate_path(0xD800);
        let b = lone_surrogate_path(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "前提: lossy 変換では区別できない 2 つのパス"
        );

        assert!(!same_path(&a, &b));
        assert!(same_path(&a, &a));
        // コードユニットが保存されている（U+FFFD へ化けていない）。
        assert!(wide(&a).contains(&0xD800));
        assert!(wide(&b).contains(&0xD801));
    }

    /// 別々のパスは別々。空パス同士は同じ（長さ 0 でも落ちない）。
    #[test]
    fn different_paths_are_not_equal() {
        assert!(!same_path(Path::new(r"C:\a.zip"), Path::new(r"C:\b.zip")));
        assert!(!same_path(Path::new(r"C:\a.zip"), Path::new(r"C:\a.zi")));
        assert!(same_path(Path::new(""), Path::new("")));
        assert_eq!(wide(Path::new("")), Vec::<u16>::new());
    }
}
