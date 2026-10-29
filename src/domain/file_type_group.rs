//! The single definition of extension groups (executable / archive / image / video / audio /
//! document).
//!
//! It was originally defined inside [`virtual_path::search_query`](crate::domain::virtual_path)
//! exclusively for the `type=` filter of `search://` (#650), but the per-extension color display
//! (#865) needed the same "extension → group" mapping, so it was lifted to **directly under domain,
//! depending on neither search nor drawing**.
//!
//! If the extension table were kept in two places, an accident where only one is updated and the
//! other slips through (a failure of the same kind occurred in #866) would happen, so the group
//! names, extensions and the enumeration are all generated from one invocation of
//! [`file_type_groups!`]. Add one line for a group and `ALL`, `parse` and `extensions` all follow at
//! the same time.

/// Generates the enum, names, extension tables and the full enumeration together from the group
/// definitions.
///
/// Each line is `Variant => "url notation", [extensions…]`. A pseudo group that is not judged by
/// extension (`Folder` / `File`) is written with an empty list.
macro_rules! file_type_groups {
    ($(
        $(#[$meta:meta])*
        $variant:ident => $name:literal, [$($ext:literal),* $(,)?]
    );* $(;)?) => {
        /// An extension group (`type=image`, etc.). Equivalent to Dolphin's DolphinQuery.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum FileTypeGroup {
            $(
                $(#[$meta])*
                $variant,
            )*
        }

        impl FileTypeGroup {
            /// All groups. Used for enumeration by the tests that watch the completeness and
            /// duplication of the table (whether extensions are duplicated between groups, and
            /// whether a default color is assigned to every group that has extensions).
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// The notation in URLs / Omnibar / the config file.
            pub fn as_str(&self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// The inverse conversion of [`as_str`](Self::as_str). `None` for an unknown name.
            pub fn parse(s: &str) -> Option<Self> {
                match s {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// The extensions belonging to this group (lowercase, without the dot).
            /// `Folder` / `File` are empty because they are judged by the kind of item, not by
            /// extension.
            pub fn extensions(&self) -> &'static [&'static str] {
                match self {
                    $(Self::$variant => &[$($ext),*],)*
                }
            }

            /// The group an extension (lowercase, without the dot) belongs to. `None` if it is not
            /// in the table.
            ///
            /// Extensions are not duplicated between groups (`extensions_are_unique_across_groups`),
            /// so at most one group matches. The table has only a few dozen words, so it is looked
            /// up linearly — the caller (the file type summary #1467) looks up only as many times as
            /// there are rows after aggregation. Drawing, which looks up per row, should build its
            /// own `HashMap` (`FileColorTable`).
            pub fn for_extension(ext: &str) -> Option<Self> {
                Self::ALL
                    .iter()
                    .find(|g| g.extensions().contains(&ext))
                    .copied()
            }
        }
    };
}

file_type_groups! {
    /// Executables, installers and scripts (#865).
    Executable => "executable", [
        "exe", "com", "bat", "cmd", "ps1", "msi", "msix", "appx", "scr", "vbs", "vbe", "wsf",
    ];
    Image => "image", [
        "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "svg", "ico", "heic",
        "heif", "avif", "psd", "raw", "cr2", "nef", "arw", "dng",
    ];
    Audio => "audio", [
        "mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "opus", "wma", "aiff", "aif",
        "alac", "mid", "midi",
    ];
    Video => "video", [
        "mp4", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm", "mpg", "mpeg", "mts",
        "m2ts", "ts", "3gp",
    ];
    Document => "document", [
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "odt",
        "ods", "odp", "csv", "epub", "html", "htm", "xml", "json",
    ];
    Archive => "archive", [
        "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "lzh",
        "lha", "cab", "iso",
    ];
    /// Folders only (a pseudo group exclusively for search).
    Folder => "folder", [];
    /// Everything other than folders (a pseudo group exclusively for search).
    File => "file", [];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn extensions_are_unique_across_groups() {
        // The extension → color table (`FileColorTable`) is built by `insert`ing in group order, so
        // if there is a duplicate the group inserted later overwrites the earlier one = the color of
        // the earlier group quietly stops appearing. The `type=` of search looks up the same table,
        // so the impact is not limited to coloring. It fails here when the table is extended.
        let mut owner: HashMap<&str, &'static str> = HashMap::new();
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                if let Some(prev) = owner.insert(ext, group.as_str()) {
                    panic!(
                        "extension {ext} is duplicated between {prev} and {}",
                        group.as_str()
                    );
                }
            }
        }
    }

    #[test]
    fn extensions_are_lowercase_and_dotless() {
        // The lookup sides (`FileColorTable::color_for_extension` / `matches` of search) both match
        // with extensions normalized to lowercase without the dot, so if uppercase or a dot is mixed
        // into the table side, only that row never matches again.
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                assert!(
                    !ext.is_empty() && !ext.starts_with('.') && ext.to_lowercase() == *ext,
                    "{ext} ({}) is not lowercase and dotless",
                    group.as_str()
                );
            }
        }
    }

    #[test]
    fn pseudo_groups_have_no_extensions() {
        assert!(FileTypeGroup::Folder.extensions().is_empty());
        assert!(FileTypeGroup::File.extensions().is_empty());
    }

    #[test]
    fn for_extension_finds_the_owning_group() {
        // Every extension in the table must come back to the group it is listed in (this fails if
        // `for_extension` becomes an implementation that looks at only part of the table).
        for group in FileTypeGroup::ALL {
            for ext in group.extensions() {
                assert_eq!(
                    FileTypeGroup::for_extension(ext),
                    Some(*group),
                    "{ext} does not come back to {}",
                    group.as_str()
                );
            }
        }
    }

    #[test]
    fn for_extension_is_none_outside_the_table() {
        assert_eq!(FileTypeGroup::for_extension("unknownext"), None);
        // The lookup side promises to normalize to lowercase without the dot before passing, so
        // uppercase does not match.
        assert_eq!(FileTypeGroup::for_extension("JPG"), None);
        assert_eq!(FileTypeGroup::for_extension(""), None);
    }

    #[test]
    fn name_round_trips() {
        for group in FileTypeGroup::ALL {
            assert_eq!(FileTypeGroup::parse(group.as_str()), Some(*group));
        }
        assert_eq!(FileTypeGroup::parse("nope"), None);
    }
}
