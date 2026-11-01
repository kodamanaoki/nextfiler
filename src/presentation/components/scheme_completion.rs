//! The pure rules of the input assist for remote schemes in path editing (#1493).
//!
//! For an empty field or a partly typed scheme name (`s` / `sftp:`), lists the connection
//! schemes that can be typed by hand (`sftp://` and so on) with descriptions. The candidates come
//! from [`REMOTE_SCHEMES`] — the same table the parser consults when it builds a `VirtualPath`,
//! so adding a scheme lists it as a candidate automatically.
//!
//! A COMBOBOX row chosen with the arrow keys is copied into the EDIT as it is, so the row's
//! string ([`row_label`]) and the string inserted on accept ([`accept_text`]) are kept apart.
//! Having the description mixed into the EDIT until the accept is the same as in command mode
//! (#1355).

use crate::domain::virtual_path::{REMOTE_SCHEMES, RemoteFamily, RemoteScheme};
use crate::fl;

/// Returns the schemes matching the input `text`, in table order. Empty when the input is not a
/// target of the assist.
///
/// The target is only an input that, with surrounding whitespace removed, is **empty** or has the
/// form `letter alphanumeric* (":" "/"?)?`.
///
/// - Empty … everything.
/// - `s` … a prefix match on the name (case-insensitive).
/// - `s3:` / `s3:/` … once the `:` is typed, only an **exact match** of the name. The candidates
///   do not leave it unclear whether `d:` is the middle of typing a drive letter or a typo of
///   `davs:`.
///
/// Once `sftp://` is typed it is out of scope (from there on it is the territory of subfolder
/// completion). `C:\`, `/name` and `~` are not shown either, because their form does not match.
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

/// One row shown in the dropdown (`sftp://  —  description`). The separator matches the rows of
/// command mode (#1355).
pub fn row_label(scheme: &RemoteScheme) -> String {
    format!("{}  —  {}", accept_text(scheme), description(scheme))
}

/// The string written into the EDIT when a candidate is accepted (`sftp://`). The host name is
/// typed after it.
pub fn accept_text(scheme: &RemoteScheme) -> String {
    format!("{}://", scheme.name)
}

/// If the EDIT's string `text` is exactly a scheme row ([`row_label`]), returns the string to
/// write on accept.
///
/// A row chosen with the arrow keys stays copied in the EDIT (even if `Esc` dismisses the
/// candidates, the COMBOBOX does not restore the EDIT). The copied `sftp://  —  description` is
/// not a place that can be opened, so `Enter` recognizes it by the string alone, regardless of
/// whether the dropdown is open or closed and of what was noted.
pub fn accept_for_row(text: &str) -> Option<String> {
    REMOTE_SCHEMES
        .iter()
        .find(|scheme| row_label(scheme) == text)
        .map(accept_text)
}

/// The description of a scheme. `fl!` takes only a literal key, so it is looked up by kind (the
/// `match` is exhaustive, so adding a kind stops the compile here).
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
        // Does not steal a partly typed drive letter.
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
            assert_ne!(row, accept_text(scheme), "no description attached: {row}");
        }
    }
}
