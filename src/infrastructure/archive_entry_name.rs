//! Entry-name normalization shared by the archive providers that list names as the container
//! stores them (tar, 7z, rar, lzh, and zip through `zip_utils::normalize_path`) (#3050 / #3078 /
//! #3193).

/// Aligns an entry name (or a requested internal path) to the form the tree is built from:
/// `/`-separated, no trailing `/`, and **no `.` segments** (#3050, #3078).
///
/// Archivers that pack a directory as `.` write `./`, `./dir/`, `./one.txt`, … and the
/// providers get the name as it is. Unless the `.` segments are dropped here, every entry lands
/// below a directory named `.`. Known writers:
///
/// - tar: `tar -cf x.tar -C dir .` (GNU tar and the bsdtar shipped with Windows).
/// - 7z: Windows' built-in `tar.exe -a -cf x.7z .` (bsdtar 3.8.9) writes `.`, `./folder`,
///   `./hello.txt`.
/// - zip: the same `tar.exe -a -cf x.zip .` writes `./`, `./folder/`, `./hello.txt` (#3193).
/// - rar: no writer measured (WinRAR is not at hand), but unrar returns the raw header name when
///   listing, so a `./` name from any tool reaches here as it is.
///
/// lzh goes through here too, but its `decode_path_bytes` already drops `.` and `..` components
/// while decoding, so the rule never fires there.
///
/// A bare `./` becomes empty and is skipped as the root itself, the same as the extracting side,
/// where `safe_out_path` skips `Component::CurDir`. Only `.` is dropped: `..`, dot-prefixed names
/// such as `.hidden`, and empty segments (a leading `/`) are kept as they are.
pub(crate) fn normalize_entry_path(name: &str) -> String {
    name.replace('\\', "/")
        .trim_end_matches('/')
        .split('/')
        .filter(|s| *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether `raw` only matches its normalized form after `.` segments are dropped (`./a`, `.`,
/// `a/./b`); a spelling that differs only in separators or a trailing `/` is still plain.
///
/// Precedence rule for providers that find an entry by name (#3078, PR #3195): when an archive
/// stores both `./report.txt` and `report.txt`, the entry whose raw spelling already equals the
/// request (separators unified, trailing `/` trimmed) wins over one that matches only after the
/// `.` segments are dropped, as it did before `.` segments were normalized. Among entries of the
/// same kind the first still wins.
pub(crate) fn spells_dot_segments(raw: &str) -> bool {
    normalize_entry_path(raw) != raw.replace('\\', "/").trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `spells_dot_segments` is true only when dropping `.` segments changes the spelling.
    #[test]
    fn spells_dot_segments_only_for_dot_spellings() {
        for (raw, expected) in [
            ("./a", true),
            (".", true),
            ("a/./b", true),
            ("a", false),
            ("dir/", false),
            ("a\\b", false),
            ("..", false),
            (".hidden", false),
        ] {
            assert_eq!(
                spells_dot_segments(raw),
                expected,
                "spells_dot_segments({raw:?})"
            );
        }
    }

    /// `normalize_entry_path` drops only the `.` segments (#3050): a bare `./` becomes the root,
    /// and `..`, dot-prefixed names and the other spellings stay as they were.
    #[test]
    fn normalize_entry_path_drops_only_dot_segments() {
        for (raw, expected) in [
            ("./", ""),
            (".", ""),
            ("././", ""),
            ("./a.txt", "a.txt"),
            ("././a/b/", "a/b"),
            ("a/./b", "a/b"),
            ("a/.", "a"),
            (".\\a\\b", "a/b"),
            // Kept as they were.
            ("a\\b", "a/b"),
            ("dir/", "dir"),
            ("..", ".."),
            ("../a", "../a"),
            (".hidden", ".hidden"),
            ("./.hidden/x", ".hidden/x"),
            ("a..b/c", "a..b/c"),
            ("/abs/x", "/abs/x"),
            ("", ""),
        ] {
            assert_eq!(
                normalize_entry_path(raw),
                expected,
                "normalize_entry_path({raw:?})"
            );
        }
    }
}
