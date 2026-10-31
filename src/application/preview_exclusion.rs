//! Exclusion patterns that stop the automatic loading of the preview (#1471).
//!
//! Corresponds to the exclusion list of the viewer pane of Directory Opus (investigation #1338). It
//! stops loading from running **just because a file was selected** on slow network shares or huge
//! files. For a file that hits an exclusion, the details (kind, size, modified time) are still
//! shown from the values the list already has, and the body is read only when the user explicitly
//! asks.
//!
//! # Each element decides "location" or "name" on its own
//!
//! Each element of `[preview] excludes` is read as a **location** if it contains a separator (`\`
//! `/`) or the `:` of a drive, and as a **name** if it does not:
//!
//! - Location … `\\*` (the whole network), `L:\*` (a whole drive), `C:\work\big` (under a folder).
//!   The matching uses the same [`PathPatterns`] as the auto-refresh exclusion (#1375), and it hits
//!   that folder itself and everything under it. **So that the same notation does not point at
//!   different ranges in watching and in the preview**, the rules are shared.
//! - Name … `*.pdf`, `*.iso`. Matched against the whole file name, ignoring case.
//!
//! The elements are not split into two fields because the exclusion list of DOpus is one list that
//! writes both, so that users can bring it over as it is.
//!
//! A location pattern is applied to the string representation of the item's `path`. For local, UNC
//! and mapped drives it is the real path itself, and for the cloud and archives it is the internal
//! path of each FS (it can also be written like `gdrive://*`). Inside an archive, the caller
//! (`PreviewController::holds_back`) also matches against the location of the archive file. The
//! `path` of a connection-type FS (SFTP / FTP / WebDAV / S3) is an absolute path on the server and
//! does not contain the connection target, so the same caller also matches against a URL in the
//! address bar form (`sftp://alice@nas.local:22/home/alice/a.txt`) (#2435). It can be written per
//! server like `sftp://*@nas.local:*`. A URL always contains the port, so writing a `:` right after
//! the host name does not catch another host such as `nas.local2`.
//!
//! # Hand out the resolver, not the settings
//!
//! Built once at startup and on settings change, so that no regular expression is compiled every
//! time the selection moves (the same shape as `WatchTuning`).

use crate::domain::config::AppConfig;
use crate::domain::path_patterns::PathPatterns;
use crate::domain::wildcard::wildcard_to_regex;
use regex::{Regex, RegexBuilder};
use std::path::Path;

/// Whether the element points at a "location". One that contains a separator or the `:` of a drive
/// is read as a location.
fn is_place_pattern(element: &str) -> bool {
    element.contains(['\\', '/', ':'])
}

/// Exclusion of the automatic loading of the preview (#1471). Built with [`Self::from_config`].
#[derive(Debug, Clone, Default)]
pub struct PreviewExclusion {
    /// Location patterns.
    places: PathPatterns,
    /// The normalized original text of the name patterns (trim + lowercase). [`PartialEq`] compares
    /// by this.
    names: Vec<String>,
    /// `names` compiled into a whole-match, case-insensitive regular expression.
    name_regexes: Vec<Regex>,
}

/// Equivalence is decided only by the values derived from the settings (the compiled regular
/// expression is determined by the input). Used to decide whether to "redo the display" on a
/// settings change.
impl PartialEq for PreviewExclusion {
    fn eq(&self, other: &Self) -> bool {
        self.places == other.places && self.names == other.names
    }
}

impl Eq for PreviewExclusion {}

impl PreviewExclusion {
    /// Builds from the settings. If there is no `[preview]` section or no `excludes`, nothing is
    /// excluded (the current behavior).
    pub fn from_config(config: &AppConfig) -> Self {
        let raw = config
            .preview
            .as_ref()
            .and_then(|c| c.excludes.as_deref())
            .unwrap_or_default();
        Self::from_patterns(raw)
    }

    /// Builds from a raw list of patterns. Elements that are only whitespace are discarded.
    pub fn from_patterns<S: AsRef<str>>(raw: &[S]) -> Self {
        let mut places = Vec::new();
        let mut names = Vec::new();
        for element in raw.iter().map(|p| p.as_ref().trim()) {
            if element.is_empty() {
                continue;
            }
            if is_place_pattern(element) {
                places.push(element.to_string());
            } else {
                names.push(element.to_lowercase());
            }
        }
        let name_regexes = names
            .iter()
            .filter_map(|n| {
                RegexBuilder::new(&wildcard_to_regex(n).0)
                    .case_insensitive(true)
                    .build()
                    .ok()
            })
            .collect();
        Self {
            places: PathPatterns::new(&places),
            names,
            name_regexes,
        }
    }

    /// Whether nothing is excluded.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.places.is_empty() && self.name_regexes.is_empty()
    }

    /// Whether to stop the automatic loading of a file (`path` / `name`). It is stopped if either
    /// the location or the name hits.
    pub fn excludes_file(&self, path: &Path, name: &str) -> bool {
        self.excludes_place(path) || self.name_regexes.iter().any(|re| re.is_match(name))
    }

    /// Whether to leave a location (folder) untouched. Looks only at the location patterns.
    ///
    /// Used to stop the icon fetch of folder information (`SHGetFileInfoW` at draw time). A name
    /// pattern means "do not read files of this kind", so it is not applied to folders.
    pub fn excludes_place(&self, path: &Path) -> bool {
        self.places.matches_at_or_under(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::PreviewConfig;

    fn exclusion(patterns: &[&str]) -> PreviewExclusion {
        PreviewExclusion::from_patterns(patterns)
    }

    /// When there is no setting or it is empty, nothing is excluded (the current behavior).
    #[test]
    fn nothing_is_excluded_without_patterns() {
        let none = PreviewExclusion::from_config(&AppConfig::default());
        assert!(none.is_empty());
        assert!(!none.excludes_file(Path::new(r"\\nas\share\a.pdf"), "a.pdf"));

        let blank = exclusion(&["", "   "]);
        assert!(blank.is_empty());
    }

    /// Can be built from `[preview] excludes` of the settings.
    #[test]
    fn it_is_built_from_the_preview_section() {
        let config = AppConfig {
            preview: Some(PreviewConfig {
                excludes: Some(vec!["*.pdf".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let e = PreviewExclusion::from_config(&config);
        assert!(e.excludes_file(Path::new(r"C:\a\b.pdf"), "b.pdf"));
    }

    /// A name pattern hits the whole file name, ignoring case. The location does not matter.
    #[test]
    fn a_name_pattern_matches_the_whole_name_ignoring_case() {
        let e = exclusion(&["*.pdf"]);
        assert!(e.excludes_file(Path::new(r"C:\docs\Report.PDF"), "Report.PDF"));
        assert!(!e.excludes_file(Path::new(r"C:\docs\report.pdf.txt"), "report.pdf.txt"));
    }

    /// A name pattern is not applied to a folder (location). There is no point in stopping even the
    /// icon of a folder named `*.pdf`.
    #[test]
    fn a_name_pattern_does_not_exclude_a_place() {
        let e = exclusion(&["*.pdf"]);
        assert!(!e.excludes_place(Path::new(r"C:\docs\old.pdf")));
    }

    /// `\\*` hits every path on the network and does not hit local ones.
    #[test]
    fn a_unc_wildcard_excludes_every_network_path() {
        let e = exclusion(&[r"\\*"]);
        assert!(e.excludes_file(Path::new(r"\\nas\share\deep\a.png"), "a.png"));
        assert!(e.excludes_place(Path::new(r"\\nas\share")));
        assert!(!e.excludes_file(Path::new(r"C:\pics\a.png"), "a.png"));
    }

    /// A whole drive (assuming a mapped network drive `L:`).
    #[test]
    fn a_drive_pattern_excludes_the_whole_drive() {
        let e = exclusion(&[r"L:\*"]);
        assert!(e.excludes_file(Path::new(r"L:\video\a.mp4"), "a.mp4"));
        assert!(e.excludes_place(Path::new(r"L:\")));
        assert!(!e.excludes_file(Path::new(r"C:\video\a.mp4"), "a.mp4"));
    }

    /// A pattern that points at a folder hits what is under it, and does not hit another folder
    /// that has the same name prefix.
    #[test]
    fn a_folder_pattern_excludes_its_subtree_only() {
        let e = exclusion(&[r"C:\big"]);
        assert!(e.excludes_file(Path::new(r"C:\big\sub\a.iso"), "a.iso"));
        assert!(!e.excludes_file(Path::new(r"C:\bigger\a.iso"), "a.iso"));
    }

    /// A location and a name can be mixed (one field, the same as the exclusion list of DOpus).
    #[test]
    fn places_and_names_can_be_mixed() {
        let e = exclusion(&[r"\\*", "*.iso"]);
        assert!(e.excludes_file(Path::new(r"C:\a.iso"), "a.iso"));
        assert!(e.excludes_file(Path::new(r"\\nas\s\a.txt"), "a.txt"));
        assert!(!e.excludes_file(Path::new(r"C:\a.txt"), "a.txt"));
    }

    /// A URL-form pattern that contains the connection target (#2435). A line that points at the
    /// connection target hits what is under it as an ancestor. Case is not distinguished. It does
    /// not hit another host.
    ///
    /// **The form that writes a `:` right after the host name (the form the specification
    /// recommends) must not catch a host with an extended name or the same string in a path.** `*`
    /// also crosses separators, so writing `sftp://*@nas.local*` hits `nas.local2` and also
    /// `me@nas.local.txt` of another host.
    #[test]
    fn a_connection_url_pattern_covers_its_host() {
        let host = exclusion(&["sftp://*@nas.local:*"]);
        assert!(host.excludes_place(Path::new("sftp://alice@nas.local:22/home/a.txt")));
        assert!(host.excludes_place(Path::new("SFTP://Alice@NAS.local:22/home")));
        assert!(!host.excludes_place(Path::new("sftp://alice@other.local:22/home/a.txt")));
        assert!(!host.excludes_place(Path::new("sftp://alice@nas.local2:22/home/a.txt")));
        assert!(!host.excludes_place(Path::new(
            "sftp://bob@other.local:22/home/bob/me@nas.local.txt"
        )));

        // A URL opened without writing a user name has no `@`, so write it from the host.
        let no_user = exclusion(&["ftp://nas.local:*"]);
        assert!(no_user.excludes_place(Path::new("ftp://nas.local:21/pub/a.txt")));
        assert!(!no_user.excludes_place(Path::new("ftp://mynas.local:21/pub/a.txt")));

        let root = exclusion(&["sftp://alice@nas.local:22"]);
        assert!(root.excludes_place(Path::new("sftp://alice@nas.local:22/home/alice/a.txt")));
        assert!(!root.excludes_place(Path::new("sftp://alice@nas.local:2222/home/a.txt")));
    }

    /// Equivalence is decided by what was written (used to decide whether to redo the display on a
    /// settings change).
    #[test]
    fn equality_follows_the_written_patterns() {
        assert_eq!(exclusion(&["*.PDF"]), exclusion(&[" *.pdf "]));
        assert_ne!(exclusion(&["*.pdf"]), exclusion(&["*.iso"]));
        assert_eq!(PreviewExclusion::default(), exclusion(&[]));
    }
}
