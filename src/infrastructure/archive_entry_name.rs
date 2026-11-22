//! Entry-name normalization shared by the archive providers that list names as the container
//! stores them (tar, 7z, rar, lzh) (#3050 / #3078).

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

#[cfg(test)]
mod tests {
    use super::*;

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
