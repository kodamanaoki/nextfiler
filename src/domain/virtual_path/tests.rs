use super::RECYCLE_BIN_PARSING_NAME;
use super::SearchQuery;
use super::VirtualPath;
use super::normalize_path_buf;
use super::trim_url_body_trailing_slashes;
use std::path::{Path, PathBuf};

trait VirtualPathExt {
    fn expect_parent(&self, msg: &str) -> VirtualPath;
    fn expect_join(&self, child: &str) -> VirtualPath;
}

impl VirtualPathExt for VirtualPath {
    fn expect_parent(&self, msg: &str) -> VirtualPath {
        self.parent()
            .unwrap_or_else(|| panic!("{}: path={:?}", msg, self))
    }

    /// Performs `join` on the premise that this is a location that has children (it became an
    /// `Option` in #1808). Passing a sharing link makes it panic, so for those call `join`
    /// directly and look at the `None`.
    fn expect_join(&self, child: &str) -> VirtualPath {
        self.join(child)
            .unwrap_or_else(|| panic!("expected children: path={:?}, child={:?}", self, child))
    }
}

#[test]
fn test_display_path() {
    let physical = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    assert_eq!(physical.to_canonical_url(), "file:///C:/foo/bar");

    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("images\\pic.jpg"),
    };
    assert_eq!(
        archive.to_canonical_url(),
        "archive:///C:/data.zip!/images/pic.jpg"
    );

    let archive_root = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert_eq!(archive_root.to_canonical_url(), "archive:///C:/data.zip!/");
}

#[test]
fn test_parent() {
    // Physical path parent
    let p1 = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    let parent1 = p1.parent();
    assert_eq!(
        parent1,
        Some(VirtualPath::Physical(PathBuf::from("C:\\foo")))
    );

    // Archive internal parent
    let a1 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder\\sub"),
    };
    let ap1 = a1.parent();
    assert_eq!(
        ap1,
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("folder"),
        })
    );

    // Archive internal root parent -> Archive root
    let a2 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder"),
    };
    let ap2 = a2.parent();
    assert_eq!(
        ap2,
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from(""),
        })
    );

    // Archive root parent -> Physical folder
    let a3 = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    let ap3 = a3.parent();
    assert_eq!(ap3, Some(VirtualPath::Physical(PathBuf::from("C:\\"))));
}

#[test]
fn test_join() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
    let child = p.expect_join("bar");
    assert_eq!(child, VirtualPath::Physical(PathBuf::from("C:\\foo\\bar")));

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder"),
    };
    let child_a = a.expect_join("file.txt");
    assert_eq!(
        child_a,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("folder\\file.txt"),
        }
    );
}

#[test]
fn test_file_name_physical() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar.txt"));
    assert_eq!(p.file_name(), Some("bar.txt".to_string()));

    let root = VirtualPath::Physical(PathBuf::from("C:\\"));
    // Root usually has no file_name in Rust Path, implementation delegates to file_name()
    assert_eq!(root.file_name(), None);
}

#[test]
fn test_file_name_archive_root() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    // Should return archive file name
    assert_eq!(a.file_name(), Some("data.zip".to_string()));
}

#[test]
fn test_file_name_archive_internal() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("folder\\file.txt"),
    };
    assert_eq!(a.file_name(), Some("file.txt".to_string()));
}

#[test]
fn test_is_in_archive() {
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo"));
    assert!(!p.is_in_archive());

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert!(a.is_in_archive());
}

#[test]
fn test_as_physical_path() {
    let p_buf = PathBuf::from("C:\\foo");
    let p = VirtualPath::Physical(p_buf.clone());
    assert_eq!(p.as_physical_path(), Some(&p_buf));

    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from(""),
    };
    assert_eq!(a.as_physical_path(), None);
}

#[test]
fn test_to_path_buf_archive() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("inner\\file.txt"),
    };
    let pb = a.to_path_buf();
    let expected = PathBuf::from("C:\\data.zip\\inner\\file.txt");
    assert_eq!(pb, expected);
}

#[test]
fn test_to_string_lossy() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("inner\\file.txt"),
    };
    assert_eq!(
        a.to_string_lossy(),
        "archive:///C:/data.zip!/inner/file.txt"
    );
}

#[test]
fn test_unc_paths() {
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder\\file.txt"));
    assert_eq!(
        unc.to_canonical_url(),
        "file://server/share/folder/file.txt"
    );
    assert_eq!(
        unc.parent(),
        Some(VirtualPath::Physical(PathBuf::from(
            "\\\\server\\share\\folder"
        )))
    );
    assert_eq!(unc.file_name(), Some("file.txt".to_string()));
}

#[test]
fn test_special_characters() {
    let path_str = "C:\\temp\\!@#$%^&()_+-=[]{};',.~.txt";
    let p = VirtualPath::Physical(PathBuf::from(path_str));
    // In a canonical URL the segments are percent-encoded, so verify that the original path is
    // restored by a round trip, not the exact encoded result.
    assert_eq!(VirtualPath::from_string(&p.to_canonical_url()), p);
    assert_eq!(
        p.file_name(),
        Some("!@#$%^&()_+-=[]{};',.~.txt".to_string())
    );
}

#[test]
fn test_very_long_path() {
    let mut long_str = String::from("C:\\");
    for _ in 0..50 {
        long_str.push_str("very_long_directory_name\\");
    }
    long_str.push_str("final_file.txt");
    let p = VirtualPath::Physical(PathBuf::from(&long_str));
    assert_eq!(
        p.to_canonical_url(),
        format!("file:///{}", long_str.replace('\\', "/"))
    );
    assert_eq!(p.file_name(), Some("final_file.txt".to_string()));
}

#[test]
fn test_archive_internal_normalization() {
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("a\\b\\..\\c"),
    };
    // Run normalize
    let normalized = a.normalize();
    assert_eq!(normalized.to_canonical_url(), "archive:///C:/data.zip!/a/c");

    // Check the behavior of join
    let joined = a
        .expect_parent("archive parent")
        .expect_join("d")
        .normalize();

    // internal_path: the parent of "a\\b" is "a", and joining "d" to it gives "a\\d"
    // In practice, PathBuf's parent() is not lexical, so the parent of "a\\b\\.." is "a\\b" (care
    // is needed)
    assert_eq!(
        joined,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("a\\d"),
        }
    );
}

#[test]
fn test_normalization_physical() {
    // Normalization test of a physical path containing ".." and "."
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar\\..\\baz"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/foo/baz");

    let p2 = VirtualPath::Physical(PathBuf::from("C:\\foo\\.\\bar"));
    let normalized2 = p2.normalize();
    assert_eq!(normalized2.to_canonical_url(), "file:///C:/foo/bar");
}

#[test]
fn test_normalization_archive() {
    // Normalization of a path inside an archive
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("foo/bar/../baz"),
    };

    // Run the normalization
    let normalized = a.normalize();

    // On Windows, unification to \ is expected
    let display = normalized.to_canonical_url();
    assert_eq!(display, "archive:///C:/data.zip!/foo/baz");
}

#[test]
fn test_mixed_separators() {
    // Mixed separators
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo/bar\\baz"));
    let normalized = p.normalize();
    // Expect the separators to be unified by normalization
    assert_eq!(normalized.to_canonical_url(), "file:///C:/foo/bar/baz");
}

#[test]
fn test_extended_unc_path() {
    // The \\?\ prefix
    let path_str = "\\\\?\\C:\\Very\\Long\\Path\\...";
    let p = VirtualPath::Physical(PathBuf::from(path_str));
    // The original physical path can be restored by a round trip through the canonical URL
    assert_eq!(VirtualPath::from_string(&p.to_canonical_url()), p);
}

#[test]
fn test_complex_relative_paths() {
    // Complex relative path resolution
    let p = VirtualPath::Physical(PathBuf::from("C:\\a\\b\\..\\..\\c"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/c");

    // A case that tries to go back up past the root (whether C:\..\a -> C:\a is correct depends on
    // the PathBuf spec, but normally it either stops at the root or is left as is)
    // When ".." is handled with Rust's PathBuf::push, ".." may be left as is once past the root,
    // but the current normalize_path_buf implementation uses pop(), so it should stop at the root.
    let p2 = VirtualPath::Physical(PathBuf::from("C:\\..\\a"));
    let normalized2 = p2.normalize();
    // Check behavior such as C:\ staying C:\ even after pop
    // Behavior of Windows PathBuf: PathBuf::from("C:\\").pop() is false (no parent)
    // Expect C:\.. -> C:\
    assert_eq!(normalized2.to_canonical_url(), "file:///C:/a");
}

#[test]
fn test_boundary_conditions() {
    // A physical path that is empty
    let p_empty = VirtualPath::Physical(PathBuf::from(""));
    let normalized = p_empty.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///");

    // A drive letter only (`C:` is a drive-relative path, so it is completed to `C:\`)
    let p_drive = VirtualPath::Physical(PathBuf::from("C:"));
    let normalized_drive = p_drive.normalize();
    assert_eq!(normalized_drive.to_canonical_url(), "file:///C:/");

    // The current directory only
    let p_dot = VirtualPath::Physical(PathBuf::from("."));
    let normalized_dot = p_dot.normalize();
    assert_eq!(normalized_dot.to_canonical_url(), "file:///");
}

// #958: Align drive-relative paths (`X:` / `X:foo`, which lack the root separator `\`) to absolute
// paths based on the drive root.
/// #1489: A server-only UNC is not folded into `\server` (a different location that lost one
/// leading `\`).
#[test]
fn normalize_path_buf_keeps_bare_server_unc() {
    for raw in [r"\\server", r"\\server\", "//server", "//server/"] {
        assert_eq!(
            normalize_path_buf(Path::new(raw)),
            PathBuf::from(r"\\server"),
            "{raw}"
        );
    }
    // Below the share it is as before.
    assert_eq!(
        normalize_path_buf(Path::new(r"\\server\share\a\..\b")),
        PathBuf::from(r"\\server\share\b"),
    );
}

#[test]
fn test_normalize_path_buf_drive_relative() {
    // A drive letter alone → the drive root
    assert_eq!(normalize_path_buf(Path::new("W:")), PathBuf::from(r"W:\"));
    // If it is already the root, it stays as is (idempotent)
    assert_eq!(normalize_path_buf(Path::new(r"W:\")), PathBuf::from(r"W:\"));
    // The path of an item directly under the drive (equivalent to the result of `join` in list
    // generation)
    assert_eq!(
        normalize_path_buf(Path::new("W:img_01.txt")),
        PathBuf::from(r"W:\img_01.txt")
    );
    assert_eq!(
        normalize_path_buf(Path::new(r"W:foo\bar")),
        PathBuf::from(r"W:\foo\bar")
    );
    // A drive-relative `..` is also resolved against the root
    assert_eq!(
        normalize_path_buf(Path::new(r"W:..\x")),
        PathBuf::from(r"W:\x")
    );
}

/// #1712: The key for judging "do these point to the same location" is **`==` between
/// `VirtualPath`s that have passed through `normalize()`**. It is not judged by the canonical URL
/// string (`to_canonical_url()`).
///
/// The canonical URL **misses in both directions**:
///
/// - It does not align drive-relative paths (#958). `W:` and `W:\` stay split as `file:///W:` /
///   `file:///W:/`, and the aligning is on the side of [`normalize_path_buf`].
/// - Google Drive / Box include `file_id:display name` in the spelling, so **even for the same
///   folder, a route whose display name resolution differs gives a different string** (the form
///   restored from a `gdrive://` URL has an empty display name). The `PartialEq` of [`VirtualPath`]
///   looks only at the file_id chain, so it does not miss this.
#[test]
fn test_same_location_identity_uses_normalized_eq() {
    // A drive-relative path and an absolute path point to the same location.
    let relative = VirtualPath::Physical(PathBuf::from("W:"));
    let absolute = VirtualPath::Physical(PathBuf::from(r"W:\"));
    assert_ne!(
        relative, absolute,
        "if they match before normalization, there is no reason to insert normalization at all"
    );
    assert_ne!(
        relative.to_canonical_url(),
        absolute.to_canonical_url(),
        "the canonical URL does not align drive-relative paths (used as an identity key it sees the same location as different)"
    );
    assert_eq!(
        relative.normalize(),
        absolute.normalize(),
        "normalized `VirtualPath`s should match each other"
    );

    // For GD, the same file_id chain means the same location. The display name appears in the
    // spelling, so the canonical URL splits.
    let named = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "マイドライブ".to_string()),
            ("abc123".to_string(), "Work".to_string()),
        ],
    };
    let unnamed = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), String::new()),
            ("abc123".to_string(), String::new()),
        ],
    };
    assert_ne!(
        named.to_canonical_url(),
        unnamed.to_canonical_url(),
        "the canonical URL includes the display name (used as an identity key it sees different routes as different)"
    );
    assert_eq!(
        named.normalize(),
        unnamed.normalize(),
        "the same file_id chain means the same location"
    );
}

// #958: `C://Windows` (a drive letter + a double slash) is a physical path, not a pseudo root.
// The judgment is shared by `normalize_path_buf` and `parent()`, so it is treated as a physical
// path by both. If it is reverted to a plain `contains("://")`, `parent()` treats it as a section
// heading and starts returning `None`.
#[test]
fn test_drive_letter_with_double_slash_is_not_pseudo_root() {
    assert!(super::is_pseudo_root_path(Path::new("onedrive-root://")));
    assert!(!super::is_pseudo_root_path(Path::new("C://Windows")));
    assert_eq!(
        normalize_path_buf(Path::new("C://Windows")).as_os_str(),
        r"C:\Windows"
    );

    let parent = VirtualPath::Physical(PathBuf::from("C://Windows"))
        .parent()
        .expect("the parent of `C://Windows` was lost by being treated as a pseudo root");
    match parent {
        VirtualPath::Physical(p) => {
            assert_eq!(normalize_path_buf(&p).as_os_str(), r"C:\");
        }
        other => panic!(
            "a parent other than a physical path was returned: {:?}",
            other
        ),
    }
}

/// #1302: The single rule for "is it the form of a URL". The normalization of address bar input,
/// the pseudo root judgment and the separation of unsupported schemes share this one, so if it
/// breaks, the three diverge at the same time.
///
/// It is held as a table because listing only the true side cannot show that **inputs that should
/// be false are not swept in**. The forms of local paths (drive letter / UNC / relative / archive
/// component / shell name) are put in the same table so that loosening or tightening on one side
/// only always breaks one of the rows.
#[test]
fn test_url_scheme_accepts_only_real_schemes() {
    use super::url_scheme;

    // Those accepted as a scheme (returns the scheme name, which does not contain `://`)
    for (input, expected) in [
        ("dropbox://home", "dropbox"),
        ("foo://bar", "foo"),
        ("gdrive://root", "gdrive"),
        ("onedrive-root://", "onedrive-root"),
        (
            "sharepoint-site://https://contoso.sharepoint.com",
            "sharepoint-site",
        ),
        ("archive:///C:/work/src.zip!/docs", "archive"),
        ("https://www.dropbox.com/home", "https"),
        ("ms-excel://ofe/open", "ms-excel"),
        ("webdav+1://host", "webdav+1"),
    ] {
        assert_eq!(url_scheme(input), Some(expected), "input={input:?}");
    }

    // Those that are not schemes. A drive letter (1 character), UNC, relative, shell namespace and
    // a native-notation path inside an archive are passed as physical paths, as before.
    for input in [
        r"C:\Users",
        "C://Windows",
        "c://",
        r"\\server\share",
        r"\\server\share://x",
        "//server/share",
        r"C:\work\src.zip\docs",
        "::{645FF040-5081-101B-9F08-00AA002F954E}",
        "shell:Desktop",
        "1drv://x",
        "://x",
        "",
        "dropbox:/home",
    ] {
        assert_eq!(url_scheme(input), None, "input={input:?}");
    }
}

// #958: The completion of drive-relative paths does not break other path forms.
#[test]
fn test_normalize_path_buf_preserves_other_forms() {
    // A normal absolute path (the resolution of `.` / `..` is as before)
    assert_eq!(
        normalize_path_buf(Path::new(r"C:\a\b\..\.\c")),
        PathBuf::from(r"C:\a\c")
    );
    // UNC / the `\\?\` prefix are outside the completion (because the judgment is limited to
    // `Prefix::Disk`)
    assert_eq!(
        normalize_path_buf(Path::new(r"\\server\share\foo")),
        PathBuf::from(r"\\server\share\foo")
    );
    assert_eq!(
        normalize_path_buf(Path::new(r"\\?\C:\Very\Long")),
        PathBuf::from(r"\\?\C:\Very\Long")
    );
    // The verbatim drive-only form. If the judgment is widened to `VerbatimDisk`, it becomes
    // `\\?\C:\` and the notation of the verbatim path changes. `==` of `PathBuf` compares
    // components and absorbs the difference of a trailing separator, so here it is compared as a
    // string.
    assert_eq!(
        normalize_path_buf(Path::new(r"\\?\C:")).as_os_str(),
        r"\\?\C:"
    );
    // A drive letter + a double slash is a physical path. It is not swept into the pass-through of
    // pseudo roots, and is fixed to `\` separators as usual (`SHCreateItemFromParsingName` rejects
    // a mix with `/`). Here too, `==` of `PathBuf` makes `C://Windows` and `C:\Windows` equal, so
    // it is compared as a string.
    assert_eq!(
        normalize_path_buf(Path::new("C://Windows")).as_os_str(),
        r"C:\Windows"
    );
    // A root-relative path (`\foo`) has no drive. It is left to the drive completion by
    // PathResolver, so it is not made absolute here.
    assert_eq!(
        normalize_path_buf(Path::new(r"\foo\bar")),
        PathBuf::from(r"\foo\bar")
    );
    // Pseudo roots pass through (going through components folds `://` into `:` and breaks it).
    // `==` between `PathBuf`s compares components, so `drives://` and `drives:` would become
    // equal. To detect that the pass-through broke, it is compared as a string.
    for pseudo in [
        "onedrive-root://",
        "sharepoint-root://",
        "drives://",
        "cloud://",
        "pinned://",
        "wsl://",
        "onedrive-root://a/b",
    ] {
        assert_eq!(normalize_path_buf(Path::new(pseudo)).as_os_str(), pseudo);
    }
}

#[test]
fn test_shell_path_creation_and_display() {
    let shell_path =
        VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
    assert!(shell_path.is_shell());
    assert_eq!(
        shell_path.to_canonical_url(),
        "shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
    );
}

/// The Recycle Bin judgment (#1326). The enabling condition of the restore commands rides on this
/// one, so this pins that variation in the notation that points at **the Recycle Bin itself**
/// (case, a trailing separator) does not break it.
#[test]
fn is_recycle_bin_covers_the_bin_itself() {
    let bin = VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string());
    assert!(bin.is_recycle_bin());
    // A path read back from config can come in lowercase.
    assert!(
        VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_lowercase()).is_recycle_bin(),
        "the judgment must not change with the case of the GUID"
    );
    // A difference of only a trailing separator is the same location too.
    assert!(VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\")).is_recycle_bin());
}

/// **Anything other than** the Recycle Bin is false. If this is loose, restore appears in the
/// palette even for ordinary folders (the symptom of #1326).
#[test]
fn is_recycle_bin_rejects_other_locations() {
    // Another shell namespace (PC).
    assert!(
        !VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string())
            .is_recycle_bin()
    );
    // A local real path. Even when the real `$Recycle.Bin` is open, it is not the shell namespace
    // (it has no `undelete` verb, so restore is impossible). **The current location when entering
    // a folder inside the Recycle Bin is exactly this form** (`descending_into_a_deleted_folder_lands_on_a_physical_path`
    // below).
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21")).is_recycle_bin());
    assert!(
        !VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA"
        ))
        .is_recycle_bin()
    );
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\work")).is_recycle_bin());
}

/// The destination of entering a folder inside the Recycle Bin is [`VirtualPath::Physical`]
/// (measurement of #1564 / #1604).
///
/// **This is the grounds for "no need to look at it as including descendants".** The parsing name
/// of a child obtained by enumerating the Recycle Bin is an absolute path of the form
/// `C:\$Recycle.Bin\{SID}\$R…` (`SIGDN_DESKTOPABSOLUTEPARSING`), so going through the same
/// derivation as a double-click in the list (`child_for_listing_item`) gives `Physical`, not
/// `Shell`. The form `::{645FF040-…}\<name>` is not produced here either, and the shell itself
/// does not resolve it (`the_shell_does_not_resolve_a_path_below_the_bin` in
/// `shell_filesystem.rs`).
#[test]
fn descending_into_a_deleted_folder_lands_on_a_physical_path() {
    let bin = VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string());
    // The form of the measured parsing name (the SID and the `$R…` name change per environment,
    // but the point is that it is an absolute path).
    let child = bin.child_for_listing_item(
        r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
        "DeletedFolder",
    );
    assert!(
        matches!(child, VirtualPath::Physical(_)),
        "a child of the Recycle Bin is an absolute path, so it becomes Physical (actually {child:?})"
    );
    assert!(
        !child.is_recycle_bin(),
        "the destination is not the shell namespace = the individual \"Restore\" must not be shown"
    );
    // The derivation stays in this form, but **there is no transition to this form** (#1672). The
    // side that opens the built path (`Navigator::prepare_set_path`) rejects it with the predicate
    // below.
    assert!(child.is_recycle_bin_internal());
}

/// The truth table of the **internal representation** of the Recycle Bin (#1672). This is the
/// only grounds, so the forms that are true and the forms that are false are lined up in one place
/// and pinned.
#[test]
fn is_recycle_bin_internal_covers_every_shape_that_opening_a_bin_item_produces() {
    // The path of a child held by the list and the tree (the measured form of #1564. The SID and
    // the `$R…` name change per environment).
    assert!(
        VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA"
        ))
        .is_recycle_bin_internal()
    );
    // The depth does not matter (the form that descended into a deleted folder).
    assert!(
        VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA\sub\deep.txt"
        ))
        .is_recycle_bin_internal()
    );
    // The Recycle Bin folder itself and the SID layer are internal representations too (they can be
    // reached by typing directly into the address bar).
    assert!(VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin")).is_recycle_bin_internal());
    assert!(
        VirtualPath::Physical(PathBuf::from(r"D:\$Recycle.Bin\S-1-5-21")).is_recycle_bin_internal(),
        "there is a real one per volume, so it must not be limited to C:"
    );
    // The case of the spelling differs by volume (FAT32 uses `$RECYCLE.BIN`).
    assert!(
        VirtualPath::Physical(PathBuf::from(r"E:\$RECYCLE.BIN\S-1-5-21\$RABCDEF"))
            .is_recycle_bin_internal()
    );
    // verbatim (`\\?\C:`) is also a drive, so it is treated the same (it appears in the
    // normalization of long paths).
    assert!(
        VirtualPath::Physical(PathBuf::from(r"\\?\C:\$Recycle.Bin\S-1-5-21\$RABCDEF"))
            .is_recycle_bin_internal()
    );
    // The form under the shell that `current.join(name)` builds (`IDM_FILE_OPEN` / palette Open).
    assert!(
        VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder"))
            .is_recycle_bin_internal()
    );
    assert!(
        VirtualPath::from_shell(format!(
            "{}/DeletedFolder",
            RECYCLE_BIN_PARSING_NAME.to_lowercase()
        ))
        .is_recycle_bin_internal(),
        "the judgment must not change with the case of the GUID and the direction of the separator"
    );

    // ── False from here ──
    // The Recycle Bin itself is a location that can be opened (making this true would make the
    // Recycle Bin itself unopenable).
    assert!(
        !VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()).is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\")).is_recycle_bin_internal(),
        "a difference of only a trailing separator is the root"
    );
    // An ordinary file or folder whose name merely looks similar (a prefix match would sweep it
    // in).
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\$Recycle.Bin.bak")).is_recycle_bin_internal()
    );
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\work\report.txt")).is_recycle_bin_internal());
    // **A folder with the same name that is not directly under the volume** (PR#1685 review P2).
    // `$Recycle.Bin` can be created as an ordinary directory name, so matching regardless of depth
    // would make the user's folder unopenable.
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\work\$Recycle.Bin")).is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"C:\work\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"\\server\share\docs\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    // **UNC is false even directly under the share root** (PR#1685 re-review). What the Recycle Bin
    // enumeration returns is only `SIGDN_DESKTOPABSOLUTEPARSING` = the absolute path of a local
    // drive, and this form does not appear. On the other hand, `\\server\share\$Recycle.Bin` is an
    // ordinary directory that a user can create at the share root.
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"\\server\share\$Recycle.Bin\notes.txt"))
            .is_recycle_bin_internal()
    );
    assert!(
        !VirtualPath::Physical(PathBuf::from(
            r"\\server\share\$Recycle.Bin\S-1-5-21\$RABCDEF"
        ))
        .is_recycle_bin_internal()
    );
    // A path without a root (drive-relative, relative) cannot be said to be "directly under the
    // volume".
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:$Recycle.Bin")).is_recycle_bin_internal());
    assert!(
        !VirtualPath::Physical(PathBuf::from(r"$Recycle.Bin\$R1MRPYA")).is_recycle_bin_internal()
    );
    // Another shell namespace.
    assert!(
        !VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string())
            .is_recycle_bin_internal()
    );
}

/// **A search based on the Recycle Bin itself can be opened** (compatible with #1586, #1672).
///
/// `Search` recurses into the base, so if the base is the Recycle Bin root it is false (the list of
/// search results is shown), and if the base is an internal representation it is true (the
/// operation of opening that item is stopped). Leaning this uniformly to true would erase the whole
/// "search the Recycle Bin and restore" route that was opened in #1586.
#[test]
fn is_recycle_bin_internal_passes_a_search_over_the_bin_but_not_its_results() {
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(SearchQuery::new("report")),
    };
    assert!(
        !over_bin.is_recycle_bin_internal(),
        "the list of the search can be opened"
    );
    assert!(
        over_bin.is_recycle_bin(),
        "as a context it is still the Recycle Bin (#1586)"
    );

    // When an item of the search results is opened (`child_for_listing_item` uses the row's
    // location as is).
    let hit = over_bin.child_for_listing_item(
        r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
        "DeletedFolder",
    );
    assert!(hit.is_recycle_bin_internal());

    // A nested archive (the route of typing `archive://C:\$Recycle.Bin\…\$R….zip` by hand) is also
    // judged by the base.
    let in_archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
            r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.zip",
        ))),
        internal_path: PathBuf::from("inner"),
    };
    assert!(in_archive.is_recycle_bin_internal());
}

/// "Is the context the Recycle Bin" and "is the parsing name the Recycle Bin itself" are separate
/// predicates (#1586 / #1604).
///
/// **The content of the comparison is the same; what differs is the type of the input and the
/// handling of `Search`.** Whether it may be accepted as the base of a search must not be decided
/// on the context side — as a result of seeing through, a `search://…` that is not a parsing name
/// would be passed to `SHCreateItemFromParsingName` (PR#1603 review P2).
///
/// The form below it (`::{645FF040-…}\<name>`) is false for both. The shell does not resolve it,
/// and it is not generated either (measurement of #1604. Previously only the context side was made
/// true, but that form did not exist).
#[test]
fn the_context_predicate_differs_from_the_parsing_name_one_only_in_search_transparency() {
    use super::is_recycle_bin_root_parsing_name;

    let root = RECYCLE_BIN_PARSING_NAME;
    assert!(is_recycle_bin_root_parsing_name(root));
    // It does not change with the case of the GUID (there is a route that comes back from config in
    // lowercase).
    assert!(is_recycle_bin_root_parsing_name(&root.to_lowercase()));
    // A difference of only a trailing separator is treated as the root.
    assert!(is_recycle_bin_root_parsing_name(&format!("{root}\\")));
    // Another shell namespace is false.
    assert!(!is_recycle_bin_root_parsing_name(
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
    ));

    // The form below it is false for both.
    let below = format!(r"{root}\DeletedFolder");
    assert!(!is_recycle_bin_root_parsing_name(&below));
    assert!(!VirtualPath::from_shell(below).is_recycle_bin());

    // The only difference is `Search`. Only the context side sees through to the base, and the side
    // that looks at the raw parsing name does not — what `to_fs_path()` returns is not a parsing
    // name but a `search://…` URL.
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(root.to_string())),
        query: Box::new(SearchQuery::new("report")),
    };
    assert!(over_bin.is_recycle_bin());
    assert!(!is_recycle_bin_root_parsing_name(
        &over_bin.to_fs_path().to_string_lossy()
    ));
}

/// Search results based on the Recycle Bin are also a "Recycle Bin context" (#1586).
///
/// The current location of search results is [`VirtualPath::Search`], and **the real path of an
/// item is a local physical path of the form `C:\$Recycle.Bin\…\$R…`**
/// (`SIGDN_DESKTOPABSOLUTEPARSING`, #1564). That is, it cannot be judged to be the Recycle Bin from
/// the item side, and there is no clue for the judgment other than seeing through to the base.
#[test]
fn is_recycle_bin_sees_through_a_search_over_the_bin() {
    let query = SearchQuery::new("report");
    let over_bin = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(query.clone()),
    };
    assert!(
        over_bin.is_recycle_bin(),
        "restore must be reachable from search results based on the Recycle Bin"
    );

    // Search results based on an ordinary folder are false. If this is loose, restore appears in
    // the palette wherever one searches (the return of the symptom #1326 eliminated).
    let over_folder = VirtualPath::Search {
        base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\work"))),
        query: Box::new(query.clone()),
    };
    assert!(!over_folder.is_recycle_bin());

    // A search based on another shell namespace (PC) is also false.
    let over_pc = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string(),
        )),
        query: Box::new(query),
    };
    assert!(!over_pc.is_recycle_bin());
}

/// The search URL based on the Recycle Bin round-trips (#1586). If the round trip breaks, the base
/// is lost only when coming back from tab restoration, history or bookmarks, and the restore route
/// silently disappears.
#[test]
fn search_over_the_recycle_bin_round_trips_through_its_url() {
    let original = VirtualPath::Search {
        base: Box::new(VirtualPath::from_shell(
            RECYCLE_BIN_PARSING_NAME.to_string(),
        )),
        query: Box::new(SearchQuery::new("report")),
    };
    let url = original.to_canonical_url();
    assert_eq!(
        url,
        format!("search://shell://{RECYCLE_BIN_PARSING_NAME}?q=report")
    );
    let restored = VirtualPath::from_string(&url);
    assert_eq!(restored, original);
    assert!(restored.is_recycle_bin());
}

#[test]
fn test_shell_path_parent() {
    let shell_path =
        VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
    assert_eq!(shell_path.parent(), None);
}

#[test]
fn test_shell_path_join() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
    let joined = shell_path.expect_join("ChildFolder");
    assert_eq!(
        joined,
        VirtualPath::Shell("::{20D04FE0}\\ChildFolder".to_string())
    );
}

#[test]
fn test_shell_path_file_name() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}\\ChildFolder".to_string());
    assert_eq!(shell_path.file_name(), Some("ChildFolder".to_string()));
}

#[test]
fn test_shell_path_conversion() {
    let shell_path = VirtualPath::from_shell("::{20D04FE0}".to_string());
    assert_eq!(shell_path.as_physical_path(), None);
    assert_eq!(shell_path.to_path_buf(), PathBuf::from("::{20D04FE0}"));
    assert_eq!(shell_path.normalize(), shell_path);
}

#[test]
fn test_from_string() {
    // Physical cases
    assert!(matches!(
        VirtualPath::from_string(""),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("   "),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("file.txt"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shellextension"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("C:\\Windows"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("/usr/bin"),
        VirtualPath::Physical(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("\\\\server\\share"),
        VirtualPath::Physical(_)
    ));

    // Shell cases
    assert!(matches!(
        VirtualPath::from_string("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("::{"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shell:AppsFolder"),
        VirtualPath::Shell(_)
    ));
    assert!(matches!(
        VirtualPath::from_string("shell:"),
        VirtualPath::Shell(_)
    ));
}

#[test]
fn test_normalize_reserved_names() {
    // Confirm that Windows reserved device names are normalized without panicking
    let reserved = vec!["CON", "PRN", "AUX", "NUL", "COM1", "LPT1"];
    for name in reserved {
        let p = VirtualPath::Physical(PathBuf::from(name));
        let normalized = p.normalize();
        // Reserved names should be kept as they are
        assert_eq!(normalized.to_canonical_url(), format!("file:///{}", name));
    }

    // Combination with parent directory resolution
    let p = VirtualPath::Physical(PathBuf::from("C:\\foo\\..\\CON"));
    let normalized = p.normalize();
    assert_eq!(normalized.to_canonical_url(), "file:///C:/CON");
}

#[test]
fn test_sharepoint_path_creation_and_display() {
    // A SharePoint URL is stored and displayed already encoded
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
            .to_string(),
    };
    assert!(sp.is_sharepoint());
    assert_eq!(
        sp.to_canonical_url(),
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt"
    );

    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
    };
    assert_eq!(
        sp_root.to_canonical_url(),
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents"
    );
}

#[test]
fn test_address_bar_path_decodes_url() {
    // SharePoint: percent-encoded segments are decoded
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder%23name"
            .to_string(),
    };
    assert_eq!(
        sp.address_bar_path(),
        "https://contoso.sharepoint.com/sites/team/Shared Documents/folder#name"
    );

    // OneDrive: decoded in the same way
    let od = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user/Documents/My%20Folder".to_string(),
    };
    assert_eq!(
        od.address_bar_path(),
        "https://contoso-my.sharepoint.com/personal/user/Documents/My Folder"
    );

    // A physical path is returned as is
    let phys = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar"));
    assert_eq!(phys.address_bar_path(), "C:\\foo\\bar");

    // A trailing \ is removed
    let phys_trailing = VirtualPath::Physical(PathBuf::from("C:\\foo\\bar\\"));
    assert_eq!(phys_trailing.address_bar_path(), "C:\\foo\\bar");

    // The trailing \ of a drive root is kept
    let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
    assert_eq!(drive_root.address_bar_path(), "C:\\");

    // A URL without encoding is returned as is (idempotent)
    let sp_plain = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/team/Library".to_string(),
    };
    assert_eq!(
        sp_plain.address_bar_path(),
        "https://contoso.sharepoint.com/sites/team/Library"
    );

    // Google Drive: slash-separated (without spaces)
    let gd = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "Google Drive".to_string()),
            ("abc123".to_string(), "My Folder".to_string()),
            ("def456".to_string(), "Sub Folder".to_string()),
        ],
    };
    assert_eq!(gd.address_bar_path(), "Google Drive/My Folder/Sub Folder");

    // Google Drive root only
    let gd_root = VirtualPath::GoogleDrive {
        segments: vec![("root".to_string(), "Google Drive".to_string())],
    };
    assert_eq!(gd_root.address_bar_path(), "Google Drive");
}

#[test]
fn test_to_input_default_local_is_native_and_roundtrips() {
    // A local path uses the native notation (it does not become file://)
    let phys = VirtualPath::Physical(PathBuf::from("C:\\foo\\My Docs"));
    assert_eq!(phys.to_input_default(), "C:\\foo\\My Docs");
    // It can be restored to Physical with from_string (round-trip)
    assert_eq!(VirtualPath::from_string(&phys.to_input_default()), phys);

    // A UNC path also round-trips in the native notation
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder"));
    assert_eq!(unc.to_input_default(), "\\\\server\\share\\folder");
    assert_eq!(VirtualPath::from_string(&unc.to_input_default()), unc);
}

#[test]
fn test_to_input_default_cloud_keeps_canonical_url() {
    // Google Drive keeps the canonical URL (gdrive://) and round-trips
    let gd = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "Google Drive".to_string()),
            ("abc123".to_string(), "My Folder".to_string()),
        ],
    };
    assert_eq!(gd.to_input_default(), gd.to_canonical_url());
    assert!(gd.to_input_default().starts_with("gdrive://"));
    assert_eq!(VirtualPath::from_string(&gd.to_input_default()), gd);

    // An archive keeps archive:// (with address_bar_path it would be misjudged as Physical)
    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("images\\pic.jpg"),
    };
    assert_eq!(archive.to_input_default(), archive.to_canonical_url());
    assert!(archive.to_input_default().starts_with("archive://"));
    assert_eq!(
        VirtualPath::from_string(&archive.to_input_default()),
        archive
    );
}

#[test]
fn test_from_string_empty_body_scheme_resolves_to_root() {
    // #773: Pins that cloud schemes with an empty body are resolved to their respective roots.
    // After the address bar normalization (navigation.rs) protects `://`, from_string returns the
    // root.
    assert_eq!(
        VirtualPath::from_string("box://"),
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())],
        }
    );
    assert_eq!(
        VirtualPath::from_string("gdrive://"),
        VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        }
    );
    assert_eq!(
        VirtualPath::from_string("pcloud://"),
        VirtualPath::PCloud {
            segments: vec![("d0".to_string(), "pCloud".to_string())],
        }
    );
    // Each root round-trips with its own canonical URL.
    let box_root = VirtualPath::Box {
        segments: vec![("0".to_string(), "Box".to_string())],
    };
    assert_eq!(
        VirtualPath::from_string(&box_root.to_input_default()),
        box_root
    );
}

#[test]
fn test_normalize_https_url_for_input() {
    // Encode an unencoded space
    let result = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Shared Documents",
    );
    assert_eq!(
        result,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
    );

    // An already-encoded one stays as is (idempotent)
    let result2 = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
    );
    assert_eq!(
        result2,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents"
    );

    // Treat # as a folder name inside the path and encode it as %23
    let result3 = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/Docs/Q#A",
    );
    assert_eq!(
        result3,
        "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A"
    );

    // The query string is kept (for OneDrive portal URLs)
    let result4 = super::url_normalizer::normalize_https_url_for_input(
        "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments",
    );
    assert_eq!(
        result4,
        "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments"
    );
}

#[test]
fn test_from_string_decoded_url() {
    // Unencoded input → the internal form is encoded
    let sp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared Documents/My Folder",
    );
    assert_eq!(
        sp,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Folder"
                .to_string(),
        }
    );

    // Input containing # → encoded as %23
    let sp2 = VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Docs/Q#A");
    assert_eq!(
        sp2,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Docs/Q%23A".to_string(),
        }
    );
}

#[test]
fn test_sharepoint_path_parent() {
    // A SharePoint URL is stored already encoded, so the test URL is also built in the canonical
    // (encoded) form.
    let sp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder/file.txt",
    );
    let parent = sp.parent();
    assert_eq!(
        parent,
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/folder".to_string(),
        })
    );

    let parent_of_parent = parent
        .expect("sp parent should exist")
        .expect_parent("sharepoint grandparent");
    assert_eq!(
        parent_of_parent,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
        }
    );

    // The library root has no parent
    let root_parent = parent_of_parent.parent();
    assert_eq!(root_parent, None);
}

#[test]
fn test_sharepoint_path_join() {
    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Library".to_string(),
    };
    let joined = sp_root.expect_join("folder").expect_join("file.txt");
    assert_eq!(
        joined,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt".to_string(),
        }
    );
}

#[test]
fn test_sharepoint_path_file_name() {
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Library/folder/file.txt".to_string(),
    };
    assert_eq!(sp.file_name(), Some("file.txt".to_string()));

    // file_name() decodes and returns from a URL stored encoded
    let sp_root = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
    };
    assert_eq!(sp_root.file_name(), Some("Shared Documents".to_string()));
}

#[test]
fn test_sharepoint_from_string() {
    // Even if a URL containing a space is entered, it becomes the encoded form when stored
    let path_str = "https://contoso.sharepoint.com/sites/test/Shared Documents/folder/child";
    let parsed = VirtualPath::from_string(path_str);
    assert_eq!(
        parsed,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents/folder/child"
                .to_string(),
        }
    );

    let root_str = "https://contoso.sharepoint.com/sites/test/Shared Documents";
    let root_parsed = VirtualPath::from_string(root_str);
    assert_eq!(
        root_parsed,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/test/Shared%20Documents".to_string(),
        }
    );

    // sp:// is treated as Physical (the old scheme is unsupported)
    assert!(matches!(
        VirtualPath::from_string("sp://contoso.com/sites/test/drive_id/folder"),
        VirtualPath::Physical(_)
    ));
}

#[test]
fn test_parse_sharepoint_https_url() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1";
    let parsed = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: parsed_url } = parsed else {
        panic!("Should be parsed as SharePoint");
    };
    // A SharePoint URL is stored encoded (the same design as OneDrive)
    assert_eq!(
        parsed_url,
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder1"
    );
}

// ─── OneDrive tests ────────────────────────────────────────────

#[test]
fn test_is_onedrive_url() {
    // Consumer OneDrive
    assert!(matches!(
        VirtualPath::from_string("https://onedrive.live.com/Documents/folder"),
        VirtualPath::OneDrive { .. }
    ));
    // OneDrive for Business
    assert!(matches!(
        VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
        ),
        VirtualPath::OneDrive { .. }
    ));
    // An ordinary SharePoint does not become OneDrive
    assert!(matches!(
        VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Shared Documents"),
        VirtualPath::SharePoint { .. }
    ));
    // Even on -my.sharepoint.com, it is SharePoint if there is /sites/
    assert!(matches!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/sites/Team/Docs"),
        VirtualPath::SharePoint { .. }
    ));
    // The root URL of -my.sharepoint.com is treated as OneDrive
    assert!(matches!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/"),
        VirtualPath::OneDrive { .. }
    ));
}

#[test]
fn test_onedrive_display_path() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder".to_string(),
    };
    assert_eq!(
        od.to_canonical_url(),
        "https://onedrive.live.com/Documents/folder"
    );
}

#[test]
fn test_onedrive_file_name() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
    };
    assert_eq!(od.file_name(), Some("file.txt".to_string()));

    let od_root = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    assert_eq!(od_root.file_name(), Some("Documents".to_string()));
}

#[test]
fn test_onedrive_join() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined = od.expect_join("subfolder").expect_join("file.txt");
    assert_eq!(
        joined,
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/subfolder/file.txt".to_string(),
        }
    );
}

#[test]
fn test_onedrive_parent_consumer() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder/file.txt".to_string(),
    };
    assert_eq!(
        od.parent(),
        Some(VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder".to_string(),
        })
    );
    assert_eq!(
        od.expect_parent("onedrive consumer folder")
            .expect_parent("onedrive consumer documents"),
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        }
    );
    // `Documents` is an ordinary folder directly under the root, and its parent is the drive root
    // (0 levels, #2790). You cannot go up from the drive root.
    let drive_root = od
        .expect_parent("onedrive consumer folder")
        .expect_parent("onedrive consumer documents")
        .expect_parent("onedrive consumer drive root");
    assert_eq!(
        drive_root,
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com".to_string(),
        }
    );
    assert_eq!(drive_root.parent(), None);
}

#[test]
fn test_onedrive_parent_business() {
    let od = VirtualPath::OneDrive {
        url:
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/file.txt"
                .to_string(),
    };
    assert_eq!(
        od.parent(),
        Some(VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                .to_string(),
        })
    );
    assert_eq!(
        od.expect_parent("onedrive business folder")
            .expect_parent("onedrive business documents"),
        VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                .to_string(),
        }
    );
    // Documents is the root → None
    assert_eq!(
        od.expect_parent("onedrive business folder")
            .expect_parent("onedrive business documents")
            .parent(),
        None
    );
}

#[test]
fn test_onedrive_normalize() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/a/../b/./c".to_string(),
    };
    assert_eq!(
        od.normalize(),
        VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/b/c".to_string(),
        }
    );
}

#[test]
fn test_onedrive_is_onedrive() {
    let od = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    assert!(od.is_onedrive());
    assert!(!od.is_sharepoint());
    assert!(!od.is_in_archive());
    assert!(!od.is_shell());
    assert_eq!(od.as_physical_path(), None);
}

#[test]
fn test_onedrive_from_string_precedence() {
    // -my.sharepoint.com/personal/ is classified as OneDrive, not SharePoint
    let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx";
    let parsed = VirtualPath::from_string(url);
    assert!(
        matches!(parsed, VirtualPath::OneDrive { .. }),
        "OneDrive for Business URL should be classified as OneDrive, not SharePoint"
    );
}

// ─── Tests of the address bar input flow (issue #66) ──────────────────

#[test]
fn test_address_bar_consumer_onedrive_url() {
    // When the user enters a Consumer OneDrive URL in the address bar
    let url = "https://onedrive.live.com/Documents/MyFolder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Consumer OneDrive URL must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
    if let VirtualPath::OneDrive { url: stored } = result {
        assert_eq!(stored, url);
    }
}

#[test]
fn test_address_bar_business_onedrive_url() {
    // When the user enters a OneDrive for Business URL in the address bar
    let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "OneDrive for Business URL must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
}

#[test]
fn test_onedrive_live_browser_url_uses_viewid_as_item_id() {
    // A browser URL of onedrive.live.com is converted to the items/{id} form using viewid (the item ID)
    let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp&viewid=ac138648%2D6f91%2D469f%2D943e%2D65bdee723b46&view=0";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://onedrive.live.com/items/ac138648-6f91-469f-943e-65bdee723b46"
    );
}

#[test]
fn test_onedrive_live_browser_url_fallback_to_id_when_no_viewid() {
    // When there is no viewid, the path is built from the id parameter (fallback)
    let url = "https://onedrive.live.com/?id=%2Fpersonal%2F351b05e83ae50a44%2FDocuments%2FTemp";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp"
    );
}

#[test]
fn test_onedrive_portal_url_with_id_query() {
    // Convert a browser portal URL (with the ?id= query parameter) to a canonical path
    // Example: when the URL of an opened SharePoint folder is pasted with the L command
    let url = "https://contoso-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%5Fcontoso%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder1&ga=1";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Portal URL with ?id= must resolve to VirtualPath::OneDrive, got: {:?}",
        result
    );
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    // ?id= has been expanded into a canonical path
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_onmicrosoft_com/Documents/Folder1"
    );
}

#[test]
fn test_onedrive_portal_url_id_root() {
    // When ?id= points at the root, the result is a host-only URL
    let url = "https://contoso-my.sharepoint.com/my?id=%2F";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(url, "https://contoso-my.sharepoint.com");
}

#[test]
fn test_address_bar_sharepoint_not_classified_as_onedrive() {
    // Even on -my.sharepoint.com, without /personal/ it stays SharePoint
    let url = "https://contoso-my.sharepoint.com/sites/Team/Shared Documents";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "SharePoint URL without /personal/ must not be OneDrive, got: {:?}",
        result
    );
}

#[test]
fn test_address_bar_regular_sharepoint_url() {
    // An ordinary SharePoint site URL
    let url = "https://contoso.sharepoint.com/sites/Team/Shared Documents";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "Regular SharePoint URL must resolve to VirtualPath::SharePoint, got: {:?}",
        result
    );
}

#[test]
fn test_address_bar_onedrive_url_decoded() {
    // A URL-encoded Consumer OneDrive URL keeps its path segments in a correctly encoded form even
    // after normalize().
    // Following RFC 3986, path segments inside a URL are always stored in percent-encoded form
    // (space → %20, # → %23, and so on).
    let url = "https://onedrive.live.com/Documents/My%20Folder";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "URL-encoded Consumer OneDrive URL must resolve to VirtualPath::OneDrive"
    );
    let normalized = result.normalize();
    let VirtualPath::OneDrive { url: stored } = normalized else {
        panic!("normalize() must preserve VirtualPath::OneDrive variant");
    };
    assert_eq!(stored, "https://onedrive.live.com/Documents/My%20Folder");
}

#[test]
fn test_onedrive_portal_url_with_special_chars_in_folder_name() {
    // Folder names containing URL structural characters (#, %, space, and so on) are still handled
    // correctly
    // # must not be misinterpreted as the fragment delimiter
    let url = "https://contoso-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%5Fcontoso%5Fonmicrosoft%5Fcom%2FDocuments%2FFolder%231&viewid=8a7402a5%2Da843%2D4398%2D8f44%2Dd3d81f8da978";
    let result = VirtualPath::from_string(url);
    assert!(matches!(result, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = result else {
        panic!("Should be OneDrive");
    };
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_onmicrosoft_com/Documents/Folder%231"
    );
    // # stays %23 even after normalize() (it must not vanish as a fragment)
    let normalized = result.normalize();
    let VirtualPath::OneDrive { url: stored } = normalized else {
        panic!("normalize() must preserve VirtualPath::OneDrive variant");
    };
    assert!(
        stored.contains("Folder%231"),
        "# in folder name must be preserved as %23, got: {}",
        stored
    );
}

#[test]
fn test_onedrive_personal_vs_business() {
    // Consumer (personal) contains onedrive.live.com
    let consumer_url = "https://onedrive.live.com/Documents/folder";
    let consumer = VirtualPath::from_string(consumer_url);
    assert!(matches!(consumer, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = consumer else {
        panic!("Should be OneDrive");
    };
    assert!(
        url.contains("onedrive.live.com"),
        "Consumer URL must contain onedrive.live.com"
    );
    assert!(
        !url.contains("-my.sharepoint.com"),
        "Consumer URL must not contain -my.sharepoint.com"
    );

    // Business contains {tenant}-my.sharepoint.com/personal/
    let business_url =
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
    let business = VirtualPath::from_string(business_url);
    assert!(matches!(business, VirtualPath::OneDrive { .. }));
    let VirtualPath::OneDrive { ref url } = business else {
        panic!("Should be OneDrive");
    };
    assert!(
        url.contains("-my.sharepoint.com"),
        "Business URL must contain -my.sharepoint.com"
    );
    assert!(
        url.contains("/personal/"),
        "Business URL must contain /personal/"
    );

    // The drive root of Consumer (0 segments) makes parent() return None (#2790. One segment is an
    // item directly under the root)
    let consumer_root = VirtualPath::OneDrive {
        url: "https://onedrive.live.com".to_string(),
    };
    assert_eq!(
        consumer_root.parent(),
        None,
        "Consumer zero-segment path has no parent"
    );

    // The root of Business (up to /personal/username/Documents) makes parent() return None
    let business_root = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    };
    assert_eq!(
        business_root.parent(),
        None,
        "Business 3-segment path has no parent"
    );

    // A deep path of Consumer works normally with parent()
    let consumer_deep = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/root/sub".to_string(),
    };
    assert!(
        consumer_deep.parent().is_some(),
        "Consumer deeper path should have a parent"
    );

    // A deep path of Business works normally with parent()
    let business_deep = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/sub"
            .to_string(),
    };
    assert!(
        business_deep.parent().is_some(),
        "Business deeper path should have a parent"
    );
}

// ─────────────────────────────────────────────────────────────────────
// OneDrive path hardening tests (folder names containing special characters)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_onedrive_parent_preserves_encoding() {
    // parent() decodes and then re-encodes to build the URL.
    // Confirm that URL structural characters such as `#` are not misinterpreted as the fragment
    // delimiter.

    // Consumer: Folder#1/SubFile → the parent is Folder%231
    let consumer = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/Folder%231/SubFile.txt".to_string(),
    };
    let Some(VirtualPath::OneDrive { url: parent_url }) = consumer.parent() else {
        panic!("Consumer parent() must return Some(OneDrive)");
    };
    assert_eq!(
        parent_url, "https://onedrive.live.com/Documents/Folder%231",
        "Consumer parent() must preserve %23 encoding"
    );

    // Business: Documents/Folder#1/SubFile → the parent is Documents/Folder%231
    let business = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231/SubFile.txt".to_string(),
    };
    let Some(VirtualPath::OneDrive { url: parent_url }) = business.parent() else {
        panic!("Business parent() must return Some(OneDrive)");
    };
    assert_eq!(
        parent_url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder%231",
        "Business parent() must preserve %23 encoding"
    );
}

#[test]
fn test_onedrive_file_name_decodes_percent_encoding() {
    // file_name() decodes and returns the encoded last segment (for display).

    let path = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/Folder%231".to_string(),
    };
    assert_eq!(
        path.file_name(),
        Some("Folder#1".to_string()),
        "file_name() must decode %23 to #"
    );

    let path_space = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/My%20Report.xlsx".to_string(),
    };
    assert_eq!(
        path_space.file_name(),
        Some("My Report.xlsx".to_string()),
        "file_name() must decode %20 to space"
    );
}

#[test]
fn test_onedrive_join_encodes_child_name() {
    // join() encodes the child name (a decoded file name) and concatenates it to the URL.

    let parent = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined = parent.expect_join("Folder#1");
    let VirtualPath::OneDrive { url } = joined else {
        panic!("join() must return OneDrive variant");
    };
    assert_eq!(
        url, "https://onedrive.live.com/Documents/Folder%231",
        "join() must encode # to %23"
    );

    let parent2 = VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents".to_string(),
    };
    let joined2 = parent2.expect_join("My Report.xlsx");
    let VirtualPath::OneDrive { url } = joined2 else {
        panic!("join() must return OneDrive variant");
    };
    assert_eq!(
        url, "https://onedrive.live.com/Documents/My%20Report.xlsx",
        "join() must encode space to %20"
    );
}

// ─────────────────────────────────────────────────────────────────────
// SharePoint URL hardening tests (folder names containing special characters)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_sharepoint_url_with_special_chars_stored_encoded() {
    // A SharePoint URL is stored in encoded form after parsing (the same design as OneDrive).
    // Confirm that even when a URL containing # is entered, it is correctly kept as %23.
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint variant");
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231",
        "SharePoint URL must be stored encoded"
    );
}

#[test]
fn test_sharepoint_file_name_is_decoded() {
    // A SharePoint URL is stored already encoded, so file_name() decodes and returns the display
    // name.
    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Folder%231".to_string(),
    };
    assert_eq!(
        sp.file_name(),
        Some("Folder#1".to_string()),
        "SharePoint file_name() must return decoded segment"
    );
}

// ─────────────────────────────────────────────────────────────────────
// to_canonical_url → from_string round-trip conversion test (table-driven, #712)
//
// The canonical URL is the serialization route used for saving and restoring a RegisteredFolder
// and for persisting history and tabs, and every variant must come back to the original through
// "value → URL → value". Adding individual tests per scheme by copy and paste would make the
// granularity of verification uneven, so they are gathered into a table with 1 row = 1 case.
//
// Every row must have the expected canonical string. A check that looks only at the round trip
// stays green when the generating side and the parsing side change at the same time, and lets a
// breaking change of the persistence format (= existing settings files become unreadable) slip
// through, so the string itself is also pinned.
//
// The table is declared in groups per variant. Adding a new scheme makes the definition of this
// table a compile error as a non-exhaustive `match`, which cannot be fixed unless a group (= at
// least 1 case) is added. See the comment of `round_trip_table!` for details.
// ─────────────────────────────────────────────────────────────────────

/// One case of the canonical URL round trip.
struct RoundTripCase {
    /// A name so that the failure message shows which row failed.
    name: &'static str,
    /// The value under test.
    path: VirtualPath,
    /// The string that `path.to_canonical_url()` must return. It doubles as the input of
    /// `from_string()`.
    canonical: &'static str,
}

fn rt(name: &'static str, path: VirtualPath, canonical: &'static str) -> RoundTripCase {
    RoundTripCase {
        name,
        path,
        canonical,
    }
}

/// Declares the table of round-trip cases grouped per variant, and generates the following three
/// **from the same single definition**.
///
/// - `round_trip_cases()` … the list of cases with all groups flattened
/// - `variant_key()` … value → variant name. It is a `match` without a wildcard
/// - `DECLARED_VARIANT_KEYS` … the list of variant names the table declares
///
/// When a variant is added to `VirtualPath`, the `match` of `variant_key()` becomes non-exhaustive
/// and **the definition of this table itself becomes a compile error**. The only way to fix it is
/// to add a group of the form `key: pattern => [ case… ]`, and a group requires at least 1 case
/// (`$(),+`), so "adding only the `match` arm and leaving the table as is" is impossible. The
/// enforcement of exhaustiveness and the representative cases come out of one definition, so there
/// is no room to update only one of them and stay green.
///
/// Writing `_` in the pattern would disable the exhaustiveness check, so always write a concrete
/// variant.
macro_rules! round_trip_table {
    ($($key:ident: $pattern:pat => [$($case:expr),+ $(,)?]),+ $(,)?) => {
        fn round_trip_cases() -> Vec<RoundTripCase> {
            vec![$($($case),+),+]
        }

        fn variant_key(path: &VirtualPath) -> &'static str {
            match path {
                $($pattern => stringify!($key),)+
            }
        }

        const DECLARED_VARIANT_KEYS: &[&str] = &[$(stringify!($key)),+];
    };
}

round_trip_table! {
    Physical: VirtualPath::Physical(..) => [
        rt(
            "physical_directory",
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo\Documents")),
            "file:///C:/Users/foo/Documents",
        ),
        // A space becomes %20, and the colon of the drive letter is kept.
        rt(
            "physical_space_in_segment",
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo\My Documents")),
            "file:///C:/Users/foo/My%20Documents",
        ),
        // UNC is expressed in the authority form (`file://server/share`).
        rt(
            "physical_unc_share",
            VirtualPath::Physical(PathBuf::from(r"\\server\share\folder")),
            "file://server/share/folder",
        ),
    ],
    Archive: VirtualPath::Archive { .. } => [
        rt(
            "archive_internal_file",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\data.zip"))),
                internal_path: PathBuf::from(r"folder\file.txt"),
            },
            "archive:///C:/data.zip!/folder/file.txt",
        ),
        // The root includes the trailing `/` up to the `!/` boundary (#1203).
        rt(
            "archive_root",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\data.zip"))),
                internal_path: PathBuf::new(),
            },
            "archive:///C:/data.zip!/",
        ),
        // Even for a legal Windows path whose parent directory name ends with `!`, the archive_path
        // side is percent-encoded, so it does not collide with the `!/` separator.
        rt(
            "archive_bang_in_parent_dir",
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\bang!\data.zip"))),
                internal_path: PathBuf::from("x"),
            },
            "archive:///C:/bang%21/data.zip!/x",
        ),
    ],
    Shell: VirtualPath::Shell(..) => [
        rt(
            "shell_clsid",
            VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            "shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ),
    ],
    SharePoint: VirtualPath::SharePoint { .. } => [
        rt(
            "sharepoint_document_library",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
                    .to_string(),
            },
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
        ),
        rt(
            "sharepoint_site_root",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team".to_string(),
            },
            "https://contoso.sharepoint.com/sites/Team",
        ),
        // A sharing link of the `/:f:/s/` form is stored with normalization skipped.
        rt(
            "sharepoint_sharing_link",
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx".to_string(),
            },
            "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx",
        ),
    ],
    OneDrive: VirtualPath::OneDrive { .. } => [
        rt(
            "onedrive_consumer",
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/folder".to_string(),
            },
            "https://onedrive.live.com/Documents/folder",
        ),
        rt(
            "onedrive_business",
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                    .to_string(),
            },
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
        ),
    ],
    GoogleDrive: VirtualPath::GoogleDrive { .. } => [
        // A chain of id:display name. Only the display name is encoded (PartialEq compares by id).
        rt(
            "gdrive_id_name_chain",
            VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".to_string(), "Google Drive".to_string()),
                    ("1AbC".to_string(), "年次 報告".to_string()),
                ],
            },
            "gdrive://root:Google%20Drive/1AbC:%E5%B9%B4%E6%AC%A1%20%E5%A0%B1%E5%91%8A",
        ),
    ],
    Dropbox: VirtualPath::Dropbox { .. } => [
        rt(
            "dropbox_home",
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/Work".to_string(),
            },
            "https://www.dropbox.com/home/Work",
        ),
    ],
    Box: VirtualPath::Box { .. } => [
        rt(
            "box_id_name_chain",
            VirtualPath::Box {
                segments: vec![
                    ("0".to_string(), "Box".to_string()),
                    ("12345".to_string(), "フォルダー1".to_string()),
                ],
            },
            "box://0:Box/12345:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%80%E3%83%BC1",
        ),
    ],
    PCloud: VirtualPath::PCloud { .. } => [
        rt(
            "pcloud_id_name_chain",
            VirtualPath::PCloud {
                segments: vec![
                    ("d0".to_string(), "pCloud".to_string()),
                    ("d12345".to_string(), "フォルダー1".to_string()),
                ],
            },
            "pcloud://d0:pCloud/d12345:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%80%E3%83%BC1",
        ),
        rt(
            "pcloud_file_id",
            VirtualPath::PCloud {
                segments: vec![("f456".to_string(), "a.txt".to_string())],
            },
            "pcloud://f456:a.txt",
        ),
    ],
    Sftp: VirtualPath::Sftp { .. } => [
        rt(
            "sftp_absolute_path",
            sample_sftp("/home/alice/docs"),
            "sftp://alice@example.com:22/home/alice/docs",
        ),
        rt(
            "sftp_root",
            sample_sftp("/"),
            "sftp://alice@example.com:22/",
        ),
        rt(
            "sftp_custom_port",
            VirtualPath::Sftp {
                host: "10.0.0.5".to_string(),
                port: 2222,
                user: "bob".to_string(),
                path: "/srv/data".to_string(),
            },
            "sftp://bob@10.0.0.5:2222/srv/data",
        ),
        rt(
            "sftp_space_and_multibyte",
            sample_sftp("/home/alice/My Docs/資料"),
            "sftp://alice@example.com:22/home/alice/My%20Docs/%E8%B3%87%E6%96%99",
        ),
        // When user@ is omitted, the user is empty. The canonical URL does not emit `@` either (an
        // entry point where no user name is written. It does not mean anonymous). The same
        // handling as FTP / WebDAV and `address_bar_path` (#1232).
        rt(
            "sftp_empty_user",
            VirtualPath::Sftp {
                host: "example.com".to_string(),
                port: 22,
                user: String::new(),
                path: "/home".to_string(),
            },
            "sftp://example.com:22/home",
        ),
    ],
    Ftp: VirtualPath::Ftp { .. } => [
        rt(
            "ftp_plain",
            sample_ftp("/pub/files", false),
            "ftp://alice@example.com:21/pub/files",
        ),
        rt(
            "ftps_secure",
            sample_ftp("/pub/files", true),
            "ftps://alice@example.com:21/pub/files",
        ),
        rt(
            "ftp_root",
            sample_ftp("/", false),
            "ftp://alice@example.com:21/",
        ),
        // When user@ is omitted, the user is empty. The canonical URL does not emit `@` either (an
        // entry point where no user name is written. It does not mean anonymous. Anonymous FTP
        // has `anonymous@`).
        rt(
            "ftp_empty_user",
            VirtualPath::Ftp {
                host: "example.com".to_string(),
                port: 21,
                user: String::new(),
                path: "/pub".to_string(),
                secure: false,
            },
            "ftp://example.com:21/pub",
        ),
        rt(
            "ftps_custom_port_and_multibyte",
            VirtualPath::Ftp {
                host: "10.0.0.5".to_string(),
                port: 2121,
                user: "bob".to_string(),
                path: "/data/My Docs/資料".to_string(),
                secure: true,
            },
            "ftps://bob@10.0.0.5:2121/data/My%20Docs/%E8%B3%87%E6%96%99",
        ),
    ],
    WebDav: VirtualPath::WebDav { .. } => [
        rt(
            "webdav_plain",
            sample_webdav("/dav/files", false),
            "webdav://alice@cloud.example.com:80/dav/files",
        ),
        rt(
            "davs_secure",
            sample_webdav("/dav/files", true),
            "davs://alice@cloud.example.com:443/dav/files",
        ),
        rt(
            "davs_root",
            sample_webdav("/", true),
            "davs://alice@cloud.example.com:443/",
        ),
        rt(
            "davs_empty_user",
            VirtualPath::WebDav {
                host: "nas.local".to_string(),
                port: 5006,
                user: String::new(),
                path: "/dav".to_string(),
                secure: true,
            },
            "davs://nas.local:5006/dav",
        ),
        // The deep base path of Nextcloud (/remote.php/dav/files/USER) is kept as is too.
        rt(
            "davs_nextcloud_base_path_and_multibyte",
            VirtualPath::WebDav {
                host: "cloud.example.com".to_string(),
                port: 443,
                user: "alice".to_string(),
                path: "/remote.php/dav/files/alice/My Docs/資料".to_string(),
                secure: true,
            },
            "davs://alice@cloud.example.com:443/remote.php/dav/files/alice/My%20Docs/%E8%B3%87%E6%96%99",
        ),
    ],
    S3: VirtualPath::S3 { .. } => [
        // **The short `s3://` is HTTPS**, and plain HTTP is `s3http://` (the opposite of FTP /
        // WebDAV).
        rt(
            "s3_secure_key",
            sample_s3("/my-bucket/reports/2026", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports/2026",
        ),
        rt(
            "s3_plain_http",
            sample_s3("/my-bucket", false),
            "s3http://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:80/my-bucket",
        ),
        // The root `/` is the bucket list.
        rt(
            "s3_root_is_bucket_list",
            sample_s3("/", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/",
        ),
        // Access key ID omitted (an entry point completed from the profile at connect time).
        // MinIO's non-default port is kept as is too.
        rt(
            "s3_empty_access_key_and_custom_port",
            VirtualPath::S3 {
                host: "localhost".to_string(),
                port: 9000,
                user: String::new(),
                path: "/bucket".to_string(),
                secure: false,
            },
            "s3http://localhost:9000/bucket",
        ),
        // Spaces and multibyte characters in the key are percent-encoded.
        rt(
            "s3_space_and_multibyte_key",
            sample_s3("/my-bucket/My Docs/資料.txt", true),
            "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/My%20Docs/%E8%B3%87%E6%96%99.txt",
        ),
    ],
    Seafile: VirtualPath::Seafile { .. } => [
        // **The short `seafile://` is HTTPS**, and plain HTTP is `seafilehttp://` (the same
        // assignment as S3). The root `/` is the library list. The user is the account name (an email
        // address) and contains `@`.
        rt(
            "seafile_root_is_library_list",
            sample_seafile("/", true),
            "seafile://tester@example.com@seafile.example.com:443/",
        ),
        // A library is identified by repo_id, not by name.
        rt(
            "seafile_library",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b", true),
            "seafile://tester@example.com@seafile.example.com:443/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b",
        ),
        rt(
            "seafile_space_and_multibyte_item",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/a/日本語 b.txt", true),
            "seafile://tester@example.com@seafile.example.com:443/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/a/%E6%97%A5%E6%9C%AC%E8%AA%9E%20b.txt",
        ),
        rt(
            "seafile_plain_http",
            sample_seafile("/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/docs", false),
            "seafilehttp://tester@example.com@seafile.example.com:80/0f3c1a2e-5b6d-4e7f-8a9b-0c1d2e3f4a5b/docs",
        ),
        // user omitted (an entry point completed from the profile at connect time) and a
        // non-default port.
        rt(
            "seafile_empty_user_and_custom_port",
            VirtualPath::Seafile {
                host: "localhost".to_string(),
                port: 8000,
                user: String::new(),
                path: "/".to_string(),
                secure: false,
            },
            "seafilehttp://localhost:8000/",
        ),
    ],
    Mega: VirtualPath::Mega { .. } => [
        // It has no host, and the whole authority is the account name (containing `@`). The root is
        // `/`.
        rt(
            "mega_root",
            sample_mega("/"),
            "mega://alice@example.com/",
        ),
        // A segment is a node handle (8 base64url characters). It is not a name.
        rt(
            "mega_handle_chain",
            sample_mega("/AbCd1234/EfGh5678"),
            "mega://alice@example.com/AbCd1234/EfGh5678",
        ),
        // user omitted (an entry point that uses the registration if there is only one).
        rt(
            "mega_empty_user",
            VirtualPath::Mega {
                user: String::new(),
                path: "/".to_string(),
            },
            "mega:///",
        ),
    ],
    Wpd: VirtualPath::Wpd { .. } => [
        // The root is `/`. Whitespace in the device name is encoded as a segment.
        rt(
            "wpd_device_root",
            sample_wpd("Pixel 8", "/"),
            "wpd://Pixel%208/",
        ),
        // A name and a path containing whitespace, parentheses (a name with a sequence number) and
        // Japanese.
        rt(
            "wpd_space_paren_and_multibyte",
            sample_wpd("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
            "wpd://Pixel%208%20%282%29/%E5%86%85%E9%83%A8%E5%85%B1%E6%9C%89%E3%82%B9%E3%83%88%E3%83%AC%E3%83%BC%E3%82%B8/DCIM/%E5%86%99%E7%9C%9F%201.jpg",
        ),
    ],
    Search: VirtualPath::Search { .. } => [
        rt(
            "search_local_base_term",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::new("report"),
            ),
            "search://file:///C:/Users/foo?q=report",
        ),
        // Spaces and multibyte characters in the search term are percent-encoded.
        rt(
            "search_term_space_and_multibyte",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\My Docs")),
                super::SearchQuery::new("年次 報告"),
            ),
            "search://file:///C:/My%20Docs?q=%E5%B9%B4%E6%AC%A1%20%E5%A0%B1%E5%91%8A",
        ),
        rt(
            "search_term_with_type_and_modified_since",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text("report type:image after:2026-01-01"),
            ),
            "search://file:///C:/Users/foo?q=report&type=image&modified_since=2026-01-01",
        ),
        // A condition with no search term and only a type also round-trips (`q=` is left empty).
        rt(
            "search_type_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery {
                    file_type: Some(super::TypeFilter::Extension("pdf".into())),
                    ..Default::default()
                },
            ),
            "search://file:///C:/Users/foo?q=&type=pdf",
        ),
        rt(
            "search_term_with_type_and_content",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\src")),
                super::SearchQuery::parse_omnibar_text("report type:rs content:VirtualPath"),
            ),
            "search://file:///C:/src?q=report&type=rs&content=VirtualPath",
        ),
        rt(
            "search_content_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\src")),
                super::SearchQuery {
                    content: "TODO".into(),
                    ..Default::default()
                },
            ),
            "search://file:///C:/src?q=&content=TODO",
        ),
        rt(
            "search_empty_folders_only",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery {
                    empty_folders: true,
                    ..Default::default()
                },
            ),
            "search://file:///C:/work?q=&empty=folders",
        ),
        rt(
            "search_empty_folders_with_other_filters",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery::parse_omnibar_text("tmp after:2026-01-01 empty:folders"),
            ),
            "search://file:///C:/work?q=tmp&modified_since=2026-01-01&empty=folders",
        ),
        // Tag filtering (#1319). The same key is repeated per group for AND, and within a group
        // commas mean OR.
        rt(
            "search_tag_groups",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\work")),
                super::SearchQuery::parse_omnibar_text("報告 tag:作業中,あとで読む tag:重要"),
            ),
            "search://file:///C:/work?q=%E5%A0%B1%E5%91%8A&tag=%E4%BD%9C%E6%A5%AD%E4%B8%AD%2C%E3%81%82%E3%81%A8%E3%81%A7%E8%AA%AD%E3%82%80&tag=%E9%87%8D%E8%A6%81",
        ),
        // Size, the upper limit of the modification time, and attributes (#1356). The same key is
        // repeated per group for AND, and within a group commas mean OR.
        rt(
            "search_size_before_attr",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text(
                    "report before:2026-02-01 size:>10MB attr:hidden,system attr:readonly",
                ),
            ),
            "search://file:///C:/Users/foo?q=report&modified_before=2026-02-01&size=%3E10MB&attr=hidden%2Csystem&attr=readonly",
        ),
        // Multiple folder bases (in) and exclude patterns (exclude, #1400). `in` repeats the same
        // key per element (the same form as tags).
        rt(
            "search_in_and_exclude",
            search_of(
                VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                super::SearchQuery::parse_omnibar_text(
                    r"report in:src;D:\data exclude:node_modules/;*.tmp",
                ),
            ),
            "search://file:///C:/Users/foo?q=report&in=src&in=D%3A%5Cdata&exclude=node_modules%2F%3B%2A.tmp",
        ),
        // When the base itself has a query, it is set aside into `base=` to avoid a collision of
        // the boundary (#1026).
        rt(
            "search_sharepoint_sharing_link_base",
            search_of(
                VirtualPath::SharePoint {
                    url: "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd".to_string(),
                },
                super::SearchQuery::new("report"),
            ),
            "search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report",
        ),
        // The detailed filters (#650 / #800) follow in the set-aside form too.
        rt(
            "search_sharing_link_base_with_all_filters",
            search_of(
                VirtualPath::SharePoint {
                    url: "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd".to_string(),
                },
                super::SearchQuery::parse_omnibar_text(
                    "report type:pdf after:2026-01-01 content:VirtualPath",
                ),
            ),
            "search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report&type=pdf&modified_since=2026-01-01&content=VirtualPath",
        ),
        // Dropbox now **drops the query when storing** (#1788), so it is no longer a real example
        // of a base that itself has a `?`. The binding of the set-aside form is taken over by the
        // sharing link above and the nested search:// below. The Dropbox base round-trips in the
        // location-specified form without a query.
        rt(
            "search_dropbox_base",
            search_of(
                VirtualPath::Dropbox {
                    url: "https://www.dropbox.com/home/Work".to_string(),
                },
                super::SearchQuery::new("報告 書"),
            ),
            "search://https://www.dropbox.com/home/Work?q=%E5%A0%B1%E5%91%8A%20%E6%9B%B8",
        ),
        // A nested search:// always has a base that contains `?q=`, so it also takes the set-aside
        // form.
        rt(
            "search_nested_search_base",
            search_of(
                search_of(
                    VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
                    super::SearchQuery::new("report"),
                ),
                super::SearchQuery::new("draft"),
            ),
            "search://?base=search%3A%2F%2Ffile%3A%2F%2F%2FC%3A%2FUsers%2Ffoo%3Fq%3Dreport&q=draft",
        ),
    ],
    TagQuery: VirtualPath::TagQuery { .. } => [
        rt(
            "tag_query",
            VirtualPath::TagQuery { id: "t1".into() },
            "tag://t1",
        ),
        // An arbitrary id that comes from a hand-edited `tags.toml` also round-trips. The point is
        // that it is **not encoded**; if the writing side escaped it, it would disagree with
        // `from_string` (which uses the raw rest as the id as is) and would not come back (#1318).
        rt(
            "tag_query_non_ascii_id",
            VirtualPath::TagQuery {
                id: "作業中 2024".into(),
            },
            "tag://作業中 2024",
        ),
    ],
}

fn search_of(base: VirtualPath, query: super::SearchQuery) -> VirtualPath {
    VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(query),
    }
}

#[test]
fn canonical_url_round_trips_for_every_case() {
    // If it panicked at the first row, changing the URL format would repeat "fix → rerun → the
    // next row fails" as many times as there are rows, so all rows are evaluated and reported
    // together.
    let mut failures = Vec::new();
    for case in round_trip_cases() {
        let canonical = case.path.to_canonical_url();
        if canonical != case.canonical {
            failures.push(format!(
                "{}: to_canonical_url() returned {:?} / expected {:?} (path={:?})",
                case.name, canonical, case.canonical, case.path
            ));
        }
        let parsed = VirtualPath::from_string(case.canonical);
        if parsed != case.path {
            failures.push(format!(
                "{}: from_string({:?}) returned {:?} / expected {:?}",
                case.name, case.canonical, parsed, case.path
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "rows where the canonical URL round trip failed ({} rows):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// That the table has a group for every variant is guaranteed at compile time
// (`round_trip_table!`). What is checked here is "whether the declared groups actually contain
// cases" = whether each group was filled with values of the right variant rather than left empty.
// If a row is put in the wrong group, one of the two sets drifts.
#[test]
fn round_trip_cases_cover_every_declared_variant() {
    let covered: std::collections::BTreeSet<&str> = round_trip_cases()
        .iter()
        .map(|case| variant_key(&case.path))
        .collect();
    let declared: std::collections::BTreeSet<&str> =
        DECLARED_VARIANT_KEYS.iter().copied().collect();
    assert_eq!(
        covered, declared,
        "the variants covered by the table's cases must match the declared groups \
         (left = the variants derived from the actual values of the cases / right = the groups the table declared)"
    );
}

#[test]
fn round_trip_case_names_are_unique() {
    // If names are duplicated, the row cannot be identified from the failure message.
    let cases = round_trip_cases();
    let unique: std::collections::BTreeSet<&str> = cases.iter().map(|case| case.name).collect();
    assert_eq!(
        unique.len(),
        cases.len(),
        "the name in round_trip_cases() is duplicated"
    );
}

#[test]
fn test_from_string_file_url_decodes_percent_encoding() {
    // A standard percent-encoded file:// URL is decoded and becomes Physical
    assert_eq!(
        VirtualPath::from_string("file:///C:/My%20Docs"),
        VirtualPath::Physical(std::path::PathBuf::from("C:\\My Docs"))
    );
}

#[test]
fn test_from_string_accepts_scheme_and_native_forms() {
    // A native path continues to be resolved to Physical (input UX)
    assert!(matches!(
        VirtualPath::from_string("C:\\Users\\foo"),
        VirtualPath::Physical(_)
    ));
    // A file:// canonical is also resolved to Physical
    assert_eq!(
        VirtualPath::from_string("file:///C:/Users/foo"),
        VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo"))
    );
    // A shell:// canonical is resolved to Shell
    assert!(matches!(
        VirtualPath::from_string("shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        VirtualPath::Shell(_)
    ));
    // An archive:// canonical is resolved to Archive
    assert!(matches!(
        VirtualPath::from_string("archive:///C:/data.zip!/folder"),
        VirtualPath::Archive { .. }
    ));
}

#[test]
fn test_is_smb() {
    // A UNC path gives is_smb() == true
    let unc = VirtualPath::Physical(PathBuf::from("\\\\server\\share"));
    assert!(unc.is_smb());

    let unc_sub = VirtualPath::Physical(PathBuf::from("\\\\server\\share\\folder"));
    assert!(unc_sub.is_smb());

    // A local path is false
    let local = VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"));
    assert!(!local.is_smb());

    // A local root is false
    let root = VirtualPath::Physical(PathBuf::from("C:\\"));
    assert!(!root.is_smb());

    // Anything other than Physical is false
    let shell = VirtualPath::Shell("::{GUID}".to_string());
    assert!(!shell.is_smb());

    let sp = VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team".to_string(),
    };
    assert!(!sp.is_smb());
}

// ─────────────────────────────────────────────────────────────────────
// Issue #278: error-case and special-character tests for from_string /
// is_sharepoint_sharing_url
// ─────────────────────────────────────────────────────────────────────

// --- Percent-encoding ---

#[test]
fn test_from_string_encoded_slash_in_item_segment_stays_one_segment() {
    // A `%2F` inside a segment is **part of the name**, not a separator. Previously
    // `parse_sharepoint_url_parts` returned item_path as one string joined with `/`, and
    // `build_sharepoint_url` split it again with `split('/')`, so the moment it was stored, the one
    // name `File/Name.txt` was crushed into the two levels `File` + `Name.txt` (#1794).
    //
    // This test used to **pin the crushed spelling as the contract** (it asserted "`%2F` becomes a
    // real separator"). That SharePoint does not allow `/` in file names is not a reason for "the
    // stored value may point to a different location than the input URL" — a nonexistent
    // intermediate folder becomes the parent, and `file_name()` returns only the latter half of the
    // name.
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/File%2FName.txt";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result.clone() else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/File%2FName.txt",
        "`%2F` stays within one segment (it does not add a level)"
    );
    assert_eq!(
        result.file_name(),
        Some("File/Name.txt".to_string()),
        "the name is decoded as one name that contains `/`"
    );
    assert_eq!(
        result.parent(),
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
        }),
        "the parent is the library root — no nonexistent intermediate folder is inserted"
    );
}

#[test]
fn test_from_string_double_percent_encoding_idempotent() {
    // %25 (an encoded %) is not double-encoded by the decode→encode cycle (idempotent).
    // It is kept through the cycle %2520 → decode → %20 → encode → %2520.
    let url = "https://contoso.sharepoint.com/sites/Team/Docs/Report%2520Q1.xlsx";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso.sharepoint.com/sites/Team/Docs/Report%2520Q1.xlsx",
        "%2520 must remain as %2520 (idempotent double-encoding)"
    );
}

#[test]
fn test_normalize_https_url_encoded_slash_idempotent() {
    // normalize_https_url_for_input itself keeps %2F (the split is done on '/' only)
    let result = super::url_normalizer::normalize_https_url_for_input(
        "https://contoso.sharepoint.com/sites/Team/File%2FName.txt",
    );
    assert_eq!(
        result, "https://contoso.sharepoint.com/sites/Team/File%2FName.txt",
        "normalize_https_url_for_input must preserve %2F within a segment"
    );
}

// --- Japanese and CJK characters ---

#[test]
fn test_from_string_unencoded_japanese_in_sharepoint_url() {
    // A SharePoint URL containing unencoded Japanese characters is percent-encoded when stored
    let url = "https://contoso.sharepoint.com/sites/Team/共有ドキュメント";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert!(
        !stored.contains("共有"),
        "Unencoded Japanese chars must be percent-encoded in stored URL, got: {}",
        stored
    );
    // `共` = U+5171, UTF-8: E5 85 B1
    assert!(
        stored.contains("%E5%85%B1"),
        "`共` must be encoded as %E5%85%B1, got: {}",
        stored
    );
}

#[test]
fn test_from_string_already_encoded_cjk_is_idempotent() {
    // Already-encoded Japanese (%E3%83%89 = `ド`) is not double-encoded by the decode→encode cycle
    let url = "https://contoso.sharepoint.com/sites/Team/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88";
    let result = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = result else {
        panic!("Must be SharePoint, got: {:?}", result);
    };
    assert_eq!(
        stored, url,
        "Already-encoded CJK chars must not be double-encoded"
    );
}

#[test]
fn test_from_string_unencoded_japanese_in_onedrive_url() {
    // A OneDrive URL containing unencoded Japanese → percent-encoded when stored
    let url = "https://onedrive.live.com/ドキュメント/フォルダー";
    let result = VirtualPath::from_string(url);
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive, got: {:?}", result);
    };
    assert!(
        !stored.contains("ドキュメント"),
        "Japanese chars must be percent-encoded, got: {}",
        stored
    );
}

// --- Multiple query parameters ---

#[test]
fn test_from_string_multiple_query_params_id_not_first() {
    // It is parsed correctly even when the `id` parameter is not at the head
    let url = "https://contoso-my.sharepoint.com/my?ga=1&id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1&view=0";
    let result = VirtualPath::from_string(url);
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive, got: {:?}", result);
    };
    assert_eq!(
        stored, "https://contoso-my.sharepoint.com/personal/user/Documents/Folder1",
        "`id` param must be resolved even when not the first query parameter"
    );
}

#[test]
fn test_from_string_query_params_no_id_preserved() {
    // When a OneDrive URL has only query parameters other than `id`, it is stored as OneDrive with
    // the query kept even after normalize
    let url = "https://contoso-my.sharepoint.com/?foo=bar&baz=qux";
    let result = VirtualPath::from_string(url);
    assert!(
        matches!(result, VirtualPath::OneDrive { .. }),
        "Must be OneDrive, got: {:?}",
        result
    );
    // Without an id, the id is not resolved and the query is kept
    let VirtualPath::OneDrive { url: stored } = result else {
        panic!("Must be OneDrive");
    };
    assert!(
        stored.contains("foo=bar"),
        "Query param foo=bar must be preserved, got: {}",
        stored
    );
    assert!(
        stored.contains("baz=qux"),
        "Query param baz=qux must be preserved, got: {}",
        stored
    );
    // Without `id` it is not converted to a path, and the query string is left as is
    assert!(
        !stored.ends_with("foo") && !stored.ends_with("bar"),
        "URL must not be incorrectly path-resolved, got: {}",
        stored
    );
}

// --- URLs without a scheme and incomplete URLs ---

#[test]
fn test_from_string_no_scheme_is_physical() {
    // A SharePoint domain without the https:// scheme is treated as Physical
    assert!(
        matches!(
            VirtualPath::from_string("contoso.sharepoint.com/sites/Team/Docs"),
            VirtualPath::Physical(_)
        ),
        "No-scheme URL must be Physical"
    );
    // http:// (non-https) is also treated as Physical
    assert!(
        matches!(
            VirtualPath::from_string("http://contoso.sharepoint.com/sites/Team/Docs"),
            VirtualPath::Physical(_)
        ),
        "http:// URL must be Physical (only https:// is supported)"
    );
}

/// An incomplete `https://` URL (a scheme only, without a host) does not panic, and **what it
/// becomes** is also pinned (#894).
///
/// The old test (`test_from_string_incomplete_url_does_not_panic`) discarded the return value, so a
/// regression in which a scheme-only input falls through to another cloud variant stayed green.
/// The host-only input is covered by `test_from_string_sharepoint_host_only_is_sharepoint`.
#[test]
fn test_from_string_scheme_only_url_is_physical() {
    // A scheme only without a host = it matches no cloud, so it falls to Physical.
    let scheme_only = VirtualPath::from_string("https://");
    assert!(
        matches!(scheme_only, VirtualPath::Physical(_)),
        "scheme-only URL must be Physical, got: {scheme_only:?}"
    );
}

#[test]
fn test_from_string_sharepoint_host_only_is_sharepoint() {
    // A SharePoint URL with only a host (no path) is treated as SharePoint
    let result = VirtualPath::from_string("https://contoso.sharepoint.com");
    assert!(
        matches!(result, VirtualPath::SharePoint { .. }),
        "SharePoint host-only URL must be SharePoint variant, got: {:?}",
        result
    );
}

// ─────────────────────────────────────────────────────────────────────
// Issue #279: boundary-value tests of parent() for the root inside an Archive and OneDrive sharing
// links
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_parent_archive_root_level_file() {
    // From a file directly under the root, parent() returns the Archive root (internal_path is
    // empty)
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("file.txt"),
    };
    assert_eq!(
        a.parent(),
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::new(),
        }),
        "parent() of a file directly under the root returns the Archive root"
    );
}

#[test]
fn test_parent_archive_dot_internal_path() {
    // internal_path = "." is treated like the root, and the Physical parent folder is returned
    let a = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
        internal_path: PathBuf::from("."),
    };
    assert_eq!(
        a.parent(),
        Some(VirtualPath::Physical(PathBuf::from("C:\\"))),
        "internal_path='.' is treated as the Archive root just like empty, and returns the Physical parent"
    );
}

/// The archive root predicate is true only when `internal_path` is empty or `"."` (#2174).
/// `Physical`, a subfolder inside an archive, and `"x/in.zip"`, which points at the inner archive
/// of a nested archive, are false.
#[test]
fn is_archive_root_is_true_only_for_the_empty_or_dot_internal_path() {
    let outer = || Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip")));

    // True: the archive root (empty / ".")
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::new(),
        }
        .is_archive_root()
    );
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("."),
        }
        .is_archive_root()
    );
    // The root of a nested archive is also true
    assert!(
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: outer(),
                internal_path: PathBuf::from("x/in.zip"),
            }),
            internal_path: PathBuf::new(),
        }
        .is_archive_root()
    );

    // False: a subfolder inside an archive
    assert!(
        !VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
            internal_path: PathBuf::from("sub"),
        }
        .is_archive_root()
    );
    // False: the outer path that points at the inner archive "as an item" (internal_path is
    // neither empty nor ".")
    assert!(
        !VirtualPath::Archive {
            archive_path: outer(),
            internal_path: PathBuf::from("x/in.zip"),
        }
        .is_archive_root()
    );
    // False: not an Archive
    assert!(!VirtualPath::Physical(PathBuf::from("C:\\data.zip")).is_archive_root());
}

/// `parent()` leaves the archive only at a place where `is_archive_root()` is true (#2174).
/// It fails under a mutation in which the predicate and the Archive branch of `parent()` hold
/// separate judgments — for example only one of them stops looking at `"."`.
#[test]
fn parent_leaves_the_archive_exactly_where_is_archive_root_says() {
    fn leaves_archive(p: &VirtualPath) -> bool {
        let VirtualPath::Archive { archive_path, .. } = p else {
            panic!("test only feeds Archive paths");
        };
        match p.parent() {
            None => false,
            Some(VirtualPath::Archive {
                archive_path: parent_archive_path,
                ..
            }) => parent_archive_path != *archive_path,
            Some(_) => true,
        }
    }

    // The series of a physical archive
    let physical_archive = || Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip")));
    for internal in ["a/b.txt", "a", "", "."] {
        let p = VirtualPath::Archive {
            archive_path: physical_archive(),
            internal_path: PathBuf::from(internal),
        };
        assert_eq!(
            p.is_archive_root(),
            leaves_archive(&p),
            "with internal_path={internal:?}, is_archive_root() and the escape judgment of parent() disagree"
        );
    }

    // The series of a nested archive
    let nested_archive = || {
        Box::new(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip"))),
            internal_path: PathBuf::from("x/in.zip"),
        })
    };
    for internal in ["sub/f.txt", "sub", "", "."] {
        let p = VirtualPath::Archive {
            archive_path: nested_archive(),
            internal_path: PathBuf::from(internal),
        };
        assert_eq!(
            p.is_archive_root(),
            leaves_archive(&p),
            "inside a nested archive with internal_path={internal:?}, is_archive_root() and the escape judgment of parent() disagree"
        );
    }

    // Pinning the value: parent() of the archive root exits to the physical parent folder
    assert_eq!(
        VirtualPath::Archive {
            archive_path: physical_archive(),
            internal_path: PathBuf::new(),
        }
        .parent(),
        Some(VirtualPath::Physical(PathBuf::from("C:\\"))),
    );
    // Pinning the value: parent() of the root of a nested archive exits to a folder inside the
    // parent archive
    assert_eq!(
        VirtualPath::Archive {
            archive_path: nested_archive(),
            internal_path: PathBuf::new(),
        }
        .parent(),
        Some(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\o.zip"))),
            internal_path: PathBuf::from("x"),
        }),
    );
}

#[test]
fn test_parent_physical_drive_root() {
    // parent() of C:\ returns the "drives" section (drives://, #656), not None
    // → guarantees that back navigation does not stop at the drive root and can move to the drive
    // list
    let drive_root = VirtualPath::Physical(PathBuf::from("C:\\"));
    let parent = drive_root.parent();
    assert_eq!(
        parent,
        Some(VirtualPath::Physical(PathBuf::from("drives://"))),
        "parent() of C:\\ returns the drives:// section"
    );
    // You cannot go up from drives:// (no infinite loop)
    assert_eq!(
        parent.unwrap().parent(),
        None,
        "parent() of drives:// is None"
    );
}

// #658: parent() of the share root of a WSL distribution is the "WSL" section.
#[test]
fn test_parent_wsl_distribution_share_root() {
    let wsl_section = VirtualPath::Physical(PathBuf::from("wsl://"));
    // `Path::parent()` returns None for a UNC share root, so without a countermeasure it would fall
    // into the same branch as directly under a drive and `drives://` would be returned. With either
    // the new or the old prefix, it connects to the WSL section.
    for raw in [r"\\wsl.localhost\Ubuntu", r"\\wsl$\Ubuntu-24.04"] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(wsl_section.clone()),
            "parent() of {raw} is the wsl:// section"
        );
    }
    // Below the share root it is the directory one level up as usual (it does not jump to the
    // section).
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\wsl.localhost\Ubuntu\home")).parent(),
        Some(VirtualPath::Physical(PathBuf::from(
            r"\\wsl.localhost\Ubuntu"
        ))),
    );
}

/// #1489 (replaces #2107): The parent of a general UNC share root (`\\server\share`) is the server
/// `\\server` that holds that share.
///
/// In #2107 there was no parent, to avoid the regression of treating an absolute path for which
/// `Path::parent()` returns `None` as directly under a drive and returning `drives://` (a "false
/// hierarchy" that contains only drive letters). Now that the share list of a server exists, the
/// parent is the server, not `drives://`.
#[test]
fn parent_of_unc_share_root_is_its_server() {
    for (raw, server) in [
        (r"\\server\share", r"\\server"),
        (r"\\server\share\", r"\\server"),
        ("//server/share", r"\\server"),
        (r"\\サーバー\共有", r"\\サーバー"),
        (r"\\?\UNC\server\share", r"\\server"),
    ] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(VirtualPath::Physical(PathBuf::from(server))),
            "parent() of {raw} is the server {server} (not drives://)"
        );
    }
    // Below the share root it is the directory one level up as usual.
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\server\share\folder")).parent(),
        Some(VirtualPath::Physical(PathBuf::from(r"\\server\share\"))),
        "parent() below the share root is the share root itself"
    );
    // Regression check: directly under a drive it is the drives:// section as before.
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\")).parent(),
        Some(VirtualPath::Physical(PathBuf::from("drives://"))),
        "parent() of C:\\ is the drives:// section as before"
    );
}

/// #1489: The parent of a server-only `\\server` is the shell "Network" node at the end of the
/// tree.
#[test]
fn parent_of_server_root_is_network_node() {
    for raw in [r"\\server", r"\\server\", "//server", r"\\サーバー"] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw)).parent(),
            Some(VirtualPath::Shell(
                super::NETWORK_SHELL_PARSING_NAME.to_string()
            )),
            "parent() of {raw} is the Network node"
        );
    }
}

/// #1489: The parent of a WSL distribution share root is not taken over by the new parent (the
/// server) of a general UNC share root and stays the `wsl://` section (detecting a regression in
/// the order of judgments).
#[test]
fn wsl_distro_root_parent_still_wsl_section() {
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"\\wsl.localhost\Ubuntu")).parent(),
        Some(VirtualPath::Physical(PathBuf::from("wsl://"))),
        "parent() of a WSL distribution share root is the wsl:// section"
    );
}

/// #1489: `file_name()` of `\\server` is the host name (which `Path::file_name()` already
/// returns).
#[test]
fn file_name_of_server_root_is_host() {
    for (raw, host) in [(r"\\server", "server"), (r"\\サーバー", "サーバー")] {
        assert_eq!(
            VirtualPath::Physical(PathBuf::from(raw))
                .file_name()
                .as_deref(),
            Some(host),
            "{raw}"
        );
    }
}

/// #2107: `file_name()` of a general UNC share root is `None`, the same as `C:\`.
///
/// The consuming side falls back to `address_bar_path()` when it is `None`, so a different spelling
/// such as `server\share` is not created here.
#[test]
fn test_file_name_unc_share_root_is_none_like_a_drive_root() {
    for raw in [r"\\server\share", r"\\server\share\"] {
        let vp = VirtualPath::Physical(PathBuf::from(raw));
        assert_eq!(vp.file_name(), None, "file_name() of {raw} is None");
        assert_eq!(
            vp.address_bar_path(),
            r"\\server\share",
            "address_bar_path() of {raw} drops the trailing \\ and gives \\\\server\\share"
        );
    }
    // Contrast: for a drive root too, file_name() is None, and address_bar_path() keeps the
    // trailing \.
    let drive_root = VirtualPath::Physical(PathBuf::from(r"C:\"));
    assert_eq!(drive_root.file_name(), None, "file_name() of C:\\ is None");
    assert_eq!(
        drive_root.address_bar_path(),
        r"C:\",
        "address_bar_path() of C:\\ keeps the trailing \\"
    );
}

/// A Business-form sharing link (`/:f:/g/`) has **no parent** (#1796).
///
/// This test used to pin, "by exact match", that `parent()` returns
/// `%3Af%3A/g/personal/user_contoso_com`. **That copied a defect down as a contract**, and the
/// returned value was a URL that could neither be opened nor distinguished from a sharing link
/// (`:f:` is neither a library name nor a folder name, and the `?e=…` token is also dropped).
#[test]
fn test_parent_onedrive_business_sharing_link_nested() {
    let od = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/:f:/g/personal/user_contoso_com/AbCdEfGh"
            .to_string(),
    };
    assert_eq!(
        od.parent(),
        None,
        "a Business sharing link is an opaque locator, so it has no upper level"
    );
}

#[test]
fn test_parent_onedrive_business_sharing_link_boundary() {
    // In the Business form, when segments.len() == 3, parent() returns None
    // (the Business root threshold = 3)
    let od_at_threshold = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    };
    assert_eq!(
        od_at_threshold.parent(),
        None,
        "Business OneDrive: with 3 segments parent() is None (the root)"
    );

    // With 4 segments there is still a parent
    let od_above_threshold = VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder"
            .to_string(),
    };
    assert!(
        od_above_threshold.parent().is_some(),
        "Business OneDrive: with 4 segments parent() is Some"
    );
}

// --- is_sharepoint_sharing_url: boundary values ---

#[test]
fn test_is_sharepoint_sharing_url_various_type_prefixes() {
    // The prefixes of the various file types (:u:, :w:, :x:, :p:, :b:) are all judged to be sharing links
    let sharing_urls = [
        "https://contoso.sharepoint.com/:f:/s/Team/AbCdEfGhIj?e=xxxx", // folder
        "https://contoso.sharepoint.com/:u:/s/Team/AbCdEfGhIj?e=xxxx", // file
        "https://contoso.sharepoint.com/:b:/s/Team/AbCdEfGhIj?e=xxxx", // OneNote
        "https://contoso.sharepoint.com/:w:/s/Team/AbCdEfGhIj?e=xxxx", // Word
        "https://contoso.sharepoint.com/:x:/s/Team/AbCdEfGhIj?e=xxxx", // Excel
        "https://contoso.sharepoint.com/:p:/s/Team/AbCdEfGhIj?e=xxxx", // PowerPoint
        "https://contoso-my.sharepoint.com/:f:/g/personal/user/AbCd",  // personal OneDrive
        "https://1drv.ms/f/c/abc123def456",                            // short link
    ];
    for url in &sharing_urls {
        assert!(
            VirtualPath::is_sharepoint_sharing_url(url),
            "Must be recognized as sharing URL: {}",
            url
        );
    }
}

#[test]
fn test_is_sharepoint_sharing_url_false_cases() {
    // A URL that is not a sharing link returns false
    let non_sharing = [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        "https://contoso.sharepoint.com/sites/:Team/Docs", // has /: but no :/s/
        "https://contoso.sharepoint.com/:f:/r/Team/AbCdEf", // :/r/ is unsupported
        "https://contoso-my.sharepoint.com/personal/user/Documents",
        "C:\\local\\path",
        "",
    ];
    for url in &non_sharing {
        assert!(
            !VirtualPath::is_sharepoint_sharing_url(url),
            "Must NOT be recognized as sharing URL: {}",
            url
        );
    }
}

/// **A short link is judged by the host** (PR #1814 review P2).
///
/// `1drv.ms` is a **spelling that can really exist as an item name** in OneDrive / SharePoint, so
/// picking it up by substring would treat an ordinary folder as a sharing link. In measurement,
/// `parent()` became `None` and `is_root_location()` became true, the breadcrumbs were cut off
/// halfway and "Up" disappeared, and the source root guard of #1164 was also triggered.
///
/// The structural marker side (`/:f:/s/`) has no such hole — `:` is a character that cannot be
/// used in an item name, so it does not collide with names. What is bound here is only the host
/// judgment side.
#[test]
fn only_the_1drv_ms_host_is_a_short_sharing_link() {
    for url in [
        "https://1drv.ms/f/s!abcd?e=xyz",
        "https://1drv.ms/f/c/abc123def456",
        // The case of the host is ignored, following the URL convention.
        "https://1DRV.MS/f/s!abcd",
    ] {
        assert!(
            VirtualPath::is_onedrive_short_link(url),
            "short link: {url}"
        );
        assert!(
            VirtualPath::is_sharepoint_sharing_url(url),
            "sharing link: {url}"
        );
    }

    for url in [
        // A folder named `1drv.ms`. This is the original defect.
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms/Sub",
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms",
        "https://contoso.sharepoint.com/sites/Team/Docs/1drv.ms/Sub",
        // The same when it appears in a query value.
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub?src=1drv.ms",
        // A subdomain or a suffix of another host is not a short link.
        "https://evil.example.com/1drv.ms/x",
        "https://not1drv.ms/f/abc",
    ] {
        assert!(
            !VirtualPath::is_onedrive_short_link(url),
            "not a short link: {url}"
        );
        assert!(
            !VirtualPath::is_sharepoint_sharing_url(url),
            "not a sharing link: {url}"
        );
    }

    // **The defect can be called closed only once the verbs are looked at too.** If only the
    // predicate is fixed and the behavior at the merge point is not looked at, a mix-up of
    // `parent()` / `is_root_location()` is missed.
    let named = VirtualPath::from_string(
        "https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms/Sub",
    );
    assert!(!named.is_opaque_sharing_location());
    assert_eq!(
        named.parent().map(|p| p.to_canonical_url()),
        Some("https://contoso-my.sharepoint.com/personal/u/Documents/1drv.ms".to_string()),
        "the parent of a folder named `1drv.ms` is one level up as before"
    );
    assert!(
        !named.is_root_location(),
        "an ordinary item must not be treated as a root (= a target of the source guard)"
    );
}

#[test]
fn test_from_string_sharing_link_various_prefixes_stored_as_is() {
    // Sharing links with various prefixes are stored as is, with normalization skipped
    let urls = [
        "https://contoso.sharepoint.com/:u:/s/Team/AbCdEfGhIj?e=xxxx",
        "https://contoso.sharepoint.com/:w:/s/Team/AbCdEfGhIj?e=xxxx",
        "https://contoso.sharepoint.com/:x:/s/Team/AbCdEfGhIj?e=xxxx",
    ];
    for url in &urls {
        let result = VirtualPath::from_string(url);
        let VirtualPath::SharePoint { url: stored } = result else {
            panic!("Must be SharePoint for: {}", url);
        };
        assert_eq!(
            &stored, url,
            "Sharing link must be stored as-is without normalization"
        );
    }
}

// ─── parse_sharepoint_url_parts decoding tests ─────────────────────────────

#[test]
fn test_parse_sharepoint_url_parts_decodes_default_site_library() {
    // The library name of the default site (without /sites/) is decoded
    let (site_url, library, item_segments) =
        VirtualPath::parse_sharepoint_url_parts("https://tenant.sharepoint.com/Shared%20Documents")
            .expect("Should parse");
    assert_eq!(site_url, "tenant.sharepoint.com");
    assert_eq!(library, "Shared Documents", "library must be decoded");
    assert!(item_segments.is_empty());
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_normal_site_library() {
    // The library name of an ordinary site is decoded
    let (site_url, library, item_segments) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
    )
    .expect("Should parse");
    assert_eq!(site_url, "contoso.sharepoint.com/sites/Team");
    assert_eq!(library, "Shared Documents", "library must be decoded");
    assert!(item_segments.is_empty());
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_item_path() {
    // The segments of the item path are decoded too
    let (_, library, item_segments) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Report.xlsx",
    )
    .expect("Should parse");
    assert_eq!(library, "Shared Documents");
    assert_eq!(
        item_segments,
        vec!["My Report.xlsx".to_string()],
        "item segments must be decoded"
    );
}

#[test]
fn test_parse_sharepoint_url_parts_decodes_site_name() {
    // It is decoded when the site name contains a space too
    let (site_url, _, _) = VirtualPath::parse_sharepoint_url_parts(
        "https://contoso.sharepoint.com/sites/Team%20Site/Documents",
    )
    .expect("Should parse");
    assert_eq!(
        site_url, "contoso.sharepoint.com/sites/Team Site",
        "site_url must be decoded"
    );
}

// ─── #1794: a `/` (`%2F`) contained in an item name does not turn into a hierarchy ──────────
//
// The location treats "the segment sequence as the truth". The moment it is made into one string
// joined with `/`, the one name `a/b` and the two levels `a` + `b` are crushed into the same
// string, and cannot be split back when written back (the same type as #1645).
//
// SharePoint / OneDrive do not allow `/` in names, so the entry points where this spelling appears
// are limited to typing or pasting a URL by hand and a webUrl copied from outside. Even so, **the
// stored value pointing to a different location than the input URL** is a defect: a nonexistent
// intermediate folder becomes the parent, and `file_name()` returns only the latter half of the
// name.

/// In all 3 site forms of SharePoint, a `%2F` at the item position stays within one segment.
///
/// The library name position had been kept all along, because `urlencoding::encode(library)` works
/// on a single value — the contrast that **only the item position was broken** is pinned in this
/// same single test.
#[test]
fn test_sharepoint_encoded_slash_stays_in_one_item_segment_for_all_site_forms() {
    for (url, expected_parent) in [
        // Ordinary site (/sites/)
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        ),
        // Team site (/teams/)
        (
            "https://contoso.sharepoint.com/teams/Group/Docs/a%2Fb",
            "https://contoso.sharepoint.com/teams/Group/Docs",
        ),
        // Default site (no structural segment)
        (
            "https://contoso.sharepoint.com/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/Shared%20Documents",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::SharePoint {
                url: url.to_string()
            },
            "the stored value points to the same location as the input URL: {url}"
        );
        assert_eq!(
            vp.file_name(),
            Some("a/b".to_string()),
            "the name is the whole `a/b`: {url}"
        );
        assert_eq!(
            vp.parent(),
            Some(VirtualPath::SharePoint {
                url: expected_parent.to_string()
            }),
            "no nonexistent intermediate folder is inserted in the parent: {url}"
        );
    }
}

/// A `%2F` at the library position had been kept all along (the contrast). This pins that even
/// when the item side is fixed, this one does not change as collateral.
#[test]
fn test_sharepoint_encoded_slash_in_library_position_is_unchanged() {
    let vp = VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/a%2Fb");
    assert_eq!(
        vp,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/a%2Fb".to_string()
        }
    );
    assert_eq!(vp.file_name(), Some("a/b".to_string()));
    assert_eq!(vp.parent(), None, "cannot go up from the library root");
}

/// `parent()` goes up only one level at a time. Even when a name containing `%2F` is at a deep
/// position, the parent is "the folder one level above it", not the middle of the name.
#[test]
fn test_sharepoint_parent_pops_exactly_one_segment() {
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2Fb",
    );
    let parent = vp.parent().expect("there is a parent");
    assert_eq!(
        parent,
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir".to_string()
        }
    );
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string()
        }),
        "above that is the library root"
    );
    assert_eq!(
        parent.parent().and_then(|p| p.parent()),
        None,
        "there is nothing above the library root"
    );
}

/// `normalize()` (the resolution of `.` / `..`) does not split a name.
///
/// **OneDrive had the same defect** — it did `path_segs.join("/")` and then split again, so
/// `from_string` / `parent()` were unharmed but only `normalize()` crushed `a%2Fb` into 2 levels.
/// The Issue named only SharePoint, but holding the rule in 2 places means only one gets fixed
/// (#1753).
#[test]
fn test_normalize_keeps_encoded_slash_in_one_segment() {
    for url in [
        // SharePoint (ordinary site / default site)
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
        "https://contoso.sharepoint.com/Shared%20Documents/a%2Fb",
        // OneDrive for Business / Consumer
        "https://contoso-my.sharepoint.com/personal/u_contoso_com/Documents/a%2Fb",
        "https://onedrive.live.com/Documents/a%2Fb",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.normalize(),
            vp,
            "normalize() does not change the location: {url}"
        );
    }
}

/// `..` is judged on **the whole of one segment**. If a `/` inside a name were split as a
/// separator, a name like `a%2F..` would turn into an "instruction to go up to the parent of `a`".
#[test]
fn test_normalize_resolves_dotdot_without_splitting_names() {
    // A plain `..` (one that appears as a segment) is resolved.
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/../Other",
    );
    assert_eq!(
        vp.normalize(),
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Other".to_string()
        }
    );

    // A `/..` inside a name is not subject to resolution — it remains as one name.
    let vp = VirtualPath::from_string(
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2F..",
    );
    assert_eq!(
        vp.normalize(),
        VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2F.."
                .to_string()
        },
        "`a/..` is one name, not an instruction to go up"
    );
}

/// The pair of join / split at the FS boundary ([`VirtualPath::join_sharepoint_item_path`] /
/// [`VirtualPath::split_sharepoint_item_path`]).
///
/// **At the boundary, the joined notation is the truth** (the API path of Graph is separated by
/// `/`). Accordingly, this is not a bijection — a name containing `/` is split at the boundary.
/// That is pinned as a contract, not as an oversight, so that it is not mixed up with the domain
/// side (where the segment sequence is the truth).
///
/// Note that a name containing `/` never actually reaches the boundary.
/// `graph_filesystem::reject_name_containing_a_separator` rejects it at the entry that obtains the
/// `Ctx`, and without it `…/a%2Fb` would become an **alias** of an existing `a/b` hierarchy (PR
/// #1816 review P1). What is pinned here is "how it breaks without the gate" = the reason the gate
/// is needed.
#[test]
fn test_sharepoint_item_path_boundary_join_split_pair() {
    // A name that does not contain `/` round-trips.
    let segments = vec!["Dir".to_string(), "My Report.xlsx".to_string()];
    let joined = VirtualPath::join_sharepoint_item_path(&segments);
    assert_eq!(joined, "Dir/My Report.xlsx");
    assert_eq!(VirtualPath::split_sharepoint_item_path(&joined), segments);

    // An empty sequence goes to an empty string (= the library root), and the reverse too.
    assert_eq!(VirtualPath::join_sharepoint_item_path(&[]), "");
    assert!(VirtualPath::split_sharepoint_item_path("").is_empty());

    // Empty segments are dropped (even a join with a leading `/` yields the same sequence).
    assert_eq!(
        VirtualPath::split_sharepoint_item_path("/Dir//Sub/"),
        vec!["Dir".to_string(), "Sub".to_string()]
    );

    // A name containing `/` is split at the boundary — this explicitly pins that **only here is it
    // so**.
    assert_eq!(
        VirtualPath::split_sharepoint_item_path(&VirtualPath::join_sharepoint_item_path(&[
            "a/b".to_string()
        ])),
        vec!["a".to_string(), "b".to_string()],
        "the joined notation at the boundary cannot express a name containing `/` (accepted because the server cannot return such a name)"
    );
}

/// `build_sharepoint_url` accepts a segment sequence and keeps a `/` inside a name as `%2F` within
/// one segment.
#[test]
fn test_build_sharepoint_url_encodes_slash_inside_a_segment() {
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            "contoso.sharepoint.com/sites/Team",
            "Shared Documents",
            &["a/b".to_string()]
        ),
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb"
    );
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            "contoso.sharepoint.com/sites/Team",
            "Shared Documents",
            &["a".to_string(), "b".to_string()]
        ),
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a/b",
        "2 levels stay 2 levels — it becomes a different URL from the 1 segment above"
    );
}

// Pseudo paths (`Physical` holding a `scheme://` value) have the same shape in normalization,
// display and round-trip, so they are gathered into one table. For section roots
// (#656/#657/#658), cloud service roots (#608/#609) and site nodes, the canonical form is the input
// as is.
#[test]
fn pseudo_paths_normalize_display_and_round_trip() {
    for (raw, display) in [
        // Section roots. The display name is the English fallback (overridden with fl! in the
        // presentation layer).
        ("pinned://", "Pinned"),
        ("drives://", "Drives"),
        ("cloud://", "Cloud Drives"),
        ("sync://", "Synced folders"),
        ("wsl://", "WSL"),
        // Cloud service roots. The display is a friendly name.
        ("onedrive-root://", "OneDrive"),
        ("sharepoint-root://", "SharePoint"),
        // A SharePoint site node displays the last segment (the site name).
        (
            "sharepoint-site://contoso.sharepoint.com/sites/Team",
            "Team",
        ),
    ] {
        let root = VirtualPath::Physical(PathBuf::from(raw));

        // normalize does not fold `//` and keeps the pseudo path.
        assert_eq!(root.normalize(), root, "normalize: raw={}", raw);

        assert_eq!(
            root.address_bar_path(),
            display,
            "address_bar_path: raw={}",
            raw
        );

        // to_canonical_url passes through without turning it into file://, and from_string can
        // restore it (history round-trip).
        let canonical = root.to_canonical_url();
        assert_eq!(canonical, raw, "to_canonical_url: raw={}", raw);
        assert_eq!(
            VirtualPath::from_string(&canonical),
            root,
            "from_string: raw={}",
            raw
        );
    }
}

// #656/#657/#658: A section root has no parent (it does not fall to the `Some("")` of
// `PathBuf::parent()`). The parent of a service root / site node is checked by
// test_service_root_parents_point_to_cloud_section.
#[test]
fn section_pseudo_roots_have_no_parent() {
    for raw in ["pinned://", "drives://", "cloud://", "sync://", "wsl://"] {
        let root = VirtualPath::Physical(PathBuf::from(raw));
        assert_eq!(root.parent(), None, "parent: raw={}", raw);
    }
}

// #656: parent() of the root of each cloud service matches the section hierarchy (the tree).
#[test]
fn test_service_root_parents_point_to_cloud_section() {
    let cloud = VirtualPath::Physical(PathBuf::from("cloud://"));
    assert_eq!(
        VirtualPath::Physical(PathBuf::from("sharepoint-root://")).parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Physical(PathBuf::from("onedrive-root://")).parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(
            "sharepoint-site://contoso.sharepoint.com/sites/Team"
        ))
        .parent(),
        Some(VirtualPath::Physical(PathBuf::from("sharepoint-root://")))
    );
    assert_eq!(
        VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        }
        .parent(),
        Some(cloud.clone())
    );
    assert_eq!(
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        }
        .parent(),
        Some(cloud)
    );
}

// ─── Dropbox spelling (display is decoded / input is re-encoded, #1779) ───────────────────

/// The address bar shows **decoded segments**. If shown encoded, a folder with a Japanese name
/// would line up as `%E6%97%A5%E6%9C%AC%E8%AA%9E`.
///
/// This also pins that the canonical URL (the form that persistence and the API side read) stays
/// **encoded**. If the canonical form were decoded for display, the round trip of
/// `to_canonical_url()` → `from_string()` and the path at the FS boundary (the contract that
/// `path_display_to_url` encodes each segment) would break.
#[test]
fn dropbox_address_bar_decodes_segments_while_the_canonical_url_stays_encoded() {
    for (url, display) in [
        (
            "https://www.dropbox.com/home/My%20Work",
            "https://www.dropbox.com/home/My Work",
        ),
        (
            "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E/%E8%B3%87%E6%96%99.txt",
            "https://www.dropbox.com/home/日本語/資料.txt",
        ),
        // The root and names that need no encoding pass through.
        (
            "https://www.dropbox.com/home",
            "https://www.dropbox.com/home",
        ),
        (
            "https://www.dropbox.com/home/Work/Projects",
            "https://www.dropbox.com/home/Work/Projects",
        ),
    ] {
        let vp = VirtualPath::Dropbox {
            url: url.to_string(),
        };
        assert_eq!(vp.address_bar_path(), display, "address bar display: {url}");
        assert_eq!(
            vp.to_canonical_url(),
            url,
            "the canonical URL stays encoded: {url}"
        );
    }
}

/// **There is one spelling for the same location.** The tail of `address_bar_path()` and
/// `file_name()` match.
///
/// This is the defect of #1779 itself: the breadcrumbs (derived from `file_name()`) showed
/// `My Work`, but only the address field (derived from `address_bar_path()`) showed `My%20Work`.
/// Fixing only one side would leave two spellings, so they are bound **as a pair**. The "location"
/// column of `tag://` being blank was also caused by this mismatch (the matching guard of
/// `tag_aggregate_filesystem` was dropping it).
#[test]
fn dropbox_address_bar_and_file_name_spell_the_name_the_same_way() {
    for url in [
        "https://www.dropbox.com/home/My%20Work",
        "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E",
        "https://www.dropbox.com/home/Work/Projects",
    ] {
        let vp = VirtualPath::Dropbox {
            url: url.to_string(),
        };
        let display = vp.address_bar_path();
        let name = vp.file_name().expect("a name can be obtained");
        assert!(
            display.ends_with(&name),
            "the tail of the address bar {display:?} is spelled differently from the name {name:?}"
        );
    }
}

/// **Retyping the displayed value returns to the same location.**
///
/// The initial value for editing the address bar is `address_bar_path()` itself
/// (`status_ui_controller`), so an unchanged Enter goes through the same route as "retyping the
/// displayed value". If the display is decoded but the input side is not aligned, a **different
/// value** `Dropbox { "…/My Work" }` is born here, and tab merging (#1712), deduplication of
/// history and the match judgment against the current path all go wrong together. The display and
/// the input are closed as a pair.
///
/// It also checks that the route of retyping an encoded one (the webUrl that "Copy path" returns,
/// and saved history) falls to the same value.
#[test]
fn dropbox_input_normalizes_both_spellings_to_the_canonical_url() {
    let canonical = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/My%20Work".to_string(),
    };

    // Retyping the displayed value (decoded form)
    assert_eq!(
        VirtualPath::from_string(&canonical.address_bar_path()),
        canonical
    );
    // Retyping the canonical URL (encoded form)
    assert_eq!(
        VirtualPath::from_string(&canonical.to_canonical_url()),
        canonical
    );
    // The default value of the input (address bar history, Goto dialog) also returns to the same
    // location
    assert_eq!(
        VirtualPath::from_string(&canonical.to_input_default()),
        canonical
    );

    // The same for Japanese. Even when typed in the decoded form, it aligns to the canonical form
    // (`%E6%…`).
    let ja = VirtualPath::from_string("https://www.dropbox.com/home/日本語");
    assert_eq!(
        ja,
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
        }
    );
}

/// **The 3 characters that turn into structural delimiters (`%` / `/` / `?`) are left as `%XX`
/// inside a name** (PR #1792 review P2).
///
/// Decoding them straight through makes the conversion non-bijective, and retyping points to a
/// different location. Unlike Windows, Dropbox allows these in names (`/` is the path separator so
/// it does not actually appear, but it can appear in a URL typed or pasted by hand).
///
/// The point is that **the form with a real query added is also checked** — a pasted URL can have
/// 2 bare `?` (the one from the name and the query boundary). Only the query is dropped (#1788),
/// and the escape of the name must remain.
#[test]
fn dropbox_keeps_structural_delimiters_escaped_in_the_displayed_name() {
    // (the canonical form of the name, the expected display segment, the actual string the name
    // represents)
    for (encoded_name, displayed_name) in [
        // `?` … left bare, it turns into the query boundary
        ("What%3Fnext", "What%3Fnext"),
        // `/` … left bare, a nonexistent level is added
        ("a%2Fb", "a%2Fb"),
        // `%` … left bare, the following 2 digits are reread as another escape (`a%41b` → `aAb`)
        ("a%2541b", "a%2541b"),
    ] {
        let url = format!("https://www.dropbox.com/home/{encoded_name}");
        let vp = VirtualPath::Dropbox { url: url.clone() };
        assert_eq!(
            vp.address_bar_path(),
            format!("https://www.dropbox.com/home/{displayed_name}"),
            "display: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
        // Even in the form with 2 bare `?`, only the query boundary side is split.
        assert_eq!(
            VirtualPath::from_string(&format!("{url}?role=personal")),
            vp,
            "only the query is dropped and the escape of the name remains: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&format!("{}?role=personal", vp.address_bar_path())),
            vp,
            "the display form + query also returns to the same location: {url}"
        );
    }

    // The side that matters in daily use (whitespace, non-ASCII) is shown as is — the goal of
    // readability is not harmed.
    let ja = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E%3Fx".to_string(),
    };
    assert_eq!(
        ja.address_bar_path(),
        "https://www.dropbox.com/home/日本語%3Fx"
    );
    assert_eq!(VirtualPath::from_string(&ja.address_bar_path()), ja);
}

/// A query (`?role=…` / `?preview=…`) is a display switch of the Dropbox Web UI and **not a
/// location**, so it is dropped when stored (#1788).
///
/// While it was kept, it was read as part of the name, and `file_name()` became
/// `Work?role=personal`. What #1779 said, "if dropped, retyping points to a different location",
/// was about the asymmetric form that drops **only on the display side**; if it is dropped when
/// stored, the display has no query from the start either, and retyping returns to the same value.
#[test]
fn dropbox_drops_the_query_string_when_stored() {
    let bare = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/My%20Work".to_string(),
    };
    for pasted in [
        // A Dropbox Business URL from the browser.
        "https://www.dropbox.com/home/My%20Work?role=personal",
        // The form of re-pasting a preview deep link (#858) that we build ourselves.
        "https://www.dropbox.com/home/My%20Work?preview=a.txt",
        // Multiple parameters.
        "https://www.dropbox.com/home/My%20Work?role=personal&_tk=web",
        // The decoded spelling (the displayed value of the address bar) + a query.
        "https://www.dropbox.com/home/My Work?role=personal",
    ] {
        assert_eq!(
            VirtualPath::from_string(pasted),
            bare,
            "stored with the query dropped: {pasted}"
        );
    }

    // The query does not appear in the display either, and retyping that spelling returns to the
    // same value (keeping the pair of #1779).
    assert_eq!(
        bare.address_bar_path(),
        "https://www.dropbox.com/home/My Work"
    );
    assert_eq!(VirtualPath::from_string(&bare.address_bar_path()), bare);

    // The root (`/home?role=…`) is the same.
    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home?role=personal"),
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string()
        }
    );
}

/// Until the query was dropped, the name, the API path, the root judgment and `join` all read the
/// query as a name (the 4 points measured in #1788). If the dropping side is removed, all 4 turn
/// red at once.
#[test]
fn dropbox_query_does_not_leak_into_name_root_or_children() {
    let vp = VirtualPath::from_string("https://www.dropbox.com/home/Work?role=personal");

    // The name shown in the list, tabs and breadcrumbs.
    assert_eq!(vp.file_name().as_deref(), Some("Work"));
    // The path sent to the Dropbox API (the stored form that `url_to_api_path` on the FS side
    // looks at).
    assert_eq!(vp.to_canonical_url(), "https://www.dropbox.com/home/Work");
    // A child is attached after the name (not after the query).
    assert_eq!(
        vp.expect_join("a.txt").to_canonical_url(),
        "https://www.dropbox.com/home/Work/a.txt"
    );
    // The parent returns to the root.
    assert_eq!(
        vp.parent().map(|p| p.to_canonical_url()),
        Some("https://www.dropbox.com/home".to_string())
    );
    assert!(!vp.is_root_location(), "`/home/Work` is 1 item");

    // The root cannot be a transfer source (#1164). The judgment must not slip even when pasted
    // with a query.
    let root = VirtualPath::from_string("https://www.dropbox.com/home?role=personal");
    assert!(root.is_root_location(), "`/home?role=…` is also the root");
    assert_eq!(root.file_name().as_deref(), Some("Dropbox"));
}

/// The host part and the root URL point to the same single host (#1800).
///
/// The entry point looks at these two separately to fold a host-only URL into the root. If only one
/// is rewritten, "the judgment that folds into the root" and "the judgment of whether it is under
/// `/home`" would look at different hosts.
#[test]
fn dropbox_home_url_is_the_host_plus_home() {
    assert_eq!(
        crate::domain::virtual_path::DROPBOX_HOME_URL,
        format!("{}/home", crate::domain::virtual_path::DROPBOX_HOST_URL)
    );
}

/// A Dropbox sharing link is accepted **as the spelling that was pasted** (#1806).
///
/// `rlkey` is "part of the link" — if dropped, the link does not hold on the Dropbox side. This is
/// the **exact opposite treatment** of dropping, when stored, the query under `/home` (`?role=…` /
/// `?preview=…`), which does not represent a location (#1788), and the routes are split under the
/// same `dropbox.com` host. It is the same reason that the sharing links of SharePoint / OneDrive
/// are not passed through `normalize_https_url_for_input`.
///
/// The display (address bar) must also be an identity mapping as a pair, or it does not
/// round-trip. Decoding turns `A%23B` into `A#B`, and retyping makes `#` a fragment boundary, so
/// the query including `rlkey` is no longer a query.
#[test]
fn dropbox_sharing_links_are_stored_verbatim() {
    for url in [
        // The current format obtained with the browser's "Copy link" (folder / file).
        "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0",
        "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k2&dl=0",
        // The old format (file / folder).
        "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        "https://www.dropbox.com/sh/hij012/AAB?dl=0",
        // No query, and **a form containing already-encoded ordinary characters**. An example whose
        // tail is only an opaque token passes through even if the splitting or decoding is wrong
        // (the lesson of #1793).
        "https://www.dropbox.com/scl/fo/def456/A%23B",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::Dropbox {
                url: url.to_string()
            },
            "a sharing link is stored without changing even one character: {url}"
        );
        assert!(vp.is_opaque_sharing_location(), "opaque locator: {url}");
        // Display → retyping returns to the same value (round trip).
        assert_eq!(
            vp.address_bar_path(),
            url,
            "the display is also an identity mapping: {url}"
        );
        assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
        assert_eq!(
            vp.to_canonical_url(),
            url,
            "the canonical URL is also identity: {url}"
        );
    }
}

/// Which spellings are called a Dropbox sharing link (#1806).
///
/// **The domain and the FS boundary share this one.** If held separately, there would be a mismatch
/// where the FS throws a URL that the domain reads as an "ordinary item" into sharing link
/// resolution (the same type as PR #1814 review P2).
#[test]
fn dropbox_sharing_link_spellings() {
    for url in [
        "https://www.dropbox.com/scl/fi/abc/x.txt",
        "https://www.dropbox.com/scl/fo/abc/AAA",
        "https://www.dropbox.com/scl/fo/abc/AAA?rlkey=k&dl=0",
        "https://www.dropbox.com/s/abc/x.txt",
        "https://www.dropbox.com/sh/abc/AAB",
    ] {
        assert!(
            VirtualPath::is_dropbox_sharing_url(url),
            "accepted as a sharing link: {url}"
        );
    }
    for url in [
        // An ordinary location. **It does not collide even if a folder named `s` / `scl` really
        // exists** — the user's folders always come under `/home`.
        "https://www.dropbox.com/home/Work",
        "https://www.dropbox.com/home/s/x.txt",
        "https://www.dropbox.com/home/scl/fo/AAA",
        "https://www.dropbox.com/home",
        // Even under `/scl/`, anything other than `fi` / `fo` is not a location that can be opened
        // (Paper and the like).
        "https://www.dropbox.com/scl/pr/abc/paper",
        "https://www.dropbox.com/scl",
        // A spelling whose first segment is **merely similar**.
        "https://www.dropbox.com/scloud/abc",
        "https://www.dropbox.com/shared/abc",
        "https://www.dropbox.com/login",
        // A host only / another host.
        "https://www.dropbox.com",
        "https://www.dropbox.com/",
        "https://dropbox.com/s/abc/x.txt",
        "https://example.com/s/abc/x.txt",
    ] {
        assert!(
            !VirtualPath::is_dropbox_sharing_url(url),
            "not a sharing link: {url}"
        );
    }
}

/// Even for a dropbox.com URL, **anything that is neither under `/home` nor a sharing link is not
/// a Dropbox location** (#1800 / #1806).
///
/// When it was accepted by a prefix match alone, pasting a sharing link showed **the contents of
/// the account root** in the list with neither an error nor a warning (because `url_to_api_path`
/// on the FS side returned an empty string = the root specification of the Dropbox API when it
/// could not strip `/home`). In the control build on the real machine it was **indistinguishable
/// from having opened the root** — the list, the breadcrumbs and the tab were all "the Dropbox
/// root" itself, and no warning appeared. That is, to the user it looked as if the contents of the
/// sharing link had been opened.
///
/// Since #1806, sharing links are **resolved and opened**, so those are the responsibility of
/// [`dropbox_sharing_links_are_stored_verbatim`]. What remains here is "dropbox.com pages that have
/// no resolution target"; if not accepted, they stay `Physical`, fall to the fallback at the end,
/// and `UnsupportedSchemeProvider` stops with "this URL cannot be opened" (#1302).
#[test]
fn dropbox_urls_outside_home_are_not_dropbox_locations() {
    for url in [
        // An arbitrary page on dropbox.com.
        "https://www.dropbox.com/login",
        "https://www.dropbox.com/h",
        // A spelling **similar to** a sharing link. Under `/scl/`, only `fi` / `fo` are sharing
        // links, and Paper (`/scl/pr/`) and the like are not locations that can be opened (#1806).
        // If this is loosened, a spelling that cannot be resolved would be accepted as `Dropbox`.
        "https://www.dropbox.com/scl/pr/abc123/paper",
        // **Next to** `/home`. Without a boundary on the prefix, it becomes an API path without a
        // leading slash, `work/x` (what remains after stripping `/home` is sent as is).
        "https://www.dropbox.com/homework/x",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp,
            VirtualPath::Physical(std::path::PathBuf::from(url)),
            "a dropbox.com URL that is not under `/home` must not become Dropbox: {url}"
        );
        // The transfer source guard of #1164 leans toward **the safe side**. While it was accepted,
        // it was judged as "a `Dropbox` that effectively points to the root but does not match
        // `…/home`, so 1 item", and the account root could be made a transfer source. A
        // `scheme://` of `Physical` is treated wholesale as a pseudo root, so where it is rejected
        // it settles on "not an item" = cannot be made a transfer source.
        assert!(
            vp.is_root_location(),
            "a value that effectively points to the root must not become a transfer source as 1 item: {url}"
        );
    }
}

/// The spellings of the root are **folded into one when stored** (#1800).
///
/// `…/home/` (a trailing slash) and a host-only URL are values that "point to the root but do not
/// match `…/home`", and the sides reading them as values all went wrong — the API path was `/`
/// (Dropbox accepts the root only as an empty string), `file_name()` was `"home"`, and
/// `is_root_location()` was false so the transfer source guard of #1164 was bypassed. Fixing the
/// reading sides individually would bring back misses as many times as there are entry points, so,
/// like the query dropping of #1788, it is folded at the one point of the entry.
#[test]
fn dropbox_root_spellings_collapse_to_the_home_url() {
    let root = VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home".to_string(),
    };
    for spelling in [
        "https://www.dropbox.com/home",
        // A trailing slash.
        "https://www.dropbox.com/home/",
        // A host only (a Dropbox bookmark saved in a `.url` shortcut has this form).
        "https://www.dropbox.com/",
        "https://www.dropbox.com",
        // A combination with a query (#1788).
        "https://www.dropbox.com/home/?role=personal",
    ] {
        let vp = VirtualPath::from_string(spelling);
        assert_eq!(
            vp, root,
            "other spellings of the root fold into `…/home`: {spelling}"
        );
        assert!(
            vp.is_root_location(),
            "the root judgment takes effect: {spelling}"
        );
        assert_eq!(
            vp.file_name().as_deref(),
            Some("Dropbox"),
            "the tab name must not turn into \"home\": {spelling}"
        );
    }

    // A trailing slash on an item also aligns to the same location (`…/Work/` and `…/Work` are not
    // treated as different things).
    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home/Work/"),
        VirtualPath::from_string("https://www.dropbox.com/home/Work")
    );
}

/// **SharePoint / OneDrive also leave the 3 characters that turn into structural delimiters (`%` /
/// `/` / `?`) as `%XX`** (#1793. The same rule as #1779 of Dropbox).
///
/// Previously only these 2 variants were rebuilt with `url::Url`, and decoding passed straight
/// through. The reader (`normalize_https_url_for_input`) reads these 3 characters as structural
/// delimiters, so left bare, **retyping the displayed value points to a different location**. The
/// initial value for editing the address bar is `address_bar_path()` itself
/// (`status_ui_controller`), so a user steps on it with an unchanged Enter without editing
/// anything.
///
/// `%2F` looks safe because `path_segments()` does not split the segment, but **it only does not
/// split; the decoding still leaves it bare** — before the fix `a%2Fb` was displayed as `a/b`, and
/// retyping added a nonexistent level.
#[test]
fn onedrive_and_sharepoint_keep_structural_delimiters_escaped_in_the_displayed_name() {
    // (stored value, expected display). The display is "only the 3 characters as `%XX`, the rest
    // decoded".
    for (url, display) in [
        // ── OneDrive (personal site)
        // `?` … left bare, `next` turns into a query
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
        ),
        // `%` … left bare, the following 2 digits are reread as another escape (`a%41b` → `aAb`)
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2541b",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2541b",
        ),
        // `/` … left bare, a nonexistent level is added
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
        ),
        // ── SharePoint (site + library). Whitespace in the library name is decoded, and only
        //    the 3 characters on the name side remain as `%XX`.
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/What%3Fnext",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/What%3Fnext",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2541b",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/a%2541b",
        ),
        // The `%2F` of SharePoint is checked at both the library name position and the item
        // position. Previously only the item side was flattened into `a/b` at the time of
        // `from_string`, so only the library name position could be placed here (resolved in
        // #1794).
        (
            "https://contoso.sharepoint.com/sites/Team/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/a%2Fb",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/a%2Fb",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "address bar display: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }

    // The side that matters in daily use (whitespace, non-ASCII, `#`) is shown as is — the goal of
    // readability is not harmed.
    for (url, display) in [
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/%E6%97%A5%E6%9C%AC%E8%AA%9E",
            "https://contoso-my.sharepoint.com/personal/u/Documents/日本語",
        ),
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/a%23b",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a#b",
        ),
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Work",
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/My Work",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "address bar display: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }
}

/// **A query is not a name, so it is not dropped in the display either** (#1793).
///
/// Before the fix, only SharePoint / OneDrive were rebuilt with `url::Url`, and the query vanished
/// along with it. **A sharing link has its token in the query** (`/:f:/s/…?e=…`,
/// `1drv.ms/f/s!…?e=…`), so retyping the displayed value yields a link that lost its token. A
/// sharing link is stored raw, skipping the normalization of `from_string` (so as not to break
/// `:f:`), so **only the display was breaking the round trip**. That the display of a sharing link
/// does not even decode (is an identity mapping) is bound as a pair by
/// [`sharepoint_sharing_links_are_displayed_verbatim`].
///
/// Everything is built from `from_string` = **only stored values that can be reached are looked
/// at**. A SharePoint URL under a library has its query dropped at the time of `from_string`, so
/// it never takes this form in the first place.
///
/// The side that treats the query as a **name** (`file_name()` putting `?e=…` and all into the tab
/// name, `join()` attaching a child after the query) is a defect of a different line, which was
/// closed in #1795
/// ([`onedrive_and_sharepoint_do_not_read_the_query_as_part_of_the_name`]).
#[test]
fn onedrive_and_sharepoint_keep_the_query_string_through_display_and_input() {
    for (url, display) in [
        // OneDrive (personal site) keeps the query even after normalization.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
            "https://contoso-my.sharepoint.com/personal/u/Documents/My Work?role=personal",
        ),
        // A SharePoint sharing link (`?e=` is the token). Stored raw, and displayed raw.
        (
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        ),
        // A short sharing link of personal OneDrive.
        (
            "https://1drv.ms/f/s!abcd?e=xyz",
            "https://1drv.ms/f/s!abcd?e=xyz",
        ),
        // Directly under a site (no library name) does not go through the library rebuild, so the
        // query remains.
        (
            "https://contoso.sharepoint.com/sites/Team?x=1",
            "https://contoso.sharepoint.com/sites/Team?x=1",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.address_bar_path(), display, "address bar display: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }
}

/// **The display of a sharing link is also an identity mapping** (PR #1797 review P2).
///
/// `from_string` does not pass sharing links (`/:f:/s/…`, `/:f:/g/…`, `1drv.ms/…`) through
/// `normalize_https_url_for_input` and **stores them as the spelling that was pasted** — passing
/// them would break `:f:` into `%3Af%3A`, and `is_sharepoint_sharing_url` could no longer tell them
/// apart.
///
/// **If the input side is an identity mapping, the paired display side must also be an identity
/// mapping, or it does not round-trip.** Restoring the 3 structural characters (`%` / `/` / `?`)
/// is not enough: `A%23B` would be displayed as `A#B` and become a different value with an
/// unchanged Enter (and moreover, when reread as a URL, `#` becomes a fragment boundary and the
/// `?e=` token is no longer a query). It is **exposed only by a sharing link that contains
/// already-encoded ordinary characters**, so a test that looks at a sharing link made only of a
/// token cannot detect it.
///
/// Nothing is lost by decoding — the tail of a sharing link is an opaque token, not a
/// human-readable name.
#[test]
fn sharepoint_sharing_links_are_displayed_verbatim() {
    for url in [
        // `%23` (`#`) … left bare, it turns into a fragment boundary
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B?e=abcd",
        // `%20` (whitespace) … not a structural character, but left bare the spelling differs from
        // the stored value
        "https://contoso.sharepoint.com/:f:/s/Team/A%20B?e=abcd",
        // Non-ASCII is the same. A branch that prioritizes the round trip over readability.
        "https://contoso.sharepoint.com/:f:/s/Team/%E6%97%A5%E6%9C%AC%E8%AA%9E?e=abcd",
        // A sharing link without a query.
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B",
        // The `/:f:/g/` form (personal sharing) takes the same branch.
        "https://contoso-my.sharepoint.com/:f:/g/personal/u/A%23B?e=abcd",
        // A short sharing link.
        "https://1drv.ms/f/A%20B?e=xyz",
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.address_bar_path(),
            url,
            "a sharing link is displayed raw: {url}"
        );
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }
}

/// **A query is a suffix of the location and not part of the last segment** (#1795).
///
/// The query cannot be dropped — sharing links of OneDrive / SharePoint **have their token in the
/// query** (`/:f:/s/…?e=…`, `1drv.ms/f/s!…?e=…`), and `GET /shares/{id}` of Graph takes the whole
/// URL in base64. The form that #1788 (Dropbox) adopted, "drop at one point when storing", cannot
/// be used here.
///
/// So **the reading side is brought to a single rule**. Operations that read it as a path split it
/// into the body and the query with
/// [`split_https_url_query`](super::url_normalizer::split_https_url_query); the name is the last
/// segment of the body, and `join` adds to the body and reattaches the query. Before the fix, with
/// a plain `rsplit('/')` and a plain concatenation, `Ec12345?e=abcd` appeared in the tab and
/// breadcrumbs, and `join` built a URL `…?e=abcd/a.txt` with **the child attached after the
/// query**.
///
/// A sharing link is resolved to a canonical URL by
/// [`SharingUrlResolver`](crate::application::navigator::SharingUrlResolver), but that resolution
/// is **a cache lookup only**, and the cache is filled after the listing
/// (`resolve_canonical_path`). That is, **the first time a sharing link is opened it always goes
/// through this form** — always, when not signed in. It is more reachable than #1788.
///
/// The contract on the display side (#1793) is not changed. The query remains in the address bar,
/// and retyping round-trips.
#[test]
fn onedrive_and_sharepoint_do_not_read_the_query_as_part_of_the_name() {
    // **Path URLs** (a form to which a child can be joined). (the URL passed to storage, the
    // expected name, the expected value of `join("a.txt")`)
    for (url, name, joined) in [
        // OneDrive personal site. `?role=` is not a location but cannot be dropped (#1793), so the
        // name and `join` sides do not look at it.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
            "My Work",
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt?role=personal",
        ),
        // Directly under a site (no library name) = the form where the query remains without going
        // through the library rebuild.
        (
            "https://contoso.sharepoint.com/sites/Team?x=1",
            "Team",
            "https://contoso.sharepoint.com/sites/Team/a.txt?x=1",
        ),
        // The drive root of OneDrive for Business.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
            "Documents",
            "https://contoso-my.sharepoint.com/personal/u/Documents/a.txt?x=1",
        ),
        // Dropbox drops the query when storing (#1788), so only the body arrives, but it is bound
        // as a pair that it **goes through the same rule**. If the splitting were separated across
        // the 3 variants, fixing one would leave another behind (#1753).
        (
            "https://www.dropbox.com/home/My%20Work?role=personal",
            "My Work",
            "https://www.dropbox.com/home/My%20Work/a.txt",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "name: {url}");
        assert_eq!(
            vp.expect_join("a.txt").to_canonical_url(),
            joined,
            "join: {url}"
        );
        // The display contract (#1793) is left as is — the query remains in the display, and
        // retyping returns to the same location.
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }

    // A **sharing link** is looked at for its name only. It has no children, so `join` returns
    // `None` (#1808) — that contract is held by [`a_sharing_link_has_no_children`]. That the name
    // shown in the tab and breadcrumbs does not contain `?e=…` is the part of sharing links that
    // #1795 covers.
    for (url, name) in [
        // A SharePoint sharing link. `?e=` is the token = cannot be dropped.
        (
            "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
            "Ec12345",
        ),
        // A sharing link of OneDrive for Business (`/:f:/g/`).
        (
            "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
            "Ec999",
        ),
        // A short sharing link of personal OneDrive.
        ("https://1drv.ms/f/s!abcd?e=xyz", "s!abcd"),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "name: {url}");
        assert_eq!(
            VirtualPath::from_string(&vp.address_bar_path()),
            vp,
            "retyping the displayed value returns to the same location: {url}"
        );
    }
}

/// **A sharing link has no children** (#1808). `join` returns `None`.
///
/// The previous spelling (up to #1795) was `…/:f:/s/Team/Ec12345/a.txt?e=abcd` — a value that was
/// well-formed as a URL but **not a resolvable location**. A sharing link is an opaque locator and
/// not a path URL to which a child can be joined, so whatever the spelling, the joined value keeps
/// matching `is_sharepoint_sharing_url`, and the FS throws it to `/shares/{id}` as **"another
/// sharing URL"**, not as a resolved item. Under the contract of Graph too, what is passed to
/// `/shares/{id}` is the original sharing URL itself, and descendants are traced from the resolved
/// item as the base.
///
/// **Changing to a spelling that drops the token is not the solution** — the judgment becomes
/// false, and a URL that cannot be resolved goes to the API as "an ordinary item path that can be
/// resolved". The fix is not to change the spelling but not to create one. It is the pair of
/// `parent()` returning `None` for the same reason (#1796).
///
/// "Resolve to a canonical item first and then join" cannot be adopted either. The path of a tab
/// whose listing succeeded is replaced by `SharingUrlResolver` with the canonical URL (#772), so a
/// sharing link is passed to `join` only **when the listing has not succeeded** — only
/// `list_sharing_url` fills the cache of `resolve_canonical_path`, so at that point the material
/// for resolution does not exist.
#[test]
fn a_sharing_link_has_no_children() {
    for url in [
        // A SharePoint sharing link (`/:f:/s/`). `?e=` is the token.
        "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        // A sharing link of OneDrive for Business (`/:f:/g/`).
        "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
        // A short sharing link of personal OneDrive. It is only a host and has no structure.
        "https://1drv.ms/f/s!abcd?e=xyz",
        // A sharing link without a token. Always include **a form containing already-encoded
        // ordinary characters** — an example whose tail is only an opaque token passes through even
        // if the splitting is wrong (the lesson of #1793).
        "https://contoso.sharepoint.com/:f:/s/Team/A%23B",
        // A Dropbox sharing link (#1806). `https_url_join` inserts the child just before the query,
        // so passing it through would produce a value `…/AAA/a.txt?rlkey=k` that is **well-formed
        // in spelling but cannot be resolved**, and which keeps matching `is_dropbox_sharing_url`
        // and is resolved again as a sharing link.
        "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k&dl=0",
        "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(vp.is_opaque_sharing_location(), "precondition: {url}");
        assert_eq!(
            vp.join("a.txt"),
            None,
            "a sharing link has no children: {url}"
        );
        // Not creating a spelling is the whole point. If anything were returned, whatever its
        // contents, it would flow into the keys of history, tabs and tags as a "location that can
        // be opened".
        assert_eq!(
            vp.parent(),
            None,
            "the paired `parent()` is also `None`: {url}"
        );
        // A child of search results falls to the base (`Search::join`), so if the base is a sharing
        // link it is `None` **there too**. A search based on a sharing link cannot be taken over by
        // a server search (`supports_search` is false) and falls to a scan, so this
        // `Search { base: sharing link }` is actually created.
        let searched = VirtualPath::Search {
            base: Box::new(vp.clone()),
            query: Box::new(SearchQuery::new("report")),
        };
        assert_eq!(
            searched.join("a.txt"),
            None,
            "even through the search base: {url}"
        );
    }
}

/// **The rows of a sharing link listing do not go through `join`** (#1808).
///
/// Now that `join` returns `None`, it would be a problem if double-click / middle-click /
/// `IDM_FILE_OPEN` in a tab that is showing a sharing link could no longer derive the location of
/// a row. The rows of the listing via a sharing link (`list_sharing_url`) have the Graph `webUrl`,
/// and **the row's value is itself a complete location**, so
/// [`VirtualPath::child_for_listing_item`] uses that.
///
/// The point is that it is not caught by branch 1 (`Path::is_absolute()` returns it as is) —
/// it is a Windows path judgment, so it returns false for `https://…` (the same way of missing as
/// #1715 / #1774).
#[test]
fn a_listing_under_a_sharing_link_uses_the_row_location() {
    let share =
        VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
    // What the row holds is the Graph `webUrl` = a resolved canonical URL.
    let row = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx";
    let child = share.child_for_listing_item(row, "Q1.xlsx");
    assert_eq!(child, VirtualPath::from_string(row));
    // It must not be a value made by chaining a name onto the sharing link. An equality comparison
    // alone would pass if the expected value were rewritten, so it also checks that the sharing
    // link judgment is false.
    assert!(
        !child.is_opaque_sharing_location(),
        "the location of the row is resolved and is not a sharing link: {child:?}"
    );
}

/// **Only a bare `?` is the query boundary** (#1795).
///
/// There is a convention that a `?` inside a name stays `%3F` in both the stored form and the
/// display form (#1779 / #1793), so an encoded `?` is read as a name to the end.
///
/// The point is to **always include an example containing already-encoded ordinary characters** —
/// a test that looks only at sharing links whose tail is an opaque token (`Ec12345?e=abcd`) passes
/// through even if the splitting is wrong (the lesson of #1793). Here, depending on whether a real
/// query exists, **the number of bare `?` becomes 0 or 1**, and the pair that even changes how it
/// is split is examined.
#[test]
fn onedrive_and_sharepoint_split_the_query_at_the_bare_question_mark_only() {
    // (the URL passed to storage, the expected name, the expected value of `join("a.txt")`). A
    // `join` that is `None` is a sharing link — the result is not a resolvable location, so no
    // expected value is placed
    // ([`joining_under_a_sharing_link_does_not_produce_a_resolvable_location`]).
    for (url, name, joined) in [
        // 0 bare `?`. `%3F` remains to the end as part of the name.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext",
            "What?next",
            Some("https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext/a.txt"),
        ),
        // 1 bare `?`. Only that one splits.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext?role=personal",
            "What?next",
            Some(
                "https://contoso-my.sharepoint.com/personal/u/Documents/What%3Fnext/a.txt?role=personal",
            ),
        ),
        // A sharing link is stored raw, so the encoding remains as is, and `%3F` is read as part of
        // the name.
        (
            "https://contoso.sharepoint.com/:f:/s/Team/A%3FB?e=abcd",
            "A?B",
            None,
        ),
        // The boundary is **the first** bare `?`. A `?` can be placed raw inside a query value (RFC
        // 3986), so a URL with 2 bare `?` can be built. Searching from the end would leave the first
        // half of the query on the body side, and the name would become
        // `My Work?role=personal&note=a`.
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal&note=a?b",
            "My Work",
            Some(
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt?role=personal&note=a?b",
            ),
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.file_name().as_deref(), Some(name), "name: {url}");
        // `None` is a sharing link — it has no children, so `join` itself is `None` (#1808).
        // Previously no expected value could be placed and **this row was skipped**, so a wrong
        // splitting passed through.
        assert_eq!(
            vp.join("a.txt").map(|c| c.to_canonical_url()).as_deref(),
            joined,
            "join: {url}"
        );
    }

    // The query is **not rewritten at all in the display either**. If the order of splitting is
    // "host first, query after", then for a URL without a path the `/` inside the query is used as
    // the host / path delimiter, and what follows is decoded as path segments — in measurement,
    // `?a=/x%20y` became `?a=/x y`.
    let vp = VirtualPath::from_string("https://contoso.sharepoint.com?a=/x%20y");
    assert_eq!(
        vp.address_bar_path(),
        "https://contoso.sharepoint.com?a=/x%20y",
        "the contents of the query are not decoded"
    );
}

/// A root with a query **continues to be judged a root** (do not break it in #1795).
///
/// Unlike #1788 (Dropbox), the root judgment of OneDrive / SharePoint was not broken to begin with
/// — `is_root_location` rides on `parent()`, which goes through `parse_sharepoint_url_parts` /
/// [`url::Url`], so `path_segments()` does not include the query. The transfer source guard of
/// #1164 rides on this judgment, so this binds that it does not slip as a side effect of fixing
/// the name and `join`.
#[test]
fn onedrive_and_sharepoint_roots_stay_roots_with_a_query() {
    for url in [
        "https://contoso.sharepoint.com/sites/Team?x=1",
        "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(vp.is_root_location(), "root judgment: {url}");
        assert!(vp.parent().is_none(), "the root has no parent: {url}");
    }
    // The pair showing that the judgment is not always true. One level below is not a root.
    for url in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub?x=1",
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub?x=1",
    ] {
        assert!(
            !VirtualPath::from_string(url).is_root_location(),
            "one level below is not a root: {url}"
        );
    }
}

/// Every form used by sharing links. SharePoint (`/:f:/s/`), OneDrive Business (`/:f:/g/`), short
/// links (`1drv.ms`), and Dropbox (`/scl/fo/` `/scl/fi/` and the old-format `/s/` `/sh/`), lined
/// up with and without a query (a `?e=…` / `?rlkey=…` token).
///
/// **Tests that ask about the properties of sharing links draw on this one list** (#1806). It
/// prevents, by structure, forgetting to check just one of "has no parent", "is treated as a
/// root" and "`normalize` is identity" when a service is added.
const SHARING_LINKS: [&str; 10] = [
    "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
    "https://contoso.sharepoint.com/:f:/s/Team/Ec12345",
    "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
    "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999",
    "https://1drv.ms/f/s!abcd?e=xyz",
    // Dropbox. `rlkey` is **part of the link**, and if dropped the link does not work (#1806).
    "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0",
    "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k2&dl=0",
    "https://www.dropbox.com/scl/fo/def456/AAA",
    // The old format (file / folder).
    "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
    "https://www.dropbox.com/sh/hij012/AAB?dl=0",
];

/// **A sharing link has no parent** (#1796).
///
/// `/:f:/s/Team/Ec12345?e=abcd` is an opaque locator; `:f:` is not a library name, and `s` /
/// `Team` are not folders. Because it was split as a structure and written back, `parent()`
/// returned `…/%3Af%3A/s/Team` — **a value that could neither be opened nor distinguished by
/// [`VirtualPath::is_sharepoint_sharing_url`]** — and even dropped the `?e=` token.
///
/// The "fall back to the site root" that the Issue named is not adopted. That `Team` of
/// `/:f:/s/Team/` looks like a site name is merely one form of SharePoint, `/:f:/g/` has a
/// different structure, and `1drv.ms` has no structure at all. There is also no guarantee that the
/// invited party can see the upper levels (the same type as #1795's "joining a child to an opaque
/// identifier does not make a location", only the direction is reversed).
///
/// **A contrast is needed** — a mutation that makes it "always `None`" would pass if only sharing
/// links were looked at.
#[test]
fn sharing_links_have_no_parent() {
    for url in SHARING_LINKS {
        let vp = VirtualPath::from_string(url);
        assert!(
            vp.is_opaque_sharing_location(),
            "precondition: sharing link: {url}"
        );
        assert_eq!(
            vp.parent(),
            None,
            "a sharing link has no upper level: {url}"
        );
    }

    // Contrast. One level below a SharePoint / OneDrive that is not a sharing link returns a parent
    // as before (= the guard does not knock out SharePoint / OneDrive as a whole).
    for (url, parent) in [
        (
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
        ),
        (
            "https://contoso-my.sharepoint.com/personal/u/Documents/Sub",
            "https://contoso-my.sharepoint.com/personal/u/Documents",
        ),
    ] {
        assert_eq!(
            VirtualPath::from_string(url)
                .parent()
                .map(|p| p.to_canonical_url()),
            Some(parent.to_string()),
            "the parent of a location that is not a sharing link is as before: {url}"
        );
    }
}

/// Since it has no parent, a sharing link is **treated as a root** (a consequence of #1796).
///
/// [`VirtualPath::is_root_location`] of SharePoint / OneDrive is defined as `parent().is_none()`,
/// so the change above propagates here as is. It is also correct in meaning — a sharing link is
/// "the container itself opened with one link", not one item seen from above.
///
/// Both affected places lean toward the safe side:
/// - The transfer source guard of #1164 (`selection_contains_root`) looks at the paths of the
///   **selected items**. The children of a sharing link listing are resolved paths derived from the
///   Graph `webUrl`, so those do not change.
/// - The folder existence probe (`dir_watcher_controller`) stops at the root. A sharing link before
///   resolution / on failure has no ancestors to trace back to, so stopping is correct.
#[test]
fn sharing_links_are_root_locations() {
    for url in SHARING_LINKS {
        assert!(
            VirtualPath::from_string(url).is_root_location(),
            "a sharing link is treated as a root: {url}"
        );
    }
    // Contrast. One level below that is not a sharing link is not a root.
    for url in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Sub",
        "https://contoso-my.sharepoint.com/personal/u/Documents/Sub",
    ] {
        assert!(
            !VirtualPath::from_string(url).is_root_location(),
            "one level below that is not a sharing link is not a root: {url}"
        );
    }
}

/// `normalize()` also returns a sharing link as an **identity mapping** (the convention put in by
/// #1793 must be kept after being folded into the merge point of #1796).
///
/// The point is to look at **both** SharePoint and OneDrive — the guard was originally copied into
/// 2 places per variant, so a mutation that folds only one passes through a test that looks at
/// only one side.
#[test]
fn normalize_leaves_sharing_links_verbatim() {
    for url in SHARING_LINKS {
        let vp = VirtualPath::from_string(url);
        assert_eq!(
            vp.normalize(),
            vp,
            "normalize does not touch a sharing link: {url}"
        );
        assert_eq!(
            vp.normalize().to_canonical_url(),
            url,
            "the spelling does not change even by one character (`:f:` and `?e=` both remain): {url}"
        );
    }
    // Contrast. The side that is not a sharing link resolves `.` / `..` and normalizes as before.
    assert_eq!(
        VirtualPath::from_string("https://contoso.sharepoint.com/sites/Team/Docs/a/../b")
            .normalize()
            .to_canonical_url(),
        "https://contoso.sharepoint.com/sites/Team/Docs/b",
    );
    assert_eq!(
        VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/Documents/a/../b")
            .normalize()
            .to_canonical_url(),
        "https://contoso-my.sharepoint.com/personal/u/Documents/b",
    );
}

// ─── Box ────────────────────────────────────────────────────────────────────

#[test]
fn test_box_empty_scheme_is_root() {
    // A bare box:// is parsed as the root (id "0", display name "Box")
    let root = VirtualPath::from_string("box://");
    assert_eq!(
        root,
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())]
        }
    );
}

#[test]
fn test_box_id_only_back_compat() {
    // Backward compatibility: id only (no display name). The root id "0" is completed to "Box"
    let parsed = VirtualPath::from_string("box://0/12345");
    match parsed {
        VirtualPath::Box { segments } => {
            assert_eq!(segments[0], ("0".to_string(), "Box".to_string()));
            assert_eq!(segments[1].0, "12345");
            assert!(segments[1].1.is_empty());
        }
        other => panic!("expected Box, got {other:?}"),
    }
}

#[test]
fn test_box_address_bar_shows_display_names() {
    let bx = VirtualPath::Box {
        segments: vec![
            ("0".to_string(), "Box".to_string()),
            ("12345".to_string(), "フォルダー1".to_string()),
        ],
    };
    // The address bar shows only human-readable display names (no id / URL encoding)
    assert_eq!(bx.address_bar_path(), "Box/フォルダー1");
}

#[test]
fn test_box_parent_and_file_name() {
    let bx = VirtualPath::Box {
        segments: vec![
            ("0".to_string(), "Box".to_string()),
            ("12345".to_string(), "フォルダー1".to_string()),
        ],
    };
    assert_eq!(bx.file_name().as_deref(), Some("フォルダー1"));
    let parent = bx.parent().expect("parent should exist");
    assert_eq!(
        parent,
        VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())]
        }
    );
    // The parent of the root is the "cloud drives" section (#656, matching the tree hierarchy)
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::Physical(PathBuf::from("cloud://")))
    );
}

#[test]
fn test_box_to_input_default_keeps_canonical_url() {
    let bx = VirtualPath::Box {
        segments: vec![("0".to_string(), "Box".to_string())],
    };
    assert_eq!(bx.to_input_default(), bx.to_canonical_url());
    assert!(bx.to_input_default().starts_with("box://"));
    assert_eq!(VirtualPath::from_string(&bx.to_input_default()), bx);
}

// ─── pCloud (#2534) ─────────────────────────────────────────────────────────

#[test]
fn test_pcloud_id_only_back_compat() {
    // Backward compatibility: id only (no display name). The root id "d0" is completed to
    // "pCloud".
    // The id includes the kind prefix (folder d / file f).
    let parsed = VirtualPath::from_string("pcloud://d0/d12345/f678");
    match parsed {
        VirtualPath::PCloud { segments } => {
            assert_eq!(segments[0], ("d0".to_string(), "pCloud".to_string()));
            assert_eq!(segments[1].0, "d12345");
            assert!(segments[1].1.is_empty());
            assert_eq!(segments[2].0, "f678");
        }
        other => panic!("expected PCloud, got {other:?}"),
    }
}

#[test]
fn test_pcloud_address_bar_shows_display_names() {
    let pc = sample_pcloud();
    // The address bar shows only human-readable display names (no id / URL encoding)
    assert_eq!(pc.address_bar_path(), "pCloud/Folder");
    // The canonical URL is the round-trip form of id:name.
    assert_eq!(pc.to_canonical_url(), "pcloud://d0:pCloud/d123:Folder");
    assert_eq!(VirtualPath::from_string(&pc.to_canonical_url()), pc);
}

#[test]
fn test_pcloud_parent_and_file_name() {
    let pc = sample_pcloud();
    assert_eq!(pc.file_name().as_deref(), Some("Folder"));
    let parent = pc.parent().expect("parent should exist");
    assert_eq!(
        parent,
        VirtualPath::PCloud {
            segments: vec![("d0".to_string(), "pCloud".to_string())]
        }
    );
    // The parent of the root is the "cloud drives" section (#656, matching the tree hierarchy)
    assert_eq!(
        parent.parent(),
        Some(VirtualPath::Physical(PathBuf::from("cloud://")))
    );
}

/// Identity is decided by the id chain alone, and the display name is ignored (the same as Box /
/// Google Drive).
#[test]
fn test_pcloud_equality_ignores_display_names() {
    let a = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d1".into(), "Old".into())],
    };
    let b = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d1".into(), "New".into())],
    };
    let other_id = VirtualPath::PCloud {
        segments: vec![("d0".into(), "pCloud".into()), ("d2".into(), "Old".into())],
    };
    assert_eq!(a, b);
    assert_ne!(a, other_id);
}

#[test]
fn test_pcloud_to_input_default_keeps_canonical_url() {
    let pc = VirtualPath::PCloud {
        segments: vec![("d0".to_string(), "pCloud".to_string())],
    };
    assert_eq!(pc.to_input_default(), pc.to_canonical_url());
    assert!(pc.to_input_default().starts_with("pcloud://"));
    assert_eq!(VirtualPath::from_string(&pc.to_input_default()), pc);
}

/// Adding a child pushes an id that includes the kind prefix (`join` uses an id without a display
/// name, and `id_based_child` strips `pcloud://` and carries the name).
#[test]
fn test_pcloud_child_and_join() {
    let child = sample_pcloud()
        .id_based_child("pcloud://f789", "a.txt")
        .expect("pcloud parent yields child");
    assert_eq!(
        child,
        VirtualPath::PCloud {
            segments: vec![
                ("d0".into(), "pCloud".into()),
                ("d123".into(), "Folder".into()),
                ("f789".into(), "a.txt".into()),
            ],
        }
    );
    assert_eq!(child.to_fs_path(), PathBuf::from("f789"));
    assert_eq!(child.fs_boundary_path(), PathBuf::from("f789"));
    let joined = sample_pcloud().join("d9").expect("join yields child");
    assert_eq!(joined.to_fs_path(), PathBuf::from("d9"));
}

// ─────────────────────────────────────────────────────────────────────
// Tests of Search (`search://`, #482)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn test_from_string_search_native_base_path() {
    // It is accepted even when the user directly enters a base in native notation
    let vp = VirtualPath::from_string("search://C:\\Users\\foo?q=report");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
            query: Box::new(super::SearchQuery::new("report")),
        }
    );
}

#[test]
fn test_from_string_search_without_query() {
    // No query is treated as no condition
    let vp = VirtualPath::from_string("search://file:///C:/Users/foo");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
            query: Box::new(super::SearchQuery::default()),
        }
    );
}

#[test]
fn test_search_parent_is_base() {
    let base = VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"));
    let vp = VirtualPath::Search {
        base: Box::new(base.clone()),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.parent(), Some(base));
}

#[test]
fn test_search_file_name_is_term() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.file_name().as_deref(), Some("report"));
}

#[test]
fn test_search_file_name_shows_filters_when_term_is_empty() {
    // The name is not empty even for a condition with no search term and only a type (#650)
    let vp = VirtualPath::from_string("search://file:///C:/Users/foo?q=&type=image");
    assert_eq!(vp.file_name().as_deref(), Some("type:image"));
}

#[test]
fn test_search_normalize_normalizes_base() {
    let vp = VirtualPath::from_string("search://C:/Users/foo/../bar?q=x");
    let normalized = vp.normalize();
    assert_eq!(
        normalized,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\bar"))),
            query: Box::new(super::SearchQuery::new("x")),
        }
    );
}

#[test]
fn test_search_address_bar_path_roundtrips() {
    // The address bar display is the canonical URL itself (Enter can rerun the same search)
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(vp.address_bar_path(), vp.to_canonical_url());
    assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
}

/// The search term of a wildcard mask (#2217) is percent-encoded into `q=` and round-trips (the
/// string representation containing `*` `?` `;` `[` stays as input).
#[test]
fn test_search_url_round_trips_wildcard_term() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::new("*.docx;re?ort[1]")),
    };
    let url = vp.to_canonical_url();
    // Only one `?`, as the query delimiter. The `*` `?` `;` `[` inside the term are encoded.
    assert_eq!(
        url,
        "search://file:///C:/Users/foo?q=%2A.docx%3Bre%3Fort%5B1%5D"
    );
    assert_eq!(VirtualPath::from_string(&url), vp);
    assert_eq!(VirtualPath::from_string(&vp.address_bar_path()), vp);
}

// ─── Detailed filters (type / modified_since, #650) ───────────────────────

#[test]
fn test_search_url_omits_unset_filters() {
    // An unspecified filter is omitted along with its key, so a term-only URL stays identical to
    // the days of #482.
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::new("report")),
    };
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/Users/foo?q=report"
    );
}

#[test]
fn test_from_string_search_normalizes_type_value() {
    // `.PDF` is normalized to `pdf`, so the URL written back is in canonical notation
    let vp = VirtualPath::from_string("search://file:///C:/foo?q=a&type=.PDF");
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/foo?q=a&type=pdf"
    );
}

#[test]
fn test_from_string_search_ignores_unknown_and_invalid_query_keys() {
    // Unknown keys and invalid dates in a hand-typed URL are dropped silently and do not stop the
    // resolution
    let vp = VirtualPath::from_string(
        "search://file:///C:/foo?q=a&bogus=1&modified_since=32-13-9999&type=",
    );
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\foo"))),
            query: Box::new(super::SearchQuery::new("a")),
        }
    );
}

/// A date outside the years a `SystemTime` holds is dropped from a URL as an invalid one is
/// (#3430); kept, it panicked when the search built its matcher.
#[test]
fn test_from_string_search_drops_out_of_range_dates() {
    let vp = VirtualPath::from_string(
        "search://file:///C:/foo?q=a&modified_since=26-12-20&modified_before=%2B40000-01-01",
    );
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\foo"))),
            query: Box::new(super::SearchQuery::new("a")),
        }
    );
}

/// A five-digit year keeps its `+` through the URL (#3430): read as a space, the sign would be
/// trimmed and the condition would disappear.
#[test]
fn test_search_url_round_trips_a_five_digit_year() {
    let url = "search://file:///C:/foo?q=a&modified_since=+12000-01-01";
    let vp = VirtualPath::from_string(url);
    let VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(query.modified_since.is_some());
    assert_eq!(VirtualPath::from_string(&vp.to_canonical_url()), vp);
}

// ─── Content search (content, #800) ───────────────────────────────────

#[test]
fn test_from_string_search_decodes_encoded_content_value() {
    // A content term containing whitespace round-trips with percent-encoding.
    let vp = VirtualPath::from_string("search://file:///C:/src?q=&content=hello%20world");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert_eq!(query.content, "hello world");
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/src?q=&content=hello%20world"
    );
}

// ─── Empty folder search (empty, #941) ─────────────────────────────────

#[test]
fn test_from_string_search_ignores_unknown_empty_value() {
    // A value other than `folders` is treated as no condition (it also disappears from the URL
    // along with the key).
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&empty=files");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.empty_folders);
    assert_eq!(vp.to_canonical_url(), "search://file:///C:/work?q=a");
}

// ─── Subfolder flattening (flatten, #1424) ─────────────────────────────

/// The round trip of `flatten=1`.
#[test]
fn search_flatten_url_round_trip() {
    let vp = VirtualPath::from_string(r"search://C:\x?flatten=1");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(query.flatten);
    let url = vp.to_canonical_url();
    assert!(url.contains("flatten=1"), "url = {url}");
    assert_eq!(VirtualPath::from_string(&url), vp);
}

/// If the value of `flatten` is anything other than `1`, it is treated the same as unspecified
/// (false).
#[test]
fn search_flatten_ignores_other_values() {
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&flatten=0");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.flatten);

    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&flatten=x");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(!query.flatten);
}

/// The flattened display judgment looks only at the flag. Even with other conditions attached it is
/// flattened, and a search without the flag and an ordinary folder are not flattened (the
/// judgment shared by the menu check and the direction of the toggle).
#[test]
fn is_flattened_search_sees_only_the_flatten_flag() {
    let base = VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"));
    let flat = search_of(
        base.clone(),
        super::SearchQuery {
            flatten: true,
            ..Default::default()
        },
    );
    assert!(flat.is_flattened_search());
    let flat_with_term = search_of(
        base.clone(),
        super::SearchQuery {
            flatten: true,
            term: "a".into(),
            ..Default::default()
        },
    );
    assert!(flat_with_term.is_flattened_search());
    assert!(!search_of(base.clone(), super::SearchQuery::new("a")).is_flattened_search());
    assert!(!base.is_flattened_search());
}

// ─── Multiple folder bases (in) / exclude patterns (exclude, #1400) ───

/// The round trip of a URL with multiple `in` and an `exclude` (a supplement to the representative
/// cases of `round_trip_cases()`).
#[test]
fn search_url_round_trips_in_and_exclude() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text(
            r"report in:src;D:\data exclude:node_modules/;*.tmp",
        )),
    };
    let url = vp.to_canonical_url();
    assert_eq!(VirtualPath::from_string(&url), vp);
}

/// A URL that contains neither `in` nor `exclude` is identical, character for character, to the
/// conventional one (#482 to #1356).
#[test]
fn search_url_without_in_or_exclude_is_unchanged() {
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\Users\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text(
            "report type:pdf after:2026-01-01",
        )),
    };
    assert_eq!(
        vp.to_canonical_url(),
        "search://file:///C:/Users/foo?q=report&type=pdf&modified_since=2026-01-01"
    );
}

#[test]
fn test_from_string_search_ignores_unreadable_exclude_value() {
    // A value with `/` anywhere other than the end is invalid (#1400 / #1406). It is treated as no
    // condition and also disappears from the URL.
    let vp = VirtualPath::from_string("search://file:///C:/work?q=a&exclude=a%2Fb");
    let super::VirtualPath::Search { query, .. } = &vp else {
        panic!("expected Search");
    };
    assert!(query.exclude.is_empty());
    assert_eq!(vp.to_canonical_url(), "search://file:///C:/work?q=a");
}

// ─── When the base itself has a query (#1026) ──────────────────────────

// The round trip itself of the case where the base has its own query is covered by
// search_sharepoint_sharing_link_base / search_nested_search_base of round_trip_cases().
// Here only the 2 points that the table presupposes are pinned.
//
// Dropbox now drops the query when storing, since #1788, so it is no longer a real example of this
// form (the set-aside form itself continues to be bound by sharing links and the nested
// search://).
#[test]
fn test_search_base_with_own_query_is_escaped_into_base_param() {
    // (1) The base value that the table rows build directly matches the output of the parser.
    //     A sharing link is not normalized and is kept as the input string.
    let url = "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd";
    let base = VirtualPath::from_string(url);
    let VirtualPath::SharePoint { url: stored } = &base else {
        panic!("must be kept as SharePoint: {:?}", base);
    };
    assert_eq!(stored, url, "the base is stored as the input string");

    // (2) The base is set aside into `base=`, so the raw `?` is only the one at the boundary of
    //     the search conditions (with positional specification the query of the base would
    //     collide with the boundary).
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::from_string(
            "https://contoso.sharepoint.com/:f:/s/Team/XXXX?e=abcd",
        )),
        query: Box::new(super::SearchQuery::new("report")),
    };
    let url = vp.to_canonical_url();
    assert_eq!(
        url.matches('?').count(),
        1,
        "the raw `?` is only the one at the boundary: {}",
        url
    );
}

#[test]
fn test_search_url_keeps_positional_form_for_query_free_base() {
    // If the base has no query, the conventional positional form stays (identical, character for
    // character, to the URL of the days of #482).
    let vp = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\Users\\foo"))),
        query: Box::new(super::SearchQuery::parse_omnibar_text("report type:pdf")),
    };
    let url = vp.to_canonical_url();
    assert_eq!(url, "search://file:///C:/Users/foo?q=report&type=pdf");
    assert!(
        !url.contains("base="),
        "must not have switched to the set-aside form"
    );
}

#[test]
fn test_from_string_search_ignores_base_key_when_positional_base_present() {
    // A `base=` in a hand-typed URL does not hijack the positional base (it is dropped as an
    // unknown key).
    let vp =
        VirtualPath::from_string("search://file:///C:/foo?base=file%3A%2F%2F%2FC%3A%2Fbar&q=a");
    assert_eq!(
        vp,
        VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\foo"))),
            query: Box::new(super::SearchQuery::new("a")),
        }
    );
}

// ─── Structural discriminators and capabilities (#777) ────────────────

use crate::domain::auth::ServiceType;

fn sample_sharepoint() -> VirtualPath {
    VirtualPath::SharePoint {
        url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
    }
}
fn sample_onedrive_personal() -> VirtualPath {
    VirtualPath::OneDrive {
        url: "https://onedrive.live.com/Documents/folder".to_string(),
    }
}
fn sample_onedrive_business() -> VirtualPath {
    VirtualPath::OneDrive {
        url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents".to_string(),
    }
}
fn sample_google_drive() -> VirtualPath {
    VirtualPath::GoogleDrive {
        segments: vec![
            ("root".into(), "Google Drive".into()),
            ("abc".into(), "Folder".into()),
        ],
    }
}
fn sample_dropbox() -> VirtualPath {
    VirtualPath::Dropbox {
        url: "https://www.dropbox.com/home/Work".to_string(),
    }
}
fn sample_box() -> VirtualPath {
    VirtualPath::Box {
        segments: vec![("0".into(), "Box".into()), ("123".into(), "Folder".into())],
    }
}
fn sample_pcloud() -> VirtualPath {
    VirtualPath::PCloud {
        segments: vec![
            ("d0".into(), "pCloud".into()),
            ("d123".into(), "Folder".into()),
        ],
    }
}

#[test]
fn test_is_cloud_covers_all_cloud_variants() {
    assert!(sample_sharepoint().is_cloud());
    assert!(sample_onedrive_personal().is_cloud());
    assert!(sample_onedrive_business().is_cloud());
    assert!(sample_google_drive().is_cloud());
    assert!(sample_dropbox().is_cloud());
    assert!(sample_box().is_cloud());
    assert!(sample_pcloud().is_cloud());
    // Non-cloud
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_cloud());
    assert!(!VirtualPath::Shell("::{GUID}".to_string()).is_cloud());
    assert!(!VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from("x")).is_cloud());
    assert!(!VirtualPath::from_string("search://C:/x?q=y").is_cloud());
}

#[test]
fn is_connection_covers_exactly_connection_variants() {
    assert!(sample_sftp("/home/alice").is_connection());
    assert!(sample_ftp("/home/alice", false).is_connection());
    assert!(sample_ftp("/home/alice", true).is_connection());
    assert!(sample_webdav("/dav", true).is_connection());
    assert!(sample_s3("/my-bucket", true).is_connection());
    // Those that are not connection types. A different line from the clouds, and there is no
    // variant for which both are true.
    assert!(!sample_dropbox().is_connection());
    assert!(!sample_pcloud().is_connection());
    assert!(!sample_google_drive().is_connection());
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_connection());
    assert!(!VirtualPath::Shell("::{GUID}".to_string()).is_connection());
    assert!(!VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from("x")).is_connection());
    assert!(!VirtualPath::from_string("search://C:/x?q=y").is_connection());
    assert!(!sample_sftp("/home/alice").is_cloud());
}

/// A search URL based on a connection type round-trips with the base preserved (#1388).
#[test]
fn search_url_round_trips_with_sftp_base() {
    let url = "search://sftp://alice@example.com:22/home/alice?q=report";
    let parsed = VirtualPath::from_string(url);
    match &parsed {
        VirtualPath::Search { base, query } => {
            assert_eq!(**base, sample_sftp("/home/alice"));
            assert_eq!(query.term, "report");
        }
        other => panic!("should become the search variant: {other:?}"),
    }
    assert_eq!(parsed.to_canonical_url(), url);
}

#[test]
fn test_service_type_maps_each_variant() {
    assert_eq!(
        sample_sharepoint().service_type(),
        Some(ServiceType::SharePoint)
    );
    assert_eq!(
        sample_onedrive_personal().service_type(),
        Some(ServiceType::OneDrivePersonal)
    );
    assert_eq!(
        sample_onedrive_business().service_type(),
        Some(ServiceType::OneDriveBusiness)
    );
    assert_eq!(
        sample_google_drive().service_type(),
        Some(ServiceType::GoogleDrive)
    );
    assert_eq!(sample_dropbox().service_type(), Some(ServiceType::Dropbox));
    assert_eq!(sample_box().service_type(), Some(ServiceType::Box));
    assert_eq!(sample_pcloud().service_type(), Some(ServiceType::PCloud));
    // Non-cloud is None
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp")).service_type(),
        None
    );
    assert_eq!(
        VirtualPath::Shell("::{GUID}".to_string()).service_type(),
        None
    );
}

#[test]
fn test_service_type_onedrive_personal_via_1drv_ms() {
    let od = VirtualPath::OneDrive {
        url: "https://1drv.ms/f/c/abc123".to_string(),
    };
    assert_eq!(od.service_type(), Some(ServiceType::OneDrivePersonal));
}

#[test]
fn test_is_id_based_only_gdrive_box_and_pcloud() {
    assert!(sample_google_drive().is_id_based());
    assert!(sample_box().is_id_based());
    assert!(sample_pcloud().is_id_based());
    assert!(!sample_sharepoint().is_id_based());
    assert!(!sample_onedrive_personal().is_id_based());
    assert!(!sample_dropbox().is_id_based());
    assert!(!VirtualPath::Physical(PathBuf::from(r"C:\tmp")).is_id_based());
}

#[test]
fn test_id_based_child_appends_segment_and_strips_scheme() {
    // Google Drive: strip the gdrive:// prefix and append file_id + display name at the end.
    let gd_child = sample_google_drive()
        .id_based_child("gdrive://xyz", "Child")
        .expect("gdrive parent yields child");
    assert_eq!(
        gd_child,
        VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("abc".into(), "Folder".into()),
                ("xyz".into(), "Child".into()),
            ],
        }
    );
    // Box: strip the box:// prefix.
    let box_child = sample_box()
        .id_based_child("box://789", "Child")
        .expect("box parent yields child");
    assert_eq!(
        box_child,
        VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("123".into(), "Folder".into()),
                ("789".into(), "Child".into()),
            ],
        }
    );
    // A raw file_id without a prefix is adopted as is (the unwrap_or fallback).
    let raw = sample_box()
        .id_based_child("456", "Raw")
        .expect("raw id accepted");
    assert!(matches!(raw, VirtualPath::Box { segments } if segments.last().unwrap().0 == "456"));
    // Non-ID-based (Dropbox / SharePoint / Physical) is None.
    assert!(sample_dropbox().id_based_child("box://1", "x").is_none());
    assert!(
        sample_sharepoint()
            .id_based_child("gdrive://1", "x")
            .is_none()
    );
    assert!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp"))
            .id_based_child("gdrive://1", "x")
            .is_none()
    );
}

#[test]
fn test_fs_boundary_path_matches_variant_rules() {
    // Physical as is
    assert_eq!(
        VirtualPath::Physical(PathBuf::from(r"C:\tmp\a")).fs_boundary_path(),
        PathBuf::from(r"C:\tmp\a")
    );
    // SharePoint is the raw URL
    assert_eq!(
        sample_sharepoint().fs_boundary_path(),
        PathBuf::from("https://contoso.sharepoint.com/sites/Team/Shared%20Documents")
    );
    // Archive is the internal_path only
    assert_eq!(
        VirtualPath::from_archive(PathBuf::from("a.zip"), PathBuf::from(r"dir\x"))
            .fs_boundary_path(),
        PathBuf::from(r"dir\x")
    );
    // ID-based is the file_id of the last segment
    assert_eq!(
        sample_google_drive().fs_boundary_path(),
        PathBuf::from("abc")
    );
    assert_eq!(sample_box().fs_boundary_path(), PathBuf::from("123"));
    assert_eq!(sample_pcloud().fs_boundary_path(), PathBuf::from("d123"));
    // Others (Dropbox) are the canonical URL
    assert_eq!(
        sample_dropbox().fs_boundary_path(),
        sample_dropbox().to_path_buf()
    );
}

// ─── child_for_listing_item (#485 key derivation for subtree traversal) ─────────

#[test]
fn test_child_for_listing_item_physical_absolute() {
    // The path of a physical item is an absolute path. Restore it as is as Physical.
    let parent = VirtualPath::Physical(PathBuf::from(r"C:\pics"));
    let child = parent.child_for_listing_item(r"C:\pics\sub", "sub");
    assert_eq!(child, VirtualPath::Physical(PathBuf::from(r"C:\pics\sub")));
}

#[test]
fn test_child_for_listing_item_google_drive_uses_file_id() {
    // GDrive is ID-based. Take the file_id out of the raw path `gdrive://<id>` and put it into the
    // child chain.
    let parent = sample_google_drive();
    let child = parent.child_for_listing_item("gdrive://xyz789", "子フォルダー");
    match child {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(segments.last().unwrap().0, "xyz789");
            assert_eq!(segments.last().unwrap().1, "子フォルダー");
        }
        other => panic!("expected GoogleDrive: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_box_uses_file_id() {
    // Box is also ID-based. Take the folder_id out of the raw path `box://<id>`.
    let parent = sample_box();
    let child = parent.child_for_listing_item("box://456", "子");
    match child {
        VirtualPath::Box { segments } => {
            assert_eq!(segments.last().unwrap().0, "456");
        }
        other => panic!("expected Box: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_pcloud_uses_prefixed_id() {
    // pCloud is also ID-based. Take the id including the kind prefix out of the raw path
    // `pcloud://<id>`.
    let parent = sample_pcloud();
    let child = parent.child_for_listing_item("pcloud://f456", "子");
    match child {
        VirtualPath::PCloud { segments } => {
            assert_eq!(segments.last().unwrap().0, "f456");
        }
        other => panic!("expected PCloud: {other:?}"),
    }
}

#[test]
fn test_child_for_listing_item_url_chain_joins_by_name() {
    // SharePoint / OneDrive / Dropbox are URL-chain types. They join by display name (because the
    // raw path is neither absolute nor ID-based).
    let parent = sample_dropbox();
    let child =
        parent.child_for_listing_item("https://www.dropbox.com/home/Work/Projects", "Projects");
    assert_eq!(child, parent.expect_join("Projects"));
}

#[test]
fn test_child_for_listing_item_shell_parsing_name() {
    // A shell path (`::{...}`) is restored as is with from_string.
    let parent = VirtualPath::Physical(PathBuf::from(r"C:\"));
    let child = parent.child_for_listing_item("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "PC");
    assert_eq!(
        child,
        VirtualPath::from_string("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")
    );
}

/// The rows of search results (`search://`) are **not children of the base** (#1715).
///
/// In a search based on a cloud (#652), what a row holds is a URL or a flat ID, and
/// `Path::is_absolute()` (the Windows path judgment) is false. If one assumes this can be caught by
/// branch 1, it falls to `Search::join` = `base.join(display name)`, and even if `/Work/Sub/Hit` is
/// found with `/Work` as the base, `/Work/Hit` is opened. **With a local base it passes through
/// branch 1 as well, so looking only at that would not reveal it.**
#[test]
fn child_for_listing_item_of_a_search_hit_is_the_row_location() {
    let search_over = |base: VirtualPath| VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(SearchQuery::new("Hit")),
    };

    // Clouds of the URL form (Dropbox / OneDrive / SharePoint).
    let dropbox = search_over(sample_dropbox());
    let hit = dropbox.child_for_listing_item("https://www.dropbox.com/home/Work/Sub/Hit", "Hit");
    assert_eq!(
        hit,
        VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
        "should point to the entity under the subfolder"
    );
    assert_ne!(
        hit,
        sample_dropbox().expect_join("Hit"),
        "it has fallen to the concatenation onto the base (`Search::join`)"
    );

    // Clouds with flat IDs (Google Drive / Box). The display name must not be pushed as a file_id.
    let gdrive = search_over(sample_google_drive());
    let hit = gdrive.child_for_listing_item("gdrive://xyz789", "子フォルダー");
    assert_eq!(hit, VirtualPath::from_string("gdrive://xyz789"));
    assert_ne!(hit, sample_google_drive().expect_join("子フォルダー"));

    // A local base gives the same value as before (branch 1).
    let local = search_over(VirtualPath::Physical(PathBuf::from(r"C:\Work")));
    assert_eq!(
        local.child_for_listing_item(r"C:\Work\Sub\Hit", "Hit"),
        VirtualPath::Physical(PathBuf::from(r"C:\Work\Sub\Hit"))
    );
}

/// A server-only `\\HOST` (#1489) is a "root location" just like a share root — it is not made a
/// target of delete, rename or transfer. std treats it as relative, so a judgment that presupposes
/// `is_absolute()` alone lets it slip through.
#[test]
fn bare_server_is_a_root_location() {
    for s in [r"\\h", r"\\h\", "//h"] {
        assert!(
            VirtualPath::Physical(PathBuf::from(s)).is_root_location(),
            "{s}"
        );
    }
    assert!(VirtualPath::Physical(PathBuf::from(r"\\h\s")).is_root_location());
    assert!(!VirtualPath::Physical(PathBuf::from(r"\\h\s\sub")).is_root_location());
}

/// A row of the shell "Network" listing (`\\HOST`, #1489) is not joined by name but enters the
/// row's value itself. If it fell to a join, it would become a shell path under the Network node
/// and would not reach the share list of the server.
#[test]
fn child_for_listing_item_of_a_network_host_is_the_bare_server() {
    let network = VirtualPath::Shell(super::NETWORK_SHELL_PARSING_NAME.to_string());
    assert_eq!(
        network.child_for_listing_item(r"\\NAS", "NAS"),
        VirtualPath::Physical(PathBuf::from(r"\\NAS"))
    );
}

/// `join` of the search view only **places the name directly under the base** and does not build
/// the location of a row (#2249).
///
/// The former is a contract that the relative name in the destination dialog and the planned path
/// of a new folder rely on (the pair of `parent()` returning the base). If the latter is mixed up
/// and a row is opened with `current.join(&item.name)`, a row deeper than the base turns into one
/// directly under the base (#1715). A row must go through `child_for_listing_item` — that value is
/// bound by `child_for_listing_item_of_a_search_hit_is_the_row_location`.
#[test]
fn joining_under_a_search_places_the_name_directly_under_the_base() {
    let base = VirtualPath::Physical(PathBuf::from(r"C:\Work"));
    let search = VirtualPath::Search {
        base: Box::new(base.clone()),
        query: Box::new(SearchQuery::new("Hit")),
    };

    assert_eq!(
        search.expect_join("Hit"),
        base.expect_join("Hit"),
        "becomes a name directly under the base"
    );
    assert_eq!(
        search.expect_parent("parent of the search"),
        base,
        "the parent is also the base (the pair of join)"
    );
}

/// When **opening** a row of search results, the location is restored from the boundary path of
/// the base FS (#1774).
///
/// A row of SFTP / FTP / WebDAV / S3 / archive holds a boundary path that does not include the
/// scheme, so merely doing `from_string` turns it into `Physical` — **it would try to open a local
/// path that does not exist**. That it gives the same value as when the same item is opened in
/// normal browsing is pinned by comparing the two.
#[test]
fn child_for_listing_item_of_a_search_hit_restores_the_scheme_from_the_base() {
    let search_over = |base: VirtualPath| VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(SearchQuery::new("Hit")),
    };

    // A connection FS. The boundary is an absolute path on the server, `/home/alice/Sub/Hit`.
    let base = sample_sftp("/home/alice");
    let browsing = base
        .expect_join("Sub")
        .child_for_listing_item("/home/alice/Sub/Hit", "Hit");
    let hit = search_over(base).child_for_listing_item("/home/alice/Sub/Hit", "Hit");
    assert_eq!(hit, browsing);
    assert!(matches!(hit, VirtualPath::Sftp { .. }), "{hit:?}");
    assert!(
        matches!(
            VirtualPath::from_string("/home/alice/Sub/Hit"),
            VirtualPath::Physical(_)
        ),
        "the plain interpretation turns into a local path (this difference is the very need for restoration)"
    );

    // An archive. The boundary is the internal path inside the archive.
    let archive = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\docs.zip"))),
        internal_path: PathBuf::new(),
    };
    let hit = search_over(archive.clone()).child_for_listing_item("Sub/Hit", "Hit");
    assert_eq!(hit, archive.expect_join("Sub").expect_join("Hit"));
}

// ─── SFTP (#539) ──────────────────────────────────────────────────────────

fn sample_sftp(path: &str) -> VirtualPath {
    VirtualPath::Sftp {
        host: "example.com".to_string(),
        port: 22,
        user: "alice".to_string(),
        path: path.to_string(),
    }
}

#[test]
fn test_sftp_parse_default_port_when_omitted() {
    // When :port is omitted, the default is 22.
    let parsed = VirtualPath::from_string("sftp://alice@example.com/home");
    assert_eq!(parsed, sample_sftp("/home"));
}

#[test]
fn test_sftp_parse_no_path_is_root() {
    // When /path is omitted, it is the server root `/`.
    let parsed = VirtualPath::from_string("sftp://alice@example.com:22");
    assert_eq!(parsed, sample_sftp("/"));
}

#[test]
fn test_sftp_parse_no_user() {
    // When user@ is omitted, the user is empty (completed at connect time).
    let parsed = VirtualPath::from_string("sftp://example.com:22/home");
    assert_eq!(
        parsed,
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: String::new(),
            path: "/home".to_string(),
        }
    );
}

#[test]
fn test_sftp_parent() {
    let vp = sample_sftp("/home/alice/docs");
    let parent = vp.expect_parent("sftp parent");
    assert_eq!(parent, sample_sftp("/home/alice"));
    // Go back further.
    assert_eq!(parent.expect_parent("sftp parent2"), sample_sftp("/home"));
    // The parent of the direct child `/home` is the root `/`.
    assert_eq!(
        sample_sftp("/home").expect_parent("sftp parent3"),
        sample_sftp("/")
    );
    // The root `/` has no parent.
    assert_eq!(sample_sftp("/").parent(), None);
}

#[test]
fn test_sftp_join() {
    // A join from the root does not create a double slash.
    assert_eq!(sample_sftp("/").expect_join("home"), sample_sftp("/home"));
    assert_eq!(
        sample_sftp("/home/alice").expect_join("docs"),
        sample_sftp("/home/alice/docs")
    );
}

#[test]
fn test_sftp_file_name() {
    assert_eq!(
        sample_sftp("/home/alice/docs").file_name().as_deref(),
        Some("docs")
    );
    // The display name of the root `/` is the host name (used for tab names and the like).
    assert_eq!(sample_sftp("/").file_name().as_deref(), Some("example.com"));
}

#[test]
fn test_sftp_normalize_resolves_dot_dot() {
    let vp = sample_sftp("/home/alice/../bob/./docs");
    assert_eq!(vp.normalize(), sample_sftp("/home/bob/docs"));
    // The root is kept.
    assert_eq!(sample_sftp("/").normalize(), sample_sftp("/"));
}

#[test]
fn test_sftp_predicates_and_classification() {
    let vp = sample_sftp("/home");
    assert!(vp.is_sftp());
    // SFTP is neither a cloud nor ID-based, and has no OAuth ServiceType.
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
}

#[test]
fn test_sftp_fs_boundary_and_to_fs_path_are_server_path() {
    // The absolute path on the server is passed to the FS operations and the transfer boundary
    // (not the canonical URL).
    let vp = sample_sftp("/home/alice/docs");
    assert_eq!(vp.to_fs_path(), PathBuf::from("/home/alice/docs"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/home/alice/docs"));
}

#[test]
fn test_sftp_to_input_default_keeps_canonical_url() {
    // A non-Physical path uses a round-trippable canonical URL as the initial value.
    let vp = sample_sftp("/home/alice");
    assert_eq!(
        vp.to_input_default(),
        "sftp://alice@example.com:22/home/alice"
    );
}

#[test]
fn test_sftp_partial_eq_distinguishes_endpoint() {
    // If any of host / port / user / path differs, it is a different path.
    let base = sample_sftp("/home");
    assert_ne!(
        base,
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 2222,
            user: "alice".to_string(),
            path: "/home".to_string(),
        }
    );
    assert_ne!(base, sample_sftp("/home/alice"));
}

// ─── FTP / FTPS (#871) ─────────────────────────────────────────────────────

fn sample_ftp(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::Ftp {
        host: "example.com".to_string(),
        port: 21,
        user: "alice".to_string(),
        path: path.to_string(),
        secure,
    }
}

#[test]
fn test_ftp_parse_default_port_when_omitted() {
    // When :port is omitted, it is the FTP default 21.
    assert_eq!(
        VirtualPath::from_string("ftp://alice@example.com/pub/files"),
        sample_ftp("/pub/files", false)
    );
    assert_eq!(
        VirtualPath::from_string("ftps://alice@example.com/pub/files"),
        sample_ftp("/pub/files", true)
    );
}

#[test]
fn test_ftp_parse_no_path_is_root() {
    assert_eq!(
        VirtualPath::from_string("ftp://alice@example.com:21"),
        sample_ftp("/", false)
    );
}

#[test]
fn test_ftp_parent_join_file_name() {
    let vp = sample_ftp("/pub/files", false);
    assert_eq!(vp.expect_parent("ftp parent"), sample_ftp("/pub", false));
    assert_eq!(
        sample_ftp("/pub", false).expect_parent("ftp parent2"),
        sample_ftp("/", false)
    );
    assert_eq!(sample_ftp("/", false).parent(), None);
    assert_eq!(
        sample_ftp("/pub", false).expect_join("files"),
        sample_ftp("/pub/files", false)
    );
    assert_eq!(
        sample_ftp("/pub/files", false).file_name().as_deref(),
        Some("files")
    );
    // The display name of the root `/` is the host name.
    assert_eq!(
        sample_ftp("/", false).file_name().as_deref(),
        Some("example.com")
    );
}

#[test]
fn test_ftp_normalize_resolves_dot_dot() {
    let vp = sample_ftp("/pub/a/../b/./c", true);
    assert_eq!(vp.normalize(), sample_ftp("/pub/b/c", true));
}

#[test]
fn test_ftp_predicates_and_boundary() {
    let vp = sample_ftp("/pub", false);
    assert!(vp.is_ftp());
    assert!(!vp.is_sftp());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // The absolute path on the server is passed to the FS operations and the transfer boundary.
    assert_eq!(vp.to_fs_path(), PathBuf::from("/pub"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/pub"));
}

#[test]
fn test_ftp_partial_eq_distinguishes_secure_and_endpoint() {
    // A difference in secure (ftp vs ftps) is a different path (a different endpoint).
    assert_ne!(sample_ftp("/pub", false), sample_ftp("/pub", true));
    // A difference in host / port / user / path is also a different path.
    assert_ne!(
        sample_ftp("/pub", false),
        VirtualPath::Ftp {
            host: "example.com".to_string(),
            port: 2121,
            user: "alice".to_string(),
            path: "/pub".to_string(),
            secure: false,
        }
    );
    assert_ne!(sample_ftp("/pub", false), sample_ftp("/pub/x", false));
}

// ─── WebDAV (#870) ────────────────────────────────────────────────────────

/// Builds a sample equivalent to `davs://alice@cloud.example.com:443{path}`.
fn sample_webdav(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::WebDav {
        host: "cloud.example.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "alice".to_string(),
        path: path.to_string(),
        secure,
    }
}

/// An S3 sample for the round-trip table. `user` is the access key ID.
fn sample_s3(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::S3 {
        host: "s3.ap-northeast-1.amazonaws.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "AKIAEXAMPLE".to_string(),
        path: path.to_string(),
        secure,
    }
}

/// A Seafile sample for the round-trip table. `user` is the account name (an email address = it
/// contains `@`).
fn sample_seafile(path: &str, secure: bool) -> VirtualPath {
    VirtualPath::Seafile {
        host: "seafile.example.com".to_string(),
        port: if secure { 443 } else { 80 },
        user: "tester@example.com".to_string(),
        path: path.to_string(),
        secure,
    }
}

fn sample_wpd(device: &str, path: &str) -> VirtualPath {
    VirtualPath::Wpd {
        device: device.to_string(),
        path: path.to_string(),
    }
}

// ─── Seafile (#2537) ──────────────────────────────────────────────────

/// Opening a row of the root (the library list) enters **the boundary path of the row (repo_id),
/// not the display name**. Joining by name hit the API with `/probe-lib` as the repo_id and got a
/// 404 (detected in in-app verification). It checks both that libraries with the same name enter
/// different locations and that rows inside a library enter as before.
#[test]
fn test_seafile_child_for_listing_item_follows_the_row_path() {
    let root = sample_seafile("/", false);
    let a = root.child_for_listing_item("/92d6b725-ac7d-4183-ab14-715cd3f882cd", "probe-lib");
    let b = root.child_for_listing_item("/f49b15df-fa2a-48fb-8a88-c16fc2134248", "probe-lib");
    assert_eq!(
        a,
        sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd", false)
    );
    assert_eq!(
        b,
        sample_seafile("/f49b15df-fa2a-48fb-8a88-c16fc2134248", false)
    );
    assert_ne!(a, b, "libraries with the same name are different locations");

    let lib = sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs", false);
    let child = lib.child_for_listing_item(
        "/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/日本 語",
        "日本 語",
    );
    assert_eq!(
        child,
        sample_seafile("/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/日本 語", false)
    );
}

#[test]
fn test_seafile_parse_default_port_when_omitted() {
    // When :port is omitted, seafile=443 (HTTPS) / seafilehttp=80 (plain HTTP).
    assert_eq!(
        VirtualPath::from_string("seafile://tester@example.com@seafile.example.com/REPO/a"),
        sample_seafile("/REPO/a", true)
    );
    assert_eq!(
        VirtualPath::from_string("seafilehttp://tester@example.com@seafile.example.com/REPO/a"),
        sample_seafile("/REPO/a", false)
    );
}

#[test]
fn test_seafile_parse_splits_user_at_last_at_sign() {
    // The user is an email address and contains `@`. The last `@` is the boundary between user and
    // host.
    let VirtualPath::Seafile { user, host, .. } =
        VirtualPath::from_string("seafile://tester@example.com@seafile.example.com:443/")
    else {
        panic!("seafile:// must parse into the Seafile variant");
    };
    assert_eq!(user, "tester@example.com");
    assert_eq!(host, "seafile.example.com");
}

#[test]
fn test_seafile_short_scheme_is_https() {
    let VirtualPath::Seafile { secure, .. } = VirtualPath::from_string("seafile://h/") else {
        panic!("seafile:// must parse into the Seafile variant");
    };
    assert!(secure, "seafile:// must mean HTTPS");
    let VirtualPath::Seafile { secure, .. } = VirtualPath::from_string("seafilehttp://h:8000/")
    else {
        panic!("seafilehttp:// must parse into the Seafile variant");
    };
    assert!(!secure, "seafilehttp:// must mean plain HTTP");
}

#[test]
fn test_seafile_parent_join_file_name() {
    assert_eq!(
        sample_seafile("/REPO/a/b", true).expect_parent("seafile parent"),
        sample_seafile("/REPO/a", true)
    );
    // The parent of a library's direct child is the root (the library list).
    assert_eq!(
        sample_seafile("/REPO", true).expect_parent("seafile parent to root"),
        sample_seafile("/", true)
    );
    assert_eq!(sample_seafile("/", true).parent(), None);
    assert_eq!(
        sample_seafile("/", true).expect_join("REPO"),
        sample_seafile("/REPO", true)
    );
    assert_eq!(
        sample_seafile("/REPO", true).expect_join("a"),
        sample_seafile("/REPO/a", true)
    );
    assert_eq!(
        sample_seafile("/REPO/a", true).file_name().as_deref(),
        Some("a")
    );
    // The display name of the root is the host name.
    assert_eq!(
        sample_seafile("/", true).file_name().as_deref(),
        Some("seafile.example.com")
    );
}

#[test]
fn test_seafile_is_root_location_only_for_library_list() {
    assert!(sample_seafile("/", true).is_root_location());
    // A library is one item in the list (downloading to local may be allowed through).
    assert!(!sample_seafile("/REPO", true).is_root_location());
    assert!(!sample_seafile("/REPO/a", true).is_root_location());
}

#[test]
fn test_seafile_normalize_resolves_dot_dot() {
    assert_eq!(
        sample_seafile("/REPO/a/../b", true).normalize(),
        sample_seafile("/REPO/b", true)
    );
}

#[test]
fn test_seafile_predicates_and_boundary() {
    let vp = sample_seafile("/REPO/docs", true);
    assert!(vp.is_seafile());
    assert!(!vp.is_s3());
    assert!(!vp.is_webdav());
    assert!(vp.is_connection());
    // It belongs to the connection family, so it does not enter the OAuth-based "cloud" judgment.
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert!(!vp.is_synthetic_view());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // `/<repo_id>/<path>` is passed to the FS operations and the transfer boundary (not the
    // canonical URL).
    assert_eq!(vp.to_fs_path(), PathBuf::from("/REPO/docs"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/REPO/docs"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("seafile://tester@example.com@seafile.example.com:443/REPO/docs")
    );
}

#[test]
fn test_seafile_partial_eq_distinguishes_user_secure_port_and_path() {
    assert_ne!(sample_seafile("/R", false), sample_seafile("/R", true));
    assert_ne!(sample_seafile("/R", true), sample_seafile("/S", true));
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 8443,
            user: "tester@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
    // A difference in user (the account name) is a different connection.
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "other@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
    // It is not equal to S3 even with identical fields.
    assert_ne!(
        sample_seafile("/R", true),
        VirtualPath::S3 {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "tester@example.com".to_string(),
            path: "/R".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_seafile_sibling_from_fs_path_keeps_endpoint() {
    let base = sample_seafile("/REPO/a", true);
    assert_eq!(
        base.sibling_from_fs_path(Path::new("/OTHER/b")),
        sample_seafile("/OTHER/b", true)
    );
}

#[test]
fn test_seafile_address_bar_path_is_human_readable() {
    let vp = sample_seafile("/REPO/My Docs", true);
    assert_eq!(
        vp.address_bar_path(),
        "seafile://tester@example.com@seafile.example.com:443/REPO/My Docs"
    );
}

// ─── MEGA (#2536) ─────────────────────────────────────────────────────

/// A MEGA sample for the round-trip table. `user` is the account name (an email address = it
/// contains `@`, in lowercase canonical form).
fn sample_mega(path: &str) -> VirtualPath {
    VirtualPath::Mega {
        user: "alice@example.com".to_string(),
        path: path.to_string(),
    }
}

/// `mega://<account name>/<h>/<h>` ⇄ the variant. The account name contains `@`, and uppercase is
/// aligned to lowercase. A account name alone, or with a trailing `/`, is the root.
#[test]
fn mega_url_roundtrip() {
    let vp = VirtualPath::from_string("mega://alice@example.com/AbCd1234/EfGh5678");
    assert_eq!(vp, sample_mega("/AbCd1234/EfGh5678"));
    assert_eq!(
        vp.to_canonical_url(),
        "mega://alice@example.com/AbCd1234/EfGh5678"
    );
    assert_eq!(
        vp.address_bar_path(),
        "mega://alice@example.com/AbCd1234/EfGh5678"
    );

    // The account name is in the same canonical form as MegaConnections::endpoint_profile (trim +
    // lowercase). Handles are case-sensitive, so the path is not lowercased.
    assert_eq!(
        VirtualPath::from_string("mega://Alice@Example.COM/AbCd1234"),
        sample_mega("/AbCd1234")
    );

    // A account name alone, or with a trailing `/`, is the root.
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com"),
        sample_mega("/")
    );
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com/"),
        sample_mega("/")
    );
    // A trailing `/` is dropped, and the same location gives the same value.
    assert_eq!(
        VirtualPath::from_string("mega://alice@example.com/AbCd1234/"),
        sample_mega("/AbCd1234")
    );

    // If the account name is empty, the user is empty (if there is one registration, that one; if
    // several, it is treated as ambiguous).
    for url in ["mega://", "mega:///", "mega:///AbCd1234"] {
        let VirtualPath::Mega { user, .. } = VirtualPath::from_string(url) else {
            panic!("{url} should be parsed as Mega");
        };
        assert_eq!(user, "", "{url}");
    }
}

#[test]
fn mega_parent_and_is_root() {
    assert_eq!(
        sample_mega("/AbCd1234/EfGh5678").parent(),
        Some(sample_mega("/AbCd1234"))
    );
    assert_eq!(sample_mega("/AbCd1234").parent(), Some(sample_mega("/")));
    assert_eq!(sample_mega("/").parent(), None);
    assert!(sample_mega("/").is_root_location());
    assert!(!sample_mega("/AbCd1234").is_root_location());
    assert!(!sample_mega("/AbCd1234/EfGh5678").is_root_location());
}

/// A row with the display name "report.txt" holds the boundary path `/<h>`. What is built is
/// `/<h>`, not `/report.txt` with the name joined (in MEGA, display name ≠ segment at every
/// level).
#[test]
fn mega_child_for_listing_item_uses_the_row_path_not_the_name() {
    let root = sample_mega("/");
    assert_eq!(
        root.child_for_listing_item("/AbCd1234", "report.txt"),
        sample_mega("/AbCd1234")
    );
    // The same at deep levels (Seafile was only directly under the root).
    let dir = sample_mega("/AbCd1234");
    assert_eq!(
        dir.child_for_listing_item("/AbCd1234/EfGh5678", "report.txt"),
        sample_mega("/AbCd1234/EfGh5678")
    );
    // Even when rows with the same name line up, each row is a different location.
    assert_ne!(
        dir.child_for_listing_item("/AbCd1234/EfGh5678", "dup"),
        dir.child_for_listing_item("/AbCd1234/IjKl9012", "dup")
    );
}

#[test]
fn mega_is_connection() {
    let vp = sample_mega("/AbCd1234");
    assert!(vp.is_mega());
    assert!(vp.is_connection());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert!(vp.service_type().is_none());
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/AbCd1234"));
    assert_eq!(vp.to_fs_path(), PathBuf::from("/AbCd1234"));
    assert!(!sample_seafile("/", true).is_mega());
}

#[test]
fn mega_sibling_from_fs_path_keeps_the_login() {
    assert_eq!(
        sample_mega("/AbCd1234").sibling_from_fs_path(Path::new("/EfGh5678/IjKl9012")),
        sample_mega("/EfGh5678/IjKl9012")
    );
}

// ─── S3 / S3-compatible (#407) ────────────────────────────────────────

#[test]
fn test_s3_parse_default_port_when_omitted() {
    // When :port is omitted, s3=443 (HTTPS) / s3http=80 (plain HTTP).
    assert_eq!(
        VirtualPath::from_string("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com/my-bucket"),
        sample_s3("/my-bucket", true)
    );
    assert_eq!(
        VirtualPath::from_string("s3http://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com/my-bucket"),
        sample_s3("/my-bucket", false)
    );
}

#[test]
fn test_s3_short_scheme_is_https() {
    // If `s3://` were assigned to plain text, it would try to connect to the real AWS endpoint in
    // plain text and fail silently. This pins that the short spelling is HTTPS (the opposite of
    // FTP / WebDAV).
    let VirtualPath::S3 { secure, .. } = VirtualPath::from_string("s3://s3.amazonaws.com/b") else {
        panic!("s3:// must parse into the S3 variant");
    };
    assert!(secure, "s3:// must mean HTTPS");

    let VirtualPath::S3 { secure, .. } = VirtualPath::from_string("s3http://localhost:9000/b")
    else {
        panic!("s3http:// must parse into the S3 variant");
    };
    assert!(!secure, "s3http:// must mean plain HTTP");
}

#[test]
fn test_s3_parse_no_path_is_bucket_list_root() {
    assert_eq!(
        VirtualPath::from_string("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443"),
        sample_s3("/", true)
    );
}

#[test]
fn test_s3_parent_join_file_name() {
    // It goes back in the order of key hierarchy → bucket → bucket list (the root).
    assert_eq!(
        sample_s3("/my-bucket/reports/2026", true).expect_parent("s3 parent"),
        sample_s3("/my-bucket/reports", true)
    );
    assert_eq!(
        sample_s3("/my-bucket", true).expect_parent("s3 parent to root"),
        sample_s3("/", true)
    );
    assert_eq!(sample_s3("/", true).parent(), None);
    assert_eq!(
        sample_s3("/my-bucket", true).expect_join("reports"),
        sample_s3("/my-bucket/reports", true)
    );
    assert_eq!(
        sample_s3("/my-bucket/reports", true).file_name().as_deref(),
        Some("reports")
    );
    // The display name of the root (the bucket list) is the host name of the endpoint.
    assert_eq!(
        sample_s3("/", true).file_name().as_deref(),
        Some("s3.ap-northeast-1.amazonaws.com")
    );
}

#[test]
fn test_s3_is_root_location_only_for_bucket_list() {
    // The root (the bucket list) cannot be a transfer source (the guard of #1164).
    assert!(sample_s3("/", true).is_root_location());
    // A bucket is one item in the list, so it is **not rejected here** (downloading to local may be
    // allowed through). Copying within S3 needs bucket creation, so the FS side stops it.
    assert!(!sample_s3("/my-bucket", true).is_root_location());
    assert!(!sample_s3("/my-bucket/key", true).is_root_location());
}

#[test]
fn test_s3_predicates_and_boundary() {
    let vp = sample_s3("/my-bucket/reports", true);
    assert!(vp.is_s3());
    assert!(!vp.is_webdav());
    assert!(!vp.is_ftp());
    assert!(!vp.is_sftp());
    // It belongs to the connection family, so it does not enter the OAuth-based "cloud" judgment.
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // `/<bucket>/<key>` is passed to the FS operations and the transfer boundary.
    assert_eq!(vp.to_fs_path(), PathBuf::from("/my-bucket/reports"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/my-bucket/reports"));
}

#[test]
fn test_s3_fs_boundary_differs_from_to_path_buf() {
    // The same regression prevention as WebDAV (the type discovered during real-server
    // verification in #870). What is passed to the FS is `fs_boundary_path()`
    // (`/<bucket>/<key>`), and passing the canonical URL of `to_path_buf()` would produce an
    // invalid request like `PUT /s3://AKIA...@host:443/bucket/key`.
    let vp = sample_s3("/my-bucket/reports", true);
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/my-bucket/reports"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports")
    );
}

#[test]
fn test_s3_partial_eq_distinguishes_secure_endpoint_and_access_key() {
    // A difference in secure is a different endpoint.
    assert_ne!(sample_s3("/b", false), sample_s3("/b", true));
    // A difference in port is also a different endpoint.
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 9000,
            user: "AKIAEXAMPLE".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
    // **A difference in access key ID is also different** (the same endpoint is used with
    // different accounts).
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAOTHER".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
    // It is not equal to other protocols even with the same path.
    assert_ne!(
        sample_s3("/b", true),
        VirtualPath::WebDav {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAEXAMPLE".to_string(),
            path: "/b".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_s3_address_bar_path_is_human_readable() {
    let vp = sample_s3("/my-bucket/My Docs", true);
    assert_eq!(
        vp.address_bar_path(),
        "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/My Docs"
    );
}

#[test]
fn test_webdav_parse_default_port_when_omitted() {
    // When :port is omitted, davs=443 / webdav=80 (the defaults of HTTPS / HTTP).
    assert_eq!(
        VirtualPath::from_string("davs://alice@cloud.example.com/dav/files"),
        sample_webdav("/dav/files", true)
    );
    assert_eq!(
        VirtualPath::from_string("webdav://alice@cloud.example.com/dav/files"),
        sample_webdav("/dav/files", false)
    );
}

#[test]
fn test_webdav_parse_no_path_is_root() {
    assert_eq!(
        VirtualPath::from_string("davs://alice@cloud.example.com:443"),
        sample_webdav("/", true)
    );
}

#[test]
fn test_webdav_parent_join_file_name() {
    let vp = sample_webdav("/dav/files", true);
    assert_eq!(
        vp.expect_parent("webdav parent"),
        sample_webdav("/dav", true)
    );
    assert_eq!(
        sample_webdav("/dav", true).expect_parent("webdav parent2"),
        sample_webdav("/", true)
    );
    assert_eq!(sample_webdav("/", true).parent(), None);
    assert_eq!(
        sample_webdav("/dav", true).expect_join("files"),
        sample_webdav("/dav/files", true)
    );
    assert_eq!(
        sample_webdav("/dav/files", true).file_name().as_deref(),
        Some("files")
    );
    // The display name of the root `/` is the host name.
    assert_eq!(
        sample_webdav("/", true).file_name().as_deref(),
        Some("cloud.example.com")
    );
}

#[test]
fn test_webdav_normalize_resolves_dot_dot() {
    let vp = sample_webdav("/dav/a/../b/./c", true);
    assert_eq!(vp.normalize(), sample_webdav("/dav/b/c", true));
}

#[test]
fn test_webdav_predicates_and_boundary() {
    let vp = sample_webdav("/dav", true);
    assert!(vp.is_webdav());
    assert!(!vp.is_ftp());
    assert!(!vp.is_sftp());
    assert!(!vp.is_cloud());
    assert!(!vp.is_id_based());
    assert_eq!(vp.service_type(), None);
    assert_eq!(vp.as_physical_path(), None);
    // The absolute path on the server is passed to the FS operations and the transfer boundary.
    assert_eq!(vp.to_fs_path(), PathBuf::from("/dav"));
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/dav"));
}

#[test]
fn test_webdav_partial_eq_distinguishes_secure_and_endpoint() {
    // A difference in secure (webdav vs davs) is a different path (a different endpoint). The
    // default port also differs.
    assert_ne!(sample_webdav("/dav", false), sample_webdav("/dav", true));
    // A difference in port is also a different path.
    assert_ne!(
        sample_webdav("/dav", true),
        VirtualPath::WebDav {
            host: "cloud.example.com".to_string(),
            port: 8443,
            user: "alice".to_string(),
            path: "/dav".to_string(),
            secure: true,
        }
    );
    assert_ne!(sample_webdav("/dav", true), sample_webdav("/dav/x", true));
    // It is not equal to other protocols even with the same path.
    assert_ne!(
        sample_webdav("/dav", true),
        VirtualPath::Ftp {
            host: "cloud.example.com".to_string(),
            port: 443,
            user: "alice".to_string(),
            path: "/dav".to_string(),
            secure: true,
        }
    );
}

#[test]
fn test_webdav_address_bar_path_is_human_readable() {
    // The address bar shows a decoded, human-readable URL, and Enter can restore the same path.
    let vp = VirtualPath::WebDav {
        host: "cloud.example.com".to_string(),
        port: 443,
        user: "alice".to_string(),
        path: "/dav/My Docs".to_string(),
        secure: true,
    };
    assert_eq!(
        vp.address_bar_path(),
        "davs://alice@cloud.example.com:443/dav/My Docs"
    );
}

#[test]
fn test_webdav_fs_boundary_differs_from_to_path_buf() {
    // Regression prevention (discovered in the #870 GUI verification): for connection types
    // (sftp/ftp/webdav), `to_path_buf()` returns the **canonical URL** and `fs_boundary_path()`
    // returns the **absolute path on the server**.
    //
    // What is passed to the FS operations must be the latter. Passing the former gives, for WebDAV,
    // an invalid path like `MKCOL /webdav://user@host:port/new` and fails with 409 (confirmed in
    // the log of a real server). If the two were identical, a mix-up would not surface, so that
    // they **differ** is pinned here.
    let vp = sample_webdav("/dav/docs", true);
    assert_eq!(vp.fs_boundary_path(), PathBuf::from("/dav/docs"));
    assert_eq!(
        vp.to_path_buf(),
        PathBuf::from("davs://alice@cloud.example.com:443/dav/docs")
    );
    assert_ne!(
        vp.fs_boundary_path(),
        vp.to_path_buf(),
        "the path at the FS boundary and the canonical URL for display must be different things"
    );

    // FTP / SFTP have the same property (the same mix-up can occur).
    let ftp = sample_ftp("/pub", false);
    assert_eq!(ftp.fs_boundary_path(), PathBuf::from("/pub"));
    assert_ne!(ftp.fs_boundary_path(), ftp.to_path_buf());
}

// ─── Root judgment (#1164) ────────────────────────────────────────────────

/// A root is "a container in itself" and cannot be the source of a copy/move (#1164). Not only the
/// local drive / UNC share roots but also **the roots of cloud services** and **the pseudo roots
/// of sections / clouds** are covered.
#[test]
fn root_locations_cover_every_scheme() {
    let roots: Vec<(VirtualPath, &str)> = vec![
        // Local (the form that the conventional guard alone caught).
        (
            VirtualPath::Physical(PathBuf::from("C:\\")),
            "local drive root",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\server\\share")),
            "UNC share root",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\wsl.localhost\\Ubuntu")),
            "share root of a WSL distribution",
        ),
        // Section headings (#656).
        (
            VirtualPath::Physical(PathBuf::from("drives://")),
            "drives section",
        ),
        (
            VirtualPath::Physical(PathBuf::from("cloud://")),
            "cloud drives section",
        ),
        (
            VirtualPath::Physical(PathBuf::from("pinned://")),
            "Pinned section",
        ),
        (
            VirtualPath::Physical(PathBuf::from("wsl://")),
            "WSL section",
        ),
        // Pseudo roots of the clouds.
        (
            VirtualPath::Physical(PathBuf::from("sharepoint-root://")),
            "SharePoint top",
        ),
        (
            VirtualPath::Physical(PathBuf::from(
                "sharepoint-site://contoso.sharepoint.com/sites/team",
            )),
            "SharePoint site node",
        ),
        (
            VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            "OneDrive top",
        ),
        // Roots of cloud services (the source of real harm in this Issue).
        (
            VirtualPath::from_string("https://www.dropbox.com/home"),
            "Dropbox root (the form where copy_v2 became HTTP 400 in measurement)",
        ),
        (
            VirtualPath::from_string("gdrive://root"),
            "Google Drive root",
        ),
        (VirtualPath::from_string("box://0"), "Box root"),
        (VirtualPath::from_string("pcloud://d0"), "pCloud root"),
        (
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents".to_string(),
            },
            "SharePoint library root",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
                    .to_string(),
            },
            "OneDrive Business drive root",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com".to_string(),
            },
            "OneDrive Consumer drive root (0 levels. `/Documents` is 1 item directly under it, #2790)",
        ),
        // Server roots of connection FSs.
        (sample_sftp("/"), "SFTP server root"),
        (sample_ftp("/", false), "FTP server root"),
        (sample_webdav("/", true), "WebDAV server root"),
    ];

    for (vp, why) in roots {
        assert!(vp.is_root_location(), "{why}: {vp:?}");
    }
}

/// What is under a root (= 1 item inside a parent) can be transferred. Missing this would
/// **wipe out ordinary copies entirely**, so the accident is larger than that of the root
/// judgment.
#[test]
fn non_root_locations_are_transferable() {
    let non_roots: Vec<(VirtualPath, &str)> = vec![
        (
            VirtualPath::Physical(PathBuf::from("C:\\Users\\me")),
            "folder under a drive",
        ),
        (
            VirtualPath::Physical(PathBuf::from("\\\\server\\share\\dir")),
            "folder under a UNC share",
        ),
        (
            VirtualPath::from_string("https://www.dropbox.com/home/Work"),
            "Dropbox folder",
        ),
        (
            VirtualPath::from_string("gdrive://root/abc123"),
            "Google Drive folder (with a parent chain)",
        ),
        (
            VirtualPath::from_string("box://0/12345"),
            "Box folder (with a parent chain)",
        ),
        (
            VirtualPath::from_string("pcloud://d0/d12345"),
            "pCloud folder (with a parent chain)",
        ),
        (
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/team/Shared%20Documents/Reports"
                    .to_string(),
            },
            "SharePoint folder",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
                    .to_string(),
            },
            "OneDrive folder",
        ),
        (
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            "folder directly under the root of OneDrive Consumer (#2790)",
        ),
        (sample_sftp("/home/alice"), "SFTP folder"),
        (sample_ftp("/pub", false), "FTP folder"),
        (sample_webdav("/dav/docs", true), "WebDAV folder"),
        (
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\data.zip"))),
                internal_path: PathBuf::new(),
            },
            "the archive root is the archive file itself = 1 item inside the parent folder",
        ),
        (
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
            "shell namespace",
        ),
    ];

    for (vp, why) in non_roots {
        assert!(!vp.is_root_location(), "{why}: {vp:?}");
    }
}

/// The drive root of personal OneDrive is `https://onedrive.live.com` (**0 levels**), and what is
/// directly under the root is 1 item inside the parent (#2790). `parent()` had assumed the root of
/// Consumer to be 1 level, so an item directly under the root had no parent = was treated as a
/// root, and delete, copy and move stopped with "the root cannot be deleted". The spelling is
/// built with `from_string`, the same as a row of the list (the route of
/// `selection_contains_root`).
#[test]
fn onedrive_consumer_root_children_are_not_roots() {
    let root = VirtualPath::from_string("https://onedrive.live.com");
    assert!(
        root.is_root_location(),
        "the drive root is a root: {root:?}"
    );
    assert_eq!(root.parent(), None, "the drive root has no parent");
    assert!(VirtualPath::from_string("https://onedrive.live.com/").is_root_location());

    for url in [
        "https://onedrive.live.com/nf-verify-2781",
        "https://onedrive.live.com/Documents",
        "https://onedrive.live.com/photo.jpg",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(
            !vp.is_root_location(),
            "directly under the root is 1 item: {url}"
        );
        assert_eq!(
            vp.parent(),
            Some(VirtualPath::OneDrive {
                url: "https://onedrive.live.com".to_string(),
            }),
            "the parent of what is directly under the root is the drive root: {url}"
        );
    }

    // In the form where the browser's `?id=` is expanded, `personal/{cid}` is the container of the
    // drive (the same boundary as the `url_prefix` resolution on the FS side).
    let personal_root =
        VirtualPath::from_string("https://onedrive.live.com/personal/351b05e83ae50a44");
    assert!(personal_root.is_root_location(), "{personal_root:?}");
    let personal_child =
        VirtualPath::from_string("https://onedrive.live.com/personal/351b05e83ae50a44/Documents");
    assert!(!personal_child.is_root_location(), "{personal_child:?}");
    assert_eq!(personal_child.parent(), Some(personal_root));
}

/// The 1 item directly under a root is not a root in any service (the contrast of #2790). With the
/// very spelling `nf-verify-2781` that was used for cleanup in the in-app verification of #2787,
/// this pins that everything other than personal OneDrive was correct from the start.
#[test]
fn root_children_are_not_roots_across_services() {
    for url in [
        "https://onedrive.live.com/nf-verify-2781",
        "https://www.dropbox.com/home/nf-verify-2781",
        "mega://alice@example.com/AbCd1234",
        "sftp://alice@example.com:22/nf-verify-2781",
        "https://contoso-my.sharepoint.com/personal/u/Documents/nf-verify-2781",
    ] {
        let vp = VirtualPath::from_string(url);
        assert!(
            !vp.is_root_location(),
            "directly under the root is 1 item: {url} → {vp:?}"
        );
        let parent = vp
            .parent()
            .unwrap_or_else(|| panic!("there is a parent: {url}"));
        assert!(
            parent.is_root_location(),
            "the parent is a root: {url} → {parent:?}"
        );
    }
}

/// An ID-based path (Google Drive / Box) must be judged by **a match with the root ID** (#1164).
///
/// The item paths of the list are the single level `gdrive://{id}` / `box://{id}`, and even when
/// restored with `from_string` they have no parent chain. If `segments.len() <= 1` were regarded as
/// the root, **every GD / Box item** would become untransferable (the implementation of `parent()`
/// uses this level-count judgment, so it is stepped on if reused as is).
#[test]
fn id_based_single_segment_is_root_only_for_root_id() {
    for (url, expected, why) in [
        ("gdrive://root", true, "GD root ID"),
        (
            "gdrive://abc123",
            false,
            "GD list item (a single level but a child. A level-count judgment would wrongly treat it as a root)",
        ),
        ("box://0", true, "Box root ID"),
        (
            "box://12345",
            false,
            "Box list item (a single level but a child. A level-count judgment would wrongly treat it as a root)",
        ),
        ("pcloud://d0", true, "pCloud root ID"),
        (
            "pcloud://f456",
            false,
            "pCloud list item (a single level but a child. A level-count judgment would wrongly treat it as a root)",
        ),
    ] {
        let vp = VirtualPath::from_string(url);
        assert_eq!(vp.is_root_location(), expected, "{why}: {url}");
        // Pin that they cannot be told apart by a level-count judgment (a warning against misuse).
        assert!(
            vp.parent().is_some(),
            "{url}: the parent of an ID-based root is a section heading, so it cannot be judged by parent()"
        );
    }
}

/// `parent().is_none()` is no substitute for the root judgment (#1164). The roots of GD / Box /
/// Dropbox and `sharepoint-site://` return an upper node as the parent **to match the tree
/// hierarchy**, so "no parent = root" misses them.
#[test]
fn parent_is_none_is_not_a_root_test() {
    for (vp, why) in [
        (
            VirtualPath::from_string("https://www.dropbox.com/home"),
            "the parent of the Dropbox root is cloud://",
        ),
        (
            VirtualPath::from_string("gdrive://root"),
            "the parent of the GD root is cloud://",
        ),
        (
            VirtualPath::from_string("box://0"),
            "the parent of the Box root is cloud://",
        ),
        (
            VirtualPath::from_string("pcloud://d0"),
            "the parent of the pCloud root is cloud://",
        ),
        (
            VirtualPath::Physical(PathBuf::from("C:\\")),
            "the parent of the drive root is drives://",
        ),
        (
            VirtualPath::Physical(PathBuf::from(
                "sharepoint-site://contoso.sharepoint.com/sites/team",
            )),
            "the parent of the SharePoint site node is sharepoint-root://",
        ),
    ] {
        assert!(vp.is_root_location(), "{why}");
        assert!(
            vp.parent().is_some(),
            "{why} (the reason this judgment exists is that it is untransferable despite having a parent)"
        );
    }
}

// ─── from_physical_resolving_archives (internal paths inside archives for argv / IPC, #1199) ──────────
// The judgment predicate is injected, so it can be tested purely without touching the real file
// system. The production wiring that involves an existence check (`virtual_path_from_arg`) is
// covered by the tests of `infrastructure::single_instance`.

/// A predicate for tests that lists the candidates regarded as "really an archive file".
///
/// `physical` is the outermost physical archive, and `internal` specifies, with `internal_path`,
/// **an entry inside the parent archive** (the inner side of a nest). Anything not here is treated
/// as "has an archive extension but is really a directory".
fn archive_files(
    physical: &'static [&'static str],
    internal: &'static [&'static str],
) -> impl Fn(&VirtualPath) -> bool {
    move |vp: &VirtualPath| match vp {
        VirtualPath::Physical(p) => physical.iter().any(|s| p == Path::new(s)),
        VirtualPath::Archive { internal_path, .. } => {
            internal.iter().any(|s| internal_path == Path::new(s))
        }
        _ => false,
    }
}

/// A form where components continue past an archive file becomes `Archive`. If this stayed
/// `Physical`, `LocalFileSystem` would enumerate the archive as a directory and fail (#1199).
#[test]
fn resolving_archives_builds_archive_for_internal_path() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\src.zip\Report.txt"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from("Report.txt"),
        }
    );
}

/// What is under a subdirectory inside an archive is also pushed into `internal_path` by the same
/// rule.
#[test]
fn resolving_archives_keeps_internal_subdirectories() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\src.zip\docs\spec\Report.txt"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from(r"docs\spec\Report.txt"),
        }
    );
}

/// Nests (an archive inside an archive, #526 / #1094) are also assembled in multiple levels. The
/// inner entry is also checked against the real entity before being promoted. The result has the
/// same shape as the parse of `archive://`.
#[test]
fn resolving_archives_handles_nested_archives() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip\foo.txt"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
                internal_path: PathBuf::from(r"dir\inner.zip"),
            }),
            internal_path: PathBuf::from("foo.txt"),
        }
    );
    assert_eq!(
        resolved,
        VirtualPath::from_string("archive:///C:/work/outer.zip!/dir/inner.zip!/foo.txt"),
        "should match the form parsed from `archive://` (it must not become a different thing depending on the route)"
    );
}

/// When the inner archive is at the end, it is itself "1 item inside the outer archive". It is
/// not descended into.
#[test]
fn resolving_archives_treats_trailing_nested_archive_as_an_entry() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
            internal_path: PathBuf::from(r"dir\inner.zip"),
        }
    );
}

/// A form that passes the archive file itself is not split (it stays `Physical`). This points at
/// "the single item that is the archive", and the conventional handling of opening the parent
/// folder and selecting it is correct.
#[test]
fn resolving_archives_keeps_archive_file_itself_physical() {
    let path = PathBuf::from(r"C:\work\src.zip");
    assert_eq!(
        VirtualPath::from_physical_resolving_archives(
            path.clone(),
            archive_files(&[r"C:\work\src.zip"], &[]),
        ),
        VirtualPath::Physical(path)
    );
}

/// **Anything that does not exist (= is not a file) is not treated as an archive.** A directory
/// named `foo.zip` can be created, so judging by the extension alone would make a place that could
/// be opened until now unopenable.
#[test]
fn resolving_archives_ignores_directories_named_like_archives() {
    let path = PathBuf::from(r"C:\work\src.zip\Report.txt");
    assert_eq!(
        VirtualPath::from_physical_resolving_archives(path.clone(), |_| false),
        VirtualPath::Physical(path),
        "unless it is a real archive file, it should pass through as Physical"
    );
}

/// An ordinary path that contains no archive component passes through.
#[test]
fn resolving_archives_keeps_plain_paths_physical() {
    for p in [
        r"C:\work\docs\Report.txt",
        r"C:\",
        r"\\server\share\f.txt",
        "drives://",
    ] {
        let path = PathBuf::from(p);
        assert_eq!(
            VirtualPath::from_physical_resolving_archives(path.clone(), |_| true),
            VirtualPath::Physical(path),
            "{p} should stay Physical"
        );
    }
}

/// The extension judgment is case-insensitive (the same criterion as `is_archive_extension`).
/// Splitting works under UNC too.
#[test]
fn resolving_archives_is_case_insensitive_and_handles_unc() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"\\server\share\Backup.ZIP\Report.txt"),
        archive_files(&[r"\\server\share\Backup.ZIP"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                r"\\server\share\Backup.ZIP"
            ))),
            internal_path: PathBuf::from("Report.txt"),
        }
    );
}

/// **A "directory with an archive extension" inside an archive is not promoted to a nest** (PR#1205
/// review finding). A directory named `assets.zip/` can be created inside a ZIP. The listing route
/// looks at `entry.is_dir` before the extension and treats it as a `Directory`, so looking only at
/// the extension here would make **a path that can be opened in the list unopenable only from
/// argv**.
#[test]
fn resolving_archives_does_not_promote_directories_inside_an_archive() {
    let resolved = VirtualPath::from_physical_resolving_archives(
        PathBuf::from(r"C:\work\outer.zip\assets.zip\Report.txt"),
        // Only the outermost is an archive file. `assets.zip` is a directory inside the outer
        // archive.
        archive_files(&[r"C:\work\outer.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
            internal_path: PathBuf::from(r"assets.zip\Report.txt"),
        },
        "a directory should not be promoted to a nested archive and should keep being pushed as an internal path"
    );
}

// ─── from_physical_entering_archives (native notation of the address bar, #1212) ──────────
// The initial value for editing the address bar is the native notation of address_bar_path(), so
// the Enter side reinterprets it with the rule "go to that location". The only difference from the
// one for argv / IPC (where the tail is treated as 1 item) is the handling of the last component.

/// If the tail is the archive file itself (the initial value while the root of an archive is
/// displayed), it enters the contents root. `from_physical_resolving_archives` returns this as
/// `Physical` (the argv handling of opening the parent and selecting it), so using that one on the
/// address bar route would leave the same error.
#[test]
fn entering_archives_enters_trailing_archive_root() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\src.zip"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::new(),
        }
    );
    assert_eq!(
        resolved,
        VirtualPath::from_string("archive:///C:/work/src.zip!/"),
        "should match the form parsed from the `archive://` root URL (it must not become a different thing depending on the route)"
    );
}

/// A form where an internal path continues (`C:\work\src.zip\docs`) follows the same rule as
/// `from_physical_resolving_archives`.
#[test]
fn entering_archives_builds_archive_for_internal_path() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\src.zip\docs"),
        archive_files(&[r"C:\work\src.zip"], &[]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
            internal_path: PathBuf::from("docs"),
        }
    );
}

/// Even when the tail is a nested archive (the initial value while the root of an archive inside
/// an archive is displayed), if the entity is an archive file it enters the contents root one
/// level deeper.
#[test]
fn entering_archives_enters_trailing_nested_archive() {
    let resolved = VirtualPath::from_physical_entering_archives(
        PathBuf::from(r"C:\work\outer.zip\dir\inner.zip"),
        archive_files(&[r"C:\work\outer.zip"], &[r"dir\inner.zip"]),
    );
    assert_eq!(
        resolved,
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\outer.zip"))),
                internal_path: PathBuf::from(r"dir\inner.zip"),
            }),
            internal_path: PathBuf::new(),
        }
    );
}

/// **A directory named `foo.zip` is not promoted** (the same trap as the #1199 review finding P2).
/// If the entity is not an archive file, it stays `Physical` and the local FS opens it as a
/// directory.
#[test]
fn entering_archives_ignores_directories_named_like_archives() {
    let path = PathBuf::from(r"C:\work\src.zip");
    assert_eq!(
        VirtualPath::from_physical_entering_archives(path.clone(), |_| false),
        VirtualPath::Physical(path),
        "unless it is a real archive file, it should pass through as Physical"
    );
}

/// An ordinary path and pseudo root strings that contain no archive component pass through.
#[test]
fn entering_archives_keeps_plain_paths_physical() {
    for p in [
        r"C:\work\docs\Report.txt",
        r"C:\",
        r"\\server\share\f.txt",
        "drives://",
    ] {
        let path = PathBuf::from(p);
        assert_eq!(
            VirtualPath::from_physical_entering_archives(path.clone(), |_| true),
            VirtualPath::Physical(path),
            "{p} should stay Physical"
        );
    }
}

/// Removing the trailing slashes of a URL body does not break the hierarchy boundary `!/` of
/// `archive://` (#1203). The canonical form of an archive root ends with `!/`, and this `/` is not
/// a redundant separator but part of the boundary.
#[test]
fn trim_url_body_keeps_the_archive_boundary_slash() {
    const AR: &str = "archive://";
    // Archive root: the boundary `/` is kept.
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!/"),
        "/C:/work/src.zip!/"
    );
    // Only the extra ones are removed, and the 1 of the boundary is kept.
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!///"),
        "/C:/work/src.zip!/"
    );
    // The root of a nested archive is the same (the innermost boundary comes at the end).
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/outer.zip!/dir/inner.zip!//"),
        "/C:/work/outer.zip!/dir/inner.zip!/"
    );
    // The trailing slash of the subdirectory form is removed as before.
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!/docs/"),
        "/C:/work/src.zip!/docs"
    );
    // If there is no trailing `/`, nothing is done (a boundary is not created by supplying `!`).
    assert_eq!(
        trim_url_body_trailing_slashes(AR, "/C:/work/src.zip!"),
        "/C:/work/src.zip!"
    );
    assert_eq!(trim_url_body_trailing_slashes(AR, "/"), "");
    assert_eq!(trim_url_body_trailing_slashes(AR, ""), "");
}

/// Keeping `!/` is limited to `archive://` (PR#1208 review finding P2).
/// **Only the body of `archive://` can regard `!` as a boundary** — the writing side escapes a `!`
/// in a segment name to `%21` only in the URL-ization of archives, and a `!` in other schemes is
/// just a character of a directory name. If judged by `!` alone without looking at the scheme, the
/// path of `sftp://user@host/dir!/` would be `/dir!/` instead of `/dir!`, and point to a different
/// remote path.
#[test]
fn trim_url_body_strips_every_trailing_slash_for_non_archive_schemes() {
    for scheme in [
        "sftp://",
        "ftp://",
        "ftps://",
        "webdav://",
        "davs://",
        "seafile://",
        "seafilehttp://",
    ] {
        assert_eq!(
            trim_url_body_trailing_slashes(scheme, "user@host/dir!/"),
            "user@host/dir!",
            "scheme={scheme}"
        );
        assert_eq!(
            trim_url_body_trailing_slashes(scheme, "user@host/dir!///"),
            "user@host/dir!",
            "scheme={scheme}"
        );
    }
    assert_eq!(trim_url_body_trailing_slashes("box://", "0:Box//"), "0:Box");
    assert_eq!(
        trim_url_body_trailing_slashes("gdrive://", "root:Google%20Drive!/"),
        "root:Google%20Drive!"
    );

    // The form of the real harm: if the trailing `/` remains, `parse_sftp` holds a different path.
    assert_eq!(
        VirtualPath::from_string("sftp://user@host/dir!"),
        VirtualPath::Sftp {
            host: "host".into(),
            port: 22,
            user: "user".into(),
            path: "/dir!".into(),
        }
    );
    assert_ne!(
        VirtualPath::from_string("sftp://user@host/dir!/"),
        VirtualPath::from_string("sftp://user@host/dir!")
    );
}

/// A URL that kept the boundary returns to the archive root in the parser (the flip side of the
/// real harm of #1203). It also pins the contrast that an isolated `!` falls to a physical path
/// rather than the contents of an archive.
#[test]
fn archive_root_url_round_trips_only_with_the_boundary_slash() {
    let root = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
        internal_path: PathBuf::from(""),
    };
    let url = root.to_input_default();
    assert_eq!(url, "archive:///C:/work/src.zip!/");
    assert_eq!(VirtualPath::from_string(&url), root);

    // If the boundary `/` is dropped, `split("!/")` loses the hierarchy (the symptom before the
    // fix).
    assert_eq!(
        VirtualPath::from_string("archive:///C:/work/src.zip!"),
        VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip!"))
    );
}

// ─── WPD (#1401) ──────────────────────────────────────────────────────

/// A device name and path containing whitespace, parentheses and Japanese come back to the
/// original through the canonical URL. The root is the same location with or without the trailing
/// `/`.
#[test]
fn test_wpd_roundtrip() {
    for (device, path) in [
        ("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
        ("私のスマホ", "/"),
        ("Canon EOS", "/SD card/DCIM/100CANON"),
    ] {
        let original = sample_wpd(device, path);
        let url = original.to_canonical_url();
        assert!(url.starts_with("wpd://"), "{url}");
        assert!(!url.contains(' '), "whitespace is encoded: {url}");
        assert_eq!(VirtualPath::from_string(&url), original, "{url}");
    }
    // Input typed by hand with raw whitespace and Japanese can be read as is as well.
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel 8 (2)/内部共有ストレージ/DCIM/写真 1.jpg"),
        sample_wpd("Pixel 8 (2)", "/内部共有ストレージ/DCIM/写真 1.jpg"),
    );
    // Variation in the spelling of the root.
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel/"),
        VirtualPath::from_string("wpd://Pixel")
    );
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel"),
        sample_wpd("Pixel", "/")
    );
    // The separator may be `\` too, and empty segments are folded. The spelling of the scheme is
    // case-insensitive.
    assert_eq!(
        VirtualPath::from_string(r"WPD://Pixel\a\\b/"),
        sample_wpd("Pixel", "/a/b")
    );
    // A `wpd://` with an empty device name does not become Wpd.
    assert!(!VirtualPath::from_string("wpd://").is_wpd());
    assert!(!VirtualPath::from_string("wpd:///a").is_wpd());
}

/// The address bar shows an unencoded notation, and retyping it by hand returns to the same
/// location.
#[test]
fn test_wpd_address_bar_path() {
    let p = sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM");
    assert_eq!(
        p.address_bar_path(),
        "wpd://Pixel 8/内部共有ストレージ/DCIM"
    );
    assert_eq!(VirtualPath::from_string(&p.address_bar_path()), p);
}

/// The parent chain is `wpd://dev/a/b` → `wpd://dev/a` → `wpd://dev/` → `devices://` → none.
#[test]
fn test_wpd_parent_chain() {
    let mut chain = Vec::new();
    let mut cur = Some(VirtualPath::from_string("wpd://dev/a/b"));
    while let Some(p) = cur {
        cur = p.parent();
        chain.push(p);
    }
    assert_eq!(
        chain,
        vec![
            VirtualPath::from_string("wpd://dev/a/b"),
            VirtualPath::from_string("wpd://dev/a"),
            VirtualPath::from_string("wpd://dev/"),
            VirtualPath::Physical(PathBuf::from("devices://")),
        ]
    );
    // Only the root is a "root", and what is directly under a storage is 1 item in the list.
    assert!(VirtualPath::from_string("wpd://dev/").is_root_location());
    assert!(!VirtualPath::from_string("wpd://dev/storage").is_root_location());
}

/// The device name is case-insensitive (the same as the matching of `WpdDevices::resolve`). The
/// path is case-sensitive.
#[test]
fn test_wpd_device_case_insensitive_eq() {
    assert_eq!(
        VirtualPath::from_string("wpd://Pixel/a"),
        VirtualPath::from_string("wpd://pixel/a")
    );
    assert_ne!(
        VirtualPath::from_string("wpd://Pixel/A"),
        VirtualPath::from_string("wpd://Pixel/a")
    );
    assert_ne!(
        VirtualPath::from_string("wpd://Pixel/a"),
        VirtualPath::from_string("wpd://Pixel2/a")
    );
}

/// Joining a child is `/`-separated. Even at the root it does not become a double `/`. The display
/// name of the root is the device name.
#[test]
fn test_wpd_join_child() {
    let root = VirtualPath::from_string("wpd://Pixel 8/");
    let storage = root.join("内部共有ストレージ").unwrap();
    assert_eq!(storage, sample_wpd("Pixel 8", "/内部共有ストレージ"));
    let leaf = storage.join("DCIM").unwrap();
    assert_eq!(leaf, sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM"));
    assert_eq!(root.file_name().as_deref(), Some("Pixel 8"));
    assert_eq!(leaf.file_name().as_deref(), Some("DCIM"));
    // A row of the list (a child of `devices://`) has its value become the location as is.
    let section = VirtualPath::Physical(PathBuf::from("devices://"));
    assert_eq!(
        section.child_for_listing_item("wpd://Pixel%208/", "Pixel 8"),
        root
    );
    // The path at the FS boundary is the path inside the device.
    assert_eq!(leaf.to_fs_path(), PathBuf::from("/内部共有ストレージ/DCIM"));
    assert_eq!(
        leaf.sibling_from_fs_path(Path::new("/内部共有ストレージ/DCIM/a.jpg")),
        sample_wpd("Pixel 8", "/内部共有ストレージ/DCIM/a.jpg")
    );
}

#[test]
fn with_connection_user_replaces_only_the_user_of_sftp_ftp_and_webdav() {
    let sftp = VirtualPath::Sftp {
        host: "h".into(),
        port: 2222,
        user: "alice".into(),
        path: "/a/b".into(),
    };
    assert_eq!(
        sftp.with_connection_user("bob"),
        Some(VirtualPath::Sftp {
            host: "h".into(),
            port: 2222,
            user: "bob".into(),
            path: "/a/b".into(),
        })
    );
    let ftp = VirtualPath::Ftp {
        host: "h".into(),
        port: 21,
        user: "alice".into(),
        path: "/a".into(),
        secure: true,
    };
    assert_eq!(
        ftp.with_connection_user("bob"),
        Some(VirtualPath::Ftp {
            host: "h".into(),
            port: 21,
            user: "bob".into(),
            path: "/a".into(),
            secure: true,
        })
    );
    let dav = VirtualPath::WebDav {
        host: "h".into(),
        port: 80,
        user: "alice".into(),
        path: "/d".into(),
        secure: false,
    };
    assert_eq!(
        dav.with_connection_user("bob"),
        Some(VirtualPath::WebDav {
            host: "h".into(),
            port: 80,
            user: "bob".into(),
            path: "/d".into(),
            secure: false,
        })
    );
}

#[test]
fn with_connection_user_is_none_for_the_same_user() {
    let sftp = VirtualPath::Sftp {
        host: "h".into(),
        port: 22,
        user: "alice".into(),
        path: "/".into(),
    };
    assert_eq!(sftp.with_connection_user("alice"), None);
}

#[test]
fn with_connection_user_is_none_where_the_user_is_part_of_the_identity() {
    let s3 = VirtualPath::S3 {
        host: "h".into(),
        port: 443,
        user: "AKIA".into(),
        path: "/b".into(),
        secure: true,
    };
    let seafile = VirtualPath::Seafile {
        host: "h".into(),
        port: 443,
        user: "alice".into(),
        path: "/".into(),
        secure: true,
    };
    let mega = VirtualPath::Mega {
        user: "alice".into(),
        path: "/".into(),
    };
    let physical = VirtualPath::Physical(PathBuf::from("C:\\x"));
    for p in [s3, seafile, mega, physical] {
        assert_eq!(p.with_connection_user("bob"), None, "{p:?}");
    }
}

#[test]
fn with_connection_user_rewrites_the_base_of_a_search() {
    let query = Box::new(SearchQuery::new("q"));
    let base = VirtualPath::Sftp {
        host: "h".into(),
        port: 22,
        user: "alice".into(),
        path: "/".into(),
    };
    let search = VirtualPath::Search {
        base: Box::new(base),
        query: query.clone(),
    };
    assert_eq!(
        search.with_connection_user("bob"),
        Some(VirtualPath::Search {
            base: Box::new(VirtualPath::Sftp {
                host: "h".into(),
                port: 22,
                user: "bob".into(),
                path: "/".into(),
            }),
            query: query.clone(),
        })
    );
    let local = VirtualPath::Search {
        base: Box::new(VirtualPath::Physical(PathBuf::from("C:\\"))),
        query,
    };
    assert_eq!(local.with_connection_user("bob"), None);
}

/// The number of `Search` levels from the outside in.
fn search_depth(vp: &VirtualPath) -> usize {
    let mut depth = 0;
    let mut vp = vp;
    while let VirtualPath::Search { base, .. } = vp {
        depth += 1;
        vp = base;
    }
    depth
}

/// The number of `Archive` levels from the outside in.
fn archive_depth(vp: &VirtualPath) -> usize {
    let mut depth = 0;
    let mut vp = vp;
    while let VirtualPath::Archive { archive_path, .. } = vp {
        depth += 1;
        vp = archive_path;
    }
    depth
}

/// A `search://` nested far past any real one is left unparsed instead of recursing once per
/// level (#3247). Without the limit this exhausts the stack and takes the test binary down.
#[test]
fn deeply_nested_search_is_left_unparsed() {
    let nested = "search://".repeat(100_000) + r"C:\x";
    assert_eq!(
        VirtualPath::from_string(&nested),
        VirtualPath::Physical(PathBuf::from(&nested))
    );
}

/// The limit counts levels reached through the `base=` escape form too, and the whole location is
/// left unparsed, not only its innermost base (#3247).
#[test]
fn search_nesting_counts_levels_through_the_base_key() {
    let limit = super::parser::MAX_LOCATION_NESTING;
    let positional = |levels: usize| "search://".repeat(levels) + r"C:\x";
    let wrapped = |inner: &str| format!("search://?base={}&q=a", urlencoding::encode(inner));

    let at_limit = VirtualPath::from_string(&wrapped(&positional(limit - 1)));
    assert_eq!(search_depth(&at_limit), limit, "{at_limit:?}");
    assert_eq!(
        search_depth(&VirtualPath::from_string(&positional(limit))),
        limit
    );

    for past_limit in [wrapped(&positional(limit)), positional(limit + 1)] {
        assert_eq!(
            VirtualPath::from_string(&past_limit),
            VirtualPath::Physical(PathBuf::from(&past_limit)),
            "{past_limit}"
        );
    }
}

/// An `archive://` with more `!/` levels than the limit is left unparsed, so no box chain deep
/// enough to exhaust the stack on drop is built (#3247). Up to the limit it parses as before.
#[test]
fn deeply_nested_archive_is_left_unparsed() {
    let limit = super::parser::MAX_LOCATION_NESTING;
    let archive = |levels: usize| format!("archive:///C:/a.zip{}", "!/b.zip".repeat(levels));

    let at_limit = VirtualPath::from_string(&archive(limit));
    assert_eq!(archive_depth(&at_limit), limit, "{at_limit:?}");

    for levels in [limit + 1, 100_000] {
        let past_limit = archive(levels);
        assert_eq!(
            VirtualPath::from_string(&past_limit),
            VirtualPath::Physical(PathBuf::from(&past_limit)),
            "{levels} levels"
        );
    }
}

// ===== A drive-like name inside an archive folder (#3250) =====

fn archive_at(internal: &str) -> VirtualPath {
    VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\drive.zip"))),
        internal_path: PathBuf::from(internal),
    }
}

fn internal_of(path: &VirtualPath) -> PathBuf {
    match path {
        VirtualPath::Archive { internal_path, .. } => internal_path.clone(),
        other => panic!("not an archive path: {other:?}"),
    }
}

/// `Path::join` reads `C:x.txt` as a drive-relative path and replaces the parent with it, so the
/// row `d/C:x.txt` turned into the root entry `C:x.txt` — a tag attached to the row in `d` went to
/// that other entry (measured on the real machine). The parent must survive the join.
#[test]
fn joining_a_drive_like_name_inside_an_archive_keeps_the_parent() {
    let child = archive_at("d").expect_join("C:x.txt");
    let internal = internal_of(&child);
    assert_eq!(internal, PathBuf::from(r"d\C:x.txt"));
    assert_eq!(
        internal.components().count(),
        2,
        "the parent `d` must stay in front of the name: {internal:?}"
    );
    assert_ne!(child, archive_at("").expect_join("C:x.txt"));
    // An ordinary name is joined exactly as before.
    assert_eq!(
        internal_of(&archive_at("d").expect_join("a.txt")),
        PathBuf::from(r"d\a.txt")
    );
    // At the archive root the name is the root entry itself.
    assert_eq!(
        internal_of(&archive_at("").expect_join("C:x.txt")),
        PathBuf::from("C:x.txt")
    );
}

/// `normalize` rebuilds the path by pushing its components, which drops the parent in the same way
/// (`d\C:x.txt` → `C:x.txt`). The usual `.` / `..` rules still apply to such a path.
#[test]
fn normalizing_an_archive_path_keeps_a_drive_like_component() {
    assert_eq!(
        internal_of(&archive_at(r"d\C:x.txt").normalize()),
        PathBuf::from(r"d\C:x.txt")
    );
    assert_eq!(
        internal_of(&archive_at(r"d\.\e\..\C:x.txt").normalize()),
        PathBuf::from(r"d\C:x.txt")
    );
    // A path without such a name is normalized exactly as before.
    assert_eq!(
        internal_of(&archive_at(r"d\.\e\..\a.txt").normalize()),
        normalize_path_buf(Path::new(r"d\.\e\..\a.txt"))
    );
}

/// A drive-like name at the archive root is the first component, which `Path` parses as a disk
/// prefix; the push-based normalization added a root separator after it (`C:x.zip` →
/// `C:\x.zip`), so the refusal named an entry the archive does not hold (#3292).
#[test]
fn normalizing_a_drive_like_name_at_the_archive_root_keeps_its_spelling() {
    assert_eq!(
        internal_of(&archive_at("C:x.zip").normalize()),
        PathBuf::from("C:x.zip")
    );
    assert_eq!(
        internal_of(&archive_at("C:sub").normalize()),
        PathBuf::from("C:sub")
    );
    // The usual `.` / `..` rules still apply below it.
    assert_eq!(
        internal_of(&archive_at(r"C:sub\.\e\..\a.txt").normalize()),
        PathBuf::from(r"C:sub\a.txt")
    );
    // Only the name right after the prefix belongs to it.
    assert_eq!(
        internal_of(&archive_at(r"C:a\b").normalize()),
        PathBuf::from(r"C:a\b")
    );
    // `Path` parses `C:.` / `C:..` as the prefix and a `.` / `..` step, but they are names: going
    // up from `C:` would turn `C:..` into the archive root and `C:..\x` into the root entry `x`.
    assert_eq!(
        internal_of(&archive_at("C:..").normalize()),
        PathBuf::from("C:..")
    );
    assert_eq!(
        internal_of(&archive_at(r"C:..\x").normalize()),
        PathBuf::from(r"C:..\x")
    );
    assert_eq!(
        internal_of(&archive_at("C:.").normalize()),
        PathBuf::from("C:.")
    );
}
