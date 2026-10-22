//! 手で打てるリモート接続スキームの単一ソース。
//!
//! パーサー（`VirtualPath::from_string`）の分岐・表示の書き出し（`to_canonical_url` /
//! `address_bar_path`）・接続一覧のプロトコル表示名・アドレスバーのスキーム補完（#1493）は
//! すべてこの表を参照する。**スキームを足すときはここへ 1 行足す**（解析関数と
//! `VirtualPath` のバリアントが要るなら、それも併せて足す）。
//!
//! S3 / Seafile は FTP / WebDAV とは割り当てが逆で、**短い綴り（`s3://` / `seafile://`）が
//! TLS（HTTPS）側**にある。`s3://` は AWS のツール群で実サービスを指す綴りとして定着して
//! いるため。長い綴り（`s3http://` / `seafilehttp://`）は短い綴りを接頭に持たない
//! （`s3h…` / `seafileh…`）ので、`://` まで含めて比較する限り判定順に依存しない。
//!
//! MEGA（`mega://`、#2536）は **host / port を持たない**（authority 全体がログイン名）うえ
//! secure の区別も無い（常に TLS）。表では `secure = true` の 1 行だけを持ち、`secure` 列は
//! 意味を持たない——SFTP と同じく書き出し（[`remote_scheme_name`]）は `secure` を無視する。

/// 接続型スキームの系統（`VirtualPath` のバリアントに対応する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteFamily {
    Sftp,
    Ftp,
    WebDav,
    S3,
    Seafile,
    /// host / port を持たない（authority 全体がログイン名）。secure の区別も無い。
    Mega,
}

/// 手で打てるリモートスキーム 1 件。
#[derive(Debug, Clone, Copy)]
pub struct RemoteScheme {
    /// `://` を含まない小文字の綴り。
    pub name: &'static str,
    pub family: RemoteFamily,
    /// TLS（HTTPS / FTPS / SSH）側か。SFTP は常に真。
    pub secure: bool,
    /// 接続一覧に出す表示名（#1329 の `protocol_label`）。固有名詞で翻訳しないので、表示用でも
    /// i18n を通さずドメインの表に置く（綴りと表示名を 1 行で並べて食い違いを防ぐのが目的）。
    pub label: &'static str,
}

const fn scheme(
    name: &'static str,
    family: RemoteFamily,
    secure: bool,
    label: &'static str,
) -> RemoteScheme {
    RemoteScheme {
        name,
        family,
        secure,
        label,
    }
}

/// 全リモートスキーム（補完の提示順もこの順）。
pub const REMOTE_SCHEMES: &[RemoteScheme] = &[
    scheme("sftp", RemoteFamily::Sftp, true, "SFTP"),
    scheme("ftp", RemoteFamily::Ftp, false, "FTP"),
    scheme("ftps", RemoteFamily::Ftp, true, "FTPS"),
    scheme("webdav", RemoteFamily::WebDav, false, "WebDAV"),
    scheme("davs", RemoteFamily::WebDav, true, "DAVS"),
    scheme("s3", RemoteFamily::S3, true, "S3"),
    scheme("s3http", RemoteFamily::S3, false, "S3HTTP"),
    scheme("seafile", RemoteFamily::Seafile, true, "Seafile"),
    scheme(
        "seafilehttp",
        RemoteFamily::Seafile,
        false,
        "Seafile (HTTP)",
    ),
    scheme("mega", RemoteFamily::Mega, true, "MEGA"),
];

/// 系統と secure から書き出すスキーム名を表から引く。SFTP・MEGA は `secure` を無視して
/// `sftp` / `mega`（1 種類しか無い）。
///
/// 綴りをここで別に持たない（持つと表と書き出しが食い違いうる）。表に無い組は
/// `remote_scheme_name_covers_every_family` が落とすので、実行時に `expect` へ届くことはない。
pub fn remote_scheme_name(family: RemoteFamily, secure: bool) -> &'static str {
    REMOTE_SCHEMES
        .iter()
        .find(|s| s.family == family && (single_spelling(family) || s.secure == secure))
        .map(|s| s.name)
        .expect("REMOTE_SCHEMES は全系統 × secure を持つ")
}

/// secure の区別が無く、綴りが 1 種類しかない系統か。
fn single_spelling(family: RemoteFamily) -> bool {
    matches!(family, RemoteFamily::Sftp | RemoteFamily::Mega)
}

/// スキーム名（大文字小文字を区別しない）から表の行を引く。
pub fn find_remote_scheme(name: &str) -> Option<&'static RemoteScheme> {
    REMOTE_SCHEMES
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;

    /// 網羅 match で全系統を列挙する（バリアント追加でここがコンパイルエラーになる）。
    fn all_families() -> Vec<RemoteFamily> {
        let mut v = Vec::new();
        for f in [
            RemoteFamily::Sftp,
            RemoteFamily::Ftp,
            RemoteFamily::WebDav,
            RemoteFamily::S3,
            RemoteFamily::Seafile,
            RemoteFamily::Mega,
        ] {
            match f {
                RemoteFamily::Sftp
                | RemoteFamily::Ftp
                | RemoteFamily::WebDav
                | RemoteFamily::S3
                | RemoteFamily::Seafile
                | RemoteFamily::Mega => v.push(f),
            }
        }
        v
    }

    #[test]
    fn every_remote_scheme_parses_to_its_family() {
        for s in REMOTE_SCHEMES {
            let vp = VirtualPath::from_string(&format!("{}://host/dir", s.name));
            let ok = match (&vp, s.family) {
                (VirtualPath::Sftp { host, .. }, RemoteFamily::Sftp) => host == "host",
                // MEGA は host を持たず、authority 全体がログイン名。
                (VirtualPath::Mega { user, .. }, RemoteFamily::Mega) => user == "host",
                (VirtualPath::Ftp { host, secure, .. }, RemoteFamily::Ftp)
                | (VirtualPath::WebDav { host, secure, .. }, RemoteFamily::WebDav)
                | (VirtualPath::S3 { host, secure, .. }, RemoteFamily::S3)
                | (VirtualPath::Seafile { host, secure, .. }, RemoteFamily::Seafile) => {
                    host == "host" && *secure == s.secure
                }
                _ => false,
            };
            assert!(ok, "{}:// が表の行と違う形に解析された: {:?}", s.name, vp);
        }
    }

    #[test]
    fn remote_scheme_name_covers_every_family() {
        for family in all_families() {
            for secure in [true, false] {
                let name = remote_scheme_name(family, secure);
                let row = find_remote_scheme(name).unwrap_or_else(|| panic!("{name} が表に無い"));
                assert_eq!(row.family, family);
                if !single_spelling(family) {
                    assert_eq!(row.secure, secure, "{name}");
                }
                let vp = VirtualPath::from_string(&format!("{name}://host/dir"));
                assert!(
                    vp.to_canonical_url().starts_with(&format!("{name}://")),
                    "{name}: {}",
                    vp.to_canonical_url()
                );
                assert!(
                    vp.address_bar_path().starts_with(&format!("{name}://")),
                    "{name}: {}",
                    vp.address_bar_path()
                );
            }
        }
    }

    #[test]
    fn names_are_unique_and_lowercase() {
        for (i, s) in REMOTE_SCHEMES.iter().enumerate() {
            assert!(
                s.name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
                "{}",
                s.name
            );
            assert!(
                REMOTE_SCHEMES[i + 1..].iter().all(|o| o.name != s.name),
                "重複: {}",
                s.name
            );
        }
    }
}
