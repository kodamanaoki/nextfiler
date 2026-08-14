//! パスの同一性キー（#1502 / PR#1631 レビュー）。
//!
//! 「この 2 つのパスは同じファイルを指すか」を、**ファイルシステムへ触らずに**判定するための
//! 正規化。Windows のパスは大文字小文字を区別しないため、綴りが違うだけの 2 つの表記
//! （`C:\Ärchiv\a.zip` と `C:\ärchiv\a.zip`）は同じファイルを指す。
//!
//! # `String` を経由しない（#1563 の契約）
//!
//! Windows のファイル名は UTF-16 コードユニット列であって、**妥当な UTF-16 である必要が無い**。
//! `to_string_lossy()` を挟むと未対サロゲートがすべて `U+FFFD` へ潰れ、**別々のファイルが同じ
//! キーになる**。ここは `encode_wide()` のまま扱い、そのコードユニットを保存する
//! （`local_filesystem/tests.rs` の #1563 契約が、そういう名前が現に一覧から流れてくることを
//! 固定している）。
//!
//! # ファイルシステムへ触らない
//!
//! `GetLongPathNameW` / `canonicalize` で実体の表記へ寄せれば 8.3 短縮名やジャンクション越しの
//! 別名まで畳めるが、**到達不能なパス 1 件で数十秒ブロックする**（#1192 / #1198。NAS 実測で
//! 最悪 47 秒）。この正規化は書庫を列挙するたびに引かれるため、I/O を持ち込まない。
//! 畳めるのは**同じ綴りの大文字小文字違い**まで、というのが明示的な線引きである。

use std::path::Path;

/// パスを大文字へ畳んだ UTF-16 コードユニット列（同一性キー）。
///
/// 畳み込みは [`CharUpperBuffW`] に委ねる——ASCII だけを自前で畳むと、Windows が同じファイルと
/// 見なす非 ASCII の大文字小文字違い（`Ä` / `ä`）が別のキーになる。この API は **WCHAR 単位**で
/// 変換するので、未対サロゲートにも妥当なサロゲート対にも大文字小文字の対応が無く、そのまま
/// 通る（NTFS の大文字化テーブルも 16 ビット単位で同じ性質を持つ）。
///
/// [`CharUpperBuffW`]: windows::Win32::UI::WindowsAndMessaging::CharUpperBuffW
pub fn case_folded_key(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::WindowsAndMessaging::CharUpperBuffW;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !wide.is_empty() {
        // SAFETY: 長さぶんの有効なバッファを渡している。変換は in-place で、
        // コードユニット数は変わらない（`CharUpperBuffW` の契約）。
        unsafe {
            CharUpperBuffW(&mut wide);
        }
    }
    wide
}

/// 2 つのパスが同じファイルを指すか（[`case_folded_key`] の等値）。
pub fn same_path(left: &Path, right: &Path) -> bool {
    case_folded_key(left) == case_folded_key(right)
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
    /// 同じファイルとして開くので、同一性もそれに合わせる。ASCII だけ自前で畳む実装はここで
    /// 落ちる（PR#1631 の再レビュー指摘）。
    ///
    /// 材料は実測で選んでいる（ラテン拡張・キリル・トルコ語のセディーユ）。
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
            Path::new(r"C:\Ölçü\a.zip"),
            Path::new(r"C:\ölçü\a.zip")
        ));
    }

    /// 畳み込みは `CharUpperBuffW` の実際の挙動そのもので、**Unicode の大文字小文字の全対応では
    /// ない**。実測（2026-08-14）でギリシャ語の語末シグマ `ς`(U+03C2) は `Σ` へ畳まれなかった。
    ///
    /// 「非 ASCII も畳めている」と一般化しないための境界。ここに該当すると**同じ書庫の別表記が
    /// 別のキーになる**が、起きるのは上書きが引けず既定へ落ちる向きだけで、別の書庫へ漏れる
    /// 向きではない。畳める範囲が変わったら気づけるように固定しておく。
    #[test]
    fn folding_is_not_full_unicode_case_mapping() {
        assert!(
            !same_path(
                Path::new(r"C:\σίσυφος\a.zip"),
                Path::new(r"C:\ΣΊΣΥΦΟΣ\a.zip")
            ),
            "語末シグマが畳まれるようになったら、この境界の記述を見直すこと"
        );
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
        assert!(case_folded_key(&a).contains(&0xD800));
        assert!(case_folded_key(&b).contains(&0xD801));
    }

    /// 別々のパスは別々のキー。空パスでも落ちない。
    #[test]
    fn different_paths_have_different_keys() {
        assert!(!same_path(Path::new(r"C:\a.zip"), Path::new(r"C:\b.zip")));
        assert_eq!(case_folded_key(Path::new("")), Vec::<u16>::new());
    }
}
