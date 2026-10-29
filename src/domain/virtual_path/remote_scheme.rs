//! The single source of the remote connection schemes that can be typed by hand.
//!
//! The branches of the parser (`VirtualPath::from_string`), the rendering of the display forms
//! (`to_canonical_url` / `address_bar_path`), the protocol display names in the connection list
//! and the scheme completion in the address bar (#1493) all refer to this table. **When you add a
//! scheme, add one row here** (and, if it needs a parse function and a `VirtualPath` variant, add
//! those too).
//!
//! S3 / Seafile assign the spellings the other way around from FTP / WebDAV: **the short spelling
//! (`s3://` / `seafile://`) is the TLS (HTTPS) side**. This is because `s3://` has become
//! established in AWS tooling as the spelling that points at the real service. The long spellings
//! (`s3http://` / `seafilehttp://`) do not have the short spelling as a prefix (`s3h…` /
//! `seafileh…`), so as long as the comparison includes the `://`, the result does not depend on
//! the order of the checks.
//!
//! MEGA (`mega://`, #2536) has **no host / port** (the whole authority is the account name) and no
//! secure distinction either (always TLS). The table holds only the single row with
//! `secure = true`, and the `secure` column has no meaning — as with SFTP, the rendering
//! ([`remote_scheme_name`]) ignores `secure`.

/// The family of a connection-type scheme (corresponds to a `VirtualPath` variant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteFamily {
    Sftp,
    Ftp,
    WebDav,
    S3,
    Seafile,
    /// Has no host / port (the whole authority is the account name). There is no secure
    /// distinction either.
    Mega,
}

/// One remote scheme that can be typed by hand.
#[derive(Debug, Clone, Copy)]
pub struct RemoteScheme {
    /// The lowercase spelling, without the `://`.
    pub name: &'static str,
    pub family: RemoteFamily,
    /// Whether it is the TLS (HTTPS / FTPS / SSH) side. Always true for SFTP.
    pub secure: bool,
    /// The display name shown in the connection list (the `protocol_label` of #1329). It is a
    /// proper noun and is not translated, so even though it is for display it sits in the
    /// domain's table without going through i18n (the aim is to keep the spelling and the display
    /// name side by side on one row so they cannot drift apart).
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

/// All remote schemes (completion also offers them in this order).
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

/// Looks up in the table the scheme name to render from a family and `secure`. SFTP and MEGA
/// ignore `secure` and give `sftp` / `mega` (there is only one spelling each).
///
/// The spellings are not kept separately here (that would let the table and the rendering drift
/// apart). A combination missing from the table makes `remote_scheme_name_covers_every_family`
/// fail, so it never reaches the `expect` at run time.
pub fn remote_scheme_name(family: RemoteFamily, secure: bool) -> &'static str {
    REMOTE_SCHEMES
        .iter()
        .find(|s| s.family == family && (single_spelling(family) || s.secure == secure))
        .map(|s| s.name)
        .expect("REMOTE_SCHEMES has every family × secure")
}

/// Whether the family has no secure distinction and only one spelling.
fn single_spelling(family: RemoteFamily) -> bool {
    matches!(family, RemoteFamily::Sftp | RemoteFamily::Mega)
}

/// Looks up a table row from a scheme name (case-insensitive).
pub fn find_remote_scheme(name: &str) -> Option<&'static RemoteScheme> {
    REMOTE_SCHEMES
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;

    /// Enumerates every family with an exhaustive match (adding a variant makes this a compile
    /// error).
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
                // MEGA has no host; the whole authority is the account name.
                (VirtualPath::Mega { user, .. }, RemoteFamily::Mega) => user == "host",
                (VirtualPath::Ftp { host, secure, .. }, RemoteFamily::Ftp)
                | (VirtualPath::WebDav { host, secure, .. }, RemoteFamily::WebDav)
                | (VirtualPath::S3 { host, secure, .. }, RemoteFamily::S3)
                | (VirtualPath::Seafile { host, secure, .. }, RemoteFamily::Seafile) => {
                    host == "host" && *secure == s.secure
                }
                _ => false,
            };
            assert!(
                ok,
                "{}:// was parsed into a form different from its table row: {:?}",
                s.name, vp
            );
        }
    }

    #[test]
    fn remote_scheme_name_covers_every_family() {
        for family in all_families() {
            for secure in [true, false] {
                let name = remote_scheme_name(family, secure);
                let row = find_remote_scheme(name)
                    .unwrap_or_else(|| panic!("{name} is not in the table"));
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
                "duplicate: {}",
                s.name
            );
        }
    }
}
