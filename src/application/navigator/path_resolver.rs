use crate::domain::virtual_path::VirtualPath;
use std::path::{Component, PathBuf};

/// Handles path normalization. Implemented as stateless pure functions.
pub struct PathResolver;

/// Why [`PathResolver::anchor_dest_input`] did not anchor a destination (#3035 / #3099).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorRefusal {
    /// `\foo`, while the base has no drive or UNC share (cloud, shell namespace, pseudo root,
    /// search or tag view, an empty base).
    RootRelativeWithoutDrive,
    /// `foo`, while the base is not a physical folder on a drive or a UNC share (the above, and
    /// inside an archive).
    RelativeWithoutFolder,
    /// `D:foo`: a drive letter without a separator after the colon, followed by a name.
    DriveRelative,
}

impl PathResolver {
    /// Normalizes the input path.
    /// - Resolves `..` / `.` (delegated to `VirtualPath::normalize()`)
    /// - A root-relative path (starting with `\` / `/`) is resolved by filling in the drive letter
    ///   of `base`
    pub fn normalize(base: &VirtualPath, input: VirtualPath) -> VirtualPath {
        let mut path = input.normalize();

        // Resolving a root-relative path (e.g. `\` → `C:\`)
        if let VirtualPath::Physical(p) = &path
            // A server-only UNC (`\\server`) is treated as relative by std but is an absolute
            // location (#1489). Joining it would give `\\server\share\server`.
            && Self::is_root_relative(p)
            && let VirtualPath::Physical(current_p) = base
            && let Some(Component::Prefix(prefix)) = current_p.components().next()
        {
            let drive = prefix.as_os_str();
            let mut resolved = PathBuf::from(drive);
            resolved.push(p);
            path = VirtualPath::Physical(resolved).normalize();
        }

        path
    }

    /// Anchors a relative destination to `base`, the location a destination dialog started from
    /// (#3035 / #3099). The destination dialogs' input would otherwise reach the file system as a
    /// relative path and resolve against the **process's** working directory (or its current
    /// drive), where the jobs create a missing destination along with its parents.
    ///
    /// | Input | Result |
    /// | --- | --- |
    /// | root-relative `\foo` / `/foo` | the drive or UNC share of `base`'s outermost physical location (inside an archive, the drive of the archive file) |
    /// | a relative name `foo` / `..\foo` | under `base` itself, with `.` / `..` resolved — only when `base` is a physical folder on a drive or a UNC share |
    /// | a bare drive `D:` | `D:\` |
    /// | drive-relative `D:foo` | refused: the per-drive working directory has no meaning in the app |
    /// | anything else | unchanged (absolute paths, URLs and pseudo roots such as `drives://`, a bare `\\server`, non-physical locations) |
    ///
    /// It differs from [`Self::normalize`] (navigation) in that a `base` that cannot anchor the
    /// input refuses instead of leaving the input relative: falling back is the defect itself.
    /// A relative name under a cloud or archive `base` is refused rather than joined, because a
    /// destination is written to and may be created; navigation's `join` there only reads.
    pub fn anchor_dest_input(
        base: &VirtualPath,
        input: VirtualPath,
    ) -> Result<VirtualPath, AnchorRefusal> {
        let VirtualPath::Physical(p) = &input else {
            return Ok(input);
        };
        if Self::is_root_relative(p) {
            let anchor = base
                .outermost_physical_path()
                .filter(|a| matches!(a.components().next(), Some(Component::Prefix(_))))
                .ok_or(AnchorRefusal::RootRelativeWithoutDrive)?;
            return Ok(Self::normalize(
                &VirtualPath::Physical(anchor.clone()),
                input,
            ));
        }
        let mut components = p.components();
        match components.next() {
            // `has_root()` is false only for a disk prefix without a separator after the colon;
            // the other prefixes (UNC, verbatim) are absolute by themselves.
            Some(Component::Prefix(prefix)) if !p.has_root() => {
                if components.next().is_some() {
                    return Err(AnchorRefusal::DriveRelative);
                }
                let mut root = PathBuf::from(prefix.as_os_str());
                root.push("\\");
                return Ok(VirtualPath::Physical(root));
            }
            Some(Component::Prefix(_)) => return Ok(input),
            _ => {}
        }
        if !Self::is_relative_name(p) {
            return Ok(input);
        }
        match base {
            VirtualPath::Physical(b)
                if b.has_root() && matches!(b.components().next(), Some(Component::Prefix(_))) =>
            {
                Ok(VirtualPath::Physical(b.join(p)).normalize())
            }
            _ => Err(AnchorRefusal::RelativeWithoutFolder),
        }
    }

    /// Whether `p` (no prefix, not root-relative) is a name relative to a folder: not a URL-shaped
    /// spelling (`drives://`, an unknown scheme — std calls those relative too, #1892) and not a
    /// server-only UNC (`\\server`, #1489).
    fn is_relative_name(p: &std::path::Path) -> bool {
        p.is_relative()
            && p.to_str()
                .is_none_or(|s| crate::domain::virtual_path::url_scheme(s).is_none())
            && crate::domain::virtual_path::unc_server_root(p).is_none()
    }

    /// Whether `p` is root-relative (`\foo` / `/foo`): relative to std, starting with a
    /// separator, and not a server-only UNC (`\\server`, #1489).
    fn is_root_relative(p: &std::path::Path) -> bool {
        p.is_relative()
            && (p.starts_with("\\") || p.starts_with("/"))
            && crate::domain::virtual_path::unc_server_root(p).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn phys(s: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(s))
    }

    // #1489: a server-only UNC is not joined onto the UNC prefix of the current location
    #[test]
    fn normalize_bare_server_is_not_root_relative() {
        let result = PathResolver::normalize(&phys(r"\\server\share"), phys(r"\\server"));
        assert_eq!(result, phys(r"\\server"));
        // An ordinary root-relative path is still completed as before.
        let result = PathResolver::normalize(&phys(r"\\server\share"), phys(r"\foo"));
        assert_eq!(result, phys(r"\\server\share\foo"));
    }

    /// #3035: a root-relative destination lands on the drive of `base`, not on the process's
    /// current drive. Without the anchoring, `\foo` stays relative and the transfer job creates
    /// it under whatever drive the app was started from.
    #[test]
    fn anchor_dest_input_puts_root_relative_on_the_drive_of_base() {
        let base = phys(r"D:\x");
        for (input, expected) in [
            (r"\foo", r"D:\foo"),
            (r"/foo/bar", r"D:\foo\bar"),
            (r"\a\..\b", r"D:\b"),
            (r"\", r"D:\"),
        ] {
            assert_eq!(
                PathResolver::anchor_dest_input(&base, phys(input)),
                Ok(phys(expected)),
                "{input:?}"
            );
        }
    }

    /// A UNC location anchors to its share, and an archive to the drive that holds the archive
    /// file (its outermost physical path).
    #[test]
    fn anchor_dest_input_puts_root_relative_on_the_unc_share_or_the_archive_files_drive() {
        assert_eq!(
            PathResolver::anchor_dest_input(&phys(r"\\server\share\x"), phys(r"\foo")),
            Ok(phys(r"\\server\share\foo"))
        );
        assert_eq!(
            PathResolver::anchor_dest_input(&in_archive(), phys(r"\foo")),
            Ok(phys(r"E:\foo"))
        );
    }

    fn in_archive() -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(phys(r"E:\a.zip")),
            internal_path: PathBuf::from("dir"),
        }
    }

    /// Bases that are not a physical folder on a drive or a UNC share.
    fn bases_without_a_drive() -> [VirtualPath; 5] {
        [
            VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/Documents"),
            VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            phys("drives://"),
            VirtualPath::from_string("search://C:/x?q=a"),
            VirtualPath::from_string(""),
        ]
    }

    /// With no drive or UNC share to anchor to, a root-relative input is refused instead of being
    /// returned relative — returning it would fall back to the process's current drive, which is
    /// the defect itself.
    #[test]
    fn anchor_dest_input_refuses_root_relative_without_a_drive() {
        for base in bases_without_a_drive() {
            assert_eq!(
                PathResolver::anchor_dest_input(&base, phys(r"\foo")),
                Err(AnchorRefusal::RootRelativeWithoutDrive),
                "{base:?}"
            );
        }
    }

    /// #3099: a relative name lands under `base` itself, with `.` / `..` resolved. Before the fix
    /// it was returned unchanged, and the job resolved it against the process's working
    /// directory.
    #[test]
    fn a_relative_name_lands_under_base() {
        let base = phys(r"D:\x");
        for (input, expected) in [
            ("foo", r"D:\x\foo"),
            (r"foo\bar", r"D:\x\foo\bar"),
            (r".\foo", r"D:\x\foo"),
            (r"..\y", r"D:\y"),
            (r"..\..\..", r"D:\"),
            // A name may start with whitespace (the destination field does not trim).
            (" foo", r"D:\x\ foo"),
            ("~user", r"D:\x\~user"),
        ] {
            assert_eq!(
                PathResolver::anchor_dest_input(&base, phys(input)),
                Ok(phys(expected)),
                "{input:?}"
            );
        }
        assert_eq!(
            PathResolver::anchor_dest_input(&phys(r"\\server\share\x"), phys("foo")),
            Ok(phys(r"\\server\share\x\foo"))
        );
    }

    /// A relative name is refused where `base` is not a physical folder — including inside an
    /// archive, where it is not anchored to the archive file's folder either.
    #[test]
    fn a_relative_name_is_refused_off_a_physical_folder() {
        for base in bases_without_a_drive().into_iter().chain([in_archive()]) {
            assert_eq!(
                PathResolver::anchor_dest_input(&base, phys("foo")),
                Err(AnchorRefusal::RelativeWithoutFolder),
                "{base:?}"
            );
        }
    }

    /// #3099: `D:foo` would resolve against the process's per-drive working directory, which has
    /// no meaning in the app, so it is refused; a bare `D:` is the drive's root.
    #[test]
    fn a_drive_relative_input_is_refused_and_a_bare_drive_is_its_root() {
        for base in [phys(r"C:\x"), in_archive()] {
            for input in ["D:foo", r"D:foo\bar", "d:.."] {
                assert_eq!(
                    PathResolver::anchor_dest_input(&base, phys(input)),
                    Err(AnchorRefusal::DriveRelative),
                    "{input:?}"
                );
            }
            assert_eq!(
                PathResolver::anchor_dest_input(&base, phys("D:")),
                Ok(phys(r"D:\"))
            );
        }
    }

    /// Input outside these rules passes through untouched, whatever `base` is.
    #[test]
    fn anchor_dest_input_leaves_other_input_unchanged() {
        let cloud = VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/x");
        for base in [phys(r"D:\x"), cloud] {
            for input in [
                phys(r"E:\y"),
                phys(r"\\server"),
                phys(r"\\server\share\y"),
                phys(r"\\?\C:\y"),
                phys("drives://"),
                VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team"),
            ] {
                assert_eq!(
                    PathResolver::anchor_dest_input(&base, input.clone()),
                    Ok(input.clone()),
                    "{base:?} / {input:?}"
                );
            }
        }
    }

    // Basic `..` resolution
    #[test]
    fn normalize_removes_parent_dir() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\foo\bar\.."));
        assert_eq!(result, phys(r"C:\foo"));
    }

    // Even when repeated `..` tries to go past the root, it stays at the root (C:\)
    #[test]
    fn normalize_dotdot_cannot_exceed_root() {
        // pop() cannot go above C:\, so the extra `..` are ignored
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\foo\..\..\..\bar"));
        assert_eq!(result, phys(r"C:\bar"));
    }

    // Fills in the drive letter for a root-relative path that starts with a backslash
    #[test]
    fn normalize_root_relative_backslash_prepends_drive() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\foo\bar"));
        assert_eq!(result, phys(r"C:\foo\bar"));
    }

    // Fills in the drive letter for a root-relative path that starts with a slash as well
    #[test]
    fn normalize_root_relative_slash_prepends_drive() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"/foo/bar"));
        assert_eq!(result, phys(r"C:\foo\bar"));
    }

    // A root-relative path that contains `..` is normalized as well
    #[test]
    fn normalize_root_relative_with_dotdot() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\foo\..\bar"));
        assert_eq!(result, phys(r"C:\bar"));
    }

    // If the input is already an absolute path on another drive, the drive is not filled in
    #[test]
    fn normalize_different_drive_unchanged() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"D:\foo"));
        assert_eq!(result, phys(r"D:\foo"));
    }

    // An empty string input stays empty
    #[test]
    fn normalize_empty_input() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(""));
        assert_eq!(result, phys(""));
    }

    // A bare drive root (C:\) is left as it is
    #[test]
    fn normalize_drive_root_only() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\"));
        assert_eq!(result, phys(r"C:\"));
    }

    // Normalizes `..` in a UNC path (the drive is not filled in)
    #[test]
    fn normalize_unc_path_resolves_dotdot() {
        let result =
            PathResolver::normalize(&phys(r"C:\current"), phys(r"\\server\share\foo\..\bar"));
        assert_eq!(result, phys(r"\\server\share\bar"));
    }

    // Even when `..` in a UNC path tries to go above the server share, it stays there
    #[test]
    fn normalize_unc_dotdot_cannot_exceed_share_root() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\\server\share\..\.."));
        assert_eq!(result, phys(r"\\server\share"));
    }

    /// **Even for OneDrive / SharePoint with a query, the child remains across the navigation
    /// boundary** (#1795 / PR #1803 review P2).
    ///
    /// `current.join(child)` always goes through `Navigator::prepare_set_path()` →
    /// [`PathResolver::normalize`] → `VirtualPath::normalize()`. Before #1795 the **child was
    /// dropped entirely** here—— because `join()` appended the child after the query, so from
    /// `url::Url`'s point of view the whole `role=personal/a.txt` became the **value of the query**
    /// and `a.txt` did not appear in `path_segments()` (measurement: `…/My%20Work?role=personal` +
    /// `a.txt` → `…/My%20Work`, that is, it moved to **the folder it was already in**). The test of
    /// `join()` alone does not look at this boundary, so it is pinned here as a pair.
    ///
    /// # The query going two different ways is an intended asymmetry
    ///
    /// - **The token of the sharing link itself remains.** `normalize()` has a sharing-link guard,
    ///   and a URL with `?e=…` passes through untouched. Since Graph's `GET /shares/{id}` takes the
    ///   whole URL base64-encoded, dropping it here would make the link unresolvable (the test
    ///   `normalize_treats_a_non_token_query_…` below pins this). **This is not about a value
    ///   `join`ed under it** ——that never becomes a resolvable location whatever its spelling
    ///   (#1808).
    /// - **A non-token query (`?role=` / `?x=`) is dropped.** `normalize()` is the judgment key for
    ///   "is it the same place" (#1712), and `…/My Work?role=personal` and `…/My Work` are **the
    ///   same place**. If kept, the same folder would be split across two tabs and the
    ///   de-duplication of history would also fail. It is the same judgment that #1788 (Dropbox)
    ///   reached: "a query is not a place".
    ///
    /// So the invariant of #1795 — a query is **not part of the last segment** — concerns
    /// `file_name()` / `join()`, and is compatible with `normalize()` discarding a non-token query
    /// for the sake of location identity.
    ///
    /// # Sharing links are not examined here
    ///
    /// A value `join`ed under a sharing link is **not a resolvable location in the first place**
    /// (it is an opaque identifier, not a path URL), so the spelling after navigation is not fixed
    /// as "correct" (PR #1803 review P2, #1808). The current spelling and its implications are held
    /// by `joining_under_a_sharing_link_does_not_produce_a_resolvable_location`
    /// (`virtual_path/tests.rs`).
    #[test]
    fn navigation_keeps_the_child_of_a_query_bearing_cloud_url() {
        for (base_url, navigated_url) in [
            // A non-token query: the child remains and the query is dropped for identity.
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
                "https://contoso-my.sharepoint.com/personal/u/Documents/a.txt",
            ),
            (
                "https://contoso.sharepoint.com/sites/Team?x=1",
                "https://contoso.sharepoint.com/sites/Team/a.txt",
            ),
        ] {
            let base = VirtualPath::from_string(base_url);
            let navigated =
                PathResolver::normalize(&base, base.join("a.txt").expect("has children"));
            assert_eq!(
                navigated.to_canonical_url(),
                navigated_url,
                "the URL after navigation: {base_url}"
            );
            // That the child itself remains. With a URL comparison alone, even if the tail turned
            // into another spelling, rewriting the expectation would make it pass.
            assert_eq!(
                navigated.file_name().as_deref(),
                Some("a.txt"),
                "the child's name: {base_url}"
            );
        }
    }

    /// Pins the asymmetry of the test above **from the identity side** (#1712 / #1795).
    ///
    /// `normalize()` dropping a non-token query is intended, not an oversight. If this is
    /// changed to "keep the query too", these two `assert`s break at the same time.
    #[test]
    fn normalize_treats_a_non_token_query_as_the_same_location_but_a_sharing_token_as_a_different_one()
     {
        let with_query = VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
        );
        let bare = VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work",
        );
        assert_eq!(
            with_query.normalize(),
            bare.normalize(),
            "`?role=` is a view switch, not a place = the tabs merge (#1712)"
        );

        // For a sharing link the token is part of the location. If dropped, it can no longer be
        // told apart from another link.
        let link =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        let link_without_token =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345");
        assert_ne!(
            link.normalize(),
            link_without_token.normalize(),
            "the sharing link's token is part of the identity"
        );
    }
}
