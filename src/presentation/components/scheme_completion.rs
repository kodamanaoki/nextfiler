//! パス編集でのリモートスキームの入力補助（#1493）の純粋な規則。
//!
//! 空欄やスキーム名の打ちかけ（`s` / `sftp:`）に、手で打てる接続型スキーム（`sftp://` 等）を
//! 説明付きで並べる。候補の出どころは [`REMOTE_SCHEMES`]——パーサーが `VirtualPath` を
//! 組むときに引くのと同じ表なので、スキームを足せば候補にも自動で並ぶ。
//!
//! COMBOBOX の行は矢印で選ぶとそのまま EDIT へ写るので、行の文字列（[`row_label`]）と確定で
//! 差し込む文字列（[`accept_text`]）を分けて持つ。確定するまで EDIT に説明が混ざるのは
//! コマンドモード（#1355）と同じ。

use crate::domain::virtual_path::{REMOTE_SCHEMES, RemoteFamily, RemoteScheme};
use crate::fl;

/// 入力 `text` に合うスキームを表の順に返す。補助の対象でない入力なら空。
///
/// 対象は、前後の空白を除いて**空**か、`英字 英数字* (":" "/"?)?` の形のときだけ。
///
/// - 空 … 全部。
/// - `s` … 名前の前方一致（大文字小文字は区別しない）。
/// - `s3:` / `s3:/` … `:` まで打ったら名前の**完全一致**だけ。`d:` がドライブレターを打つ
///   途中なのか `davs:` の打ち間違いなのかを候補で迷わせない。
///
/// `sftp://` まで打てば対象外（以後はサブフォルダー補完の領分）。`C:\`・`/名前`・`~` も
/// 形が合わないので出さない。
pub fn scheme_candidates(text: &str) -> Vec<&'static RemoteScheme> {
    let text = text.trim();
    let (name, exact) = match text.find(':') {
        Some(colon) => {
            let tail = &text[colon + 1..];
            if !(tail.is_empty() || tail == "/") {
                return Vec::new();
            }
            (&text[..colon], true)
        }
        None => (text, false),
    };
    let mut chars = name.chars();
    let well_formed = match chars.next() {
        None => !exact,
        Some(first) => first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric()),
    };
    if !well_formed {
        return Vec::new();
    }
    let needle = name.to_ascii_lowercase();
    REMOTE_SCHEMES
        .iter()
        .filter(|s| {
            if exact {
                s.name == needle
            } else {
                s.name.starts_with(&needle)
            }
        })
        .collect()
}

/// ドロップダウンに出す 1 行（`sftp://  —  説明`）。区切りはコマンドモードの行（#1355）に揃える。
pub fn row_label(scheme: &RemoteScheme) -> String {
    format!("{}  —  {}", accept_text(scheme), description(scheme))
}

/// 候補を確定したときに EDIT へ書く文字列（`sftp://`）。続けてホスト名を打つ。
pub fn accept_text(scheme: &RemoteScheme) -> String {
    format!("{}://", scheme.name)
}

/// EDIT の文字列 `text` がスキームの行（[`row_label`]）そのものなら、確定で書く文字列を返す。
///
/// 矢印で選んだ行は EDIT へ写ったまま残る（`Esc` で候補を閉じても COMBOBOX は EDIT を戻さない）。
/// 写った `sftp://  —  説明` は開ける場所ではないので、`Enter` はドロップダウンの開閉や控えに
/// よらず、文字列だけでこれを見分ける。
pub fn accept_for_row(text: &str) -> Option<String> {
    REMOTE_SCHEMES
        .iter()
        .find(|scheme| row_label(scheme) == text)
        .map(accept_text)
}

/// スキームの説明。`fl!` はリテラルのキーしか取れないので種別で引く（網羅 `match` なので、
/// 種別を足せばここでコンパイルが止まる）。
fn description(scheme: &RemoteScheme) -> String {
    match (scheme.family, scheme.secure) {
        (RemoteFamily::Sftp, _) => fl!("address-scheme-sftp"),
        (RemoteFamily::Ftp, false) => fl!("address-scheme-ftp"),
        (RemoteFamily::Ftp, true) => fl!("address-scheme-ftps"),
        (RemoteFamily::WebDav, false) => fl!("address-scheme-webdav"),
        (RemoteFamily::WebDav, true) => fl!("address-scheme-davs"),
        (RemoteFamily::S3, true) => fl!("address-scheme-s3"),
        (RemoteFamily::S3, false) => fl!("address-scheme-s3http"),
        (RemoteFamily::Seafile, true) => fl!("address-scheme-seafile"),
        (RemoteFamily::Seafile, false) => fl!("address-scheme-seafilehttp"),
        (RemoteFamily::Mega, _) => fl!("address-scheme-mega"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<&'static str> {
        scheme_candidates(text).iter().map(|s| s.name).collect()
    }

    #[test]
    fn empty_lists_all() {
        assert_eq!(names("").len(), REMOTE_SCHEMES.len());
        assert_eq!(names("  ").len(), REMOTE_SCHEMES.len());
    }

    #[test]
    fn prefix_filters() {
        assert_eq!(
            names("s"),
            ["sftp", "s3", "s3http", "seafile", "seafilehttp"]
        );
        assert_eq!(names("F"), ["ftp", "ftps"]);
        assert_eq!(names("s3"), ["s3", "s3http"]);
        assert!(names("c").is_empty());
    }

    #[test]
    fn colon_requires_exact() {
        assert_eq!(names("s3:"), ["s3"]);
        assert_eq!(names("SFTP:/"), ["sftp"]);
        // ドライブレターの打ちかけを奪わない。
        assert!(names("d:").is_empty());
        assert!(names("s:").is_empty());
        assert!(names(":").is_empty());
    }

    #[test]
    fn full_url_and_paths_are_ignored() {
        for input in [
            "sftp://", "sftp://h", r"C:\", "C:/", "/p", "~", r"\\nas", "s 3", "3s",
        ] {
            assert!(names(input).is_empty(), "{input}");
        }
    }

    #[test]
    fn accept_for_row_recognizes_only_whole_rows() {
        for scheme in REMOTE_SCHEMES {
            assert_eq!(
                accept_for_row(&row_label(scheme)),
                Some(accept_text(scheme))
            );
        }
        for text in ["", "s", "sftp://", "sftp://  —  ", r"C:\"] {
            assert_eq!(accept_for_row(text), None, "{text}");
        }
    }

    #[test]
    fn row_starts_with_accept_text() {
        for scheme in REMOTE_SCHEMES {
            let row = row_label(scheme);
            assert!(row.starts_with(&accept_text(scheme)), "{row}");
            assert_ne!(row, accept_text(scheme), "説明が付いていない: {row}");
        }
    }
}
