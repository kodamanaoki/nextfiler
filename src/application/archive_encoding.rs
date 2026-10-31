//! File name encoding of archives (#1502).
//!
//! A ZIP entry name does not carry in the archive itself "which character encoding it is written
//! in" unless general purpose bit flag 11 (the UTF-8 flag) is set. NextFiler uses the setting
//! `zip_filename_encoding` (the system's ANSI code page is saved on first launch) as the default,
//! but a case where **the right answer differs per archive**, such as opening a ZIP from a
//! Chinese-speaking region on Japanese Windows, cannot be rescued by one global value. This is that
//! rescue, and it holds an override per archive.
//!
//! # Hand out the same value to the browsing side and the extraction side (the invariant of #1283)
//!
//! The ZIP code page is used by **both browsing (the list opened as `archive://`) and extraction
//! (the extract command)**. If it is handed to only one of them, the names shown in the list and
//! the extracted file names of the same archive diverge. #1283 protected it in the form "`main.rs`
//! hands one value to both".
//!
//! Once per-archive overrides come in, it can no longer be expressed as "one value", so it is
//! generalized to the form that **hands the same resolver to both**. Both the browsing side
//! [`ZipArchiveProvider`] and the extraction side [`LocalFileSystem`] receive the physical path of
//! the target archive on every call, so looking this up with that path makes the answers of both
//! sides necessarily agree ([`code_page_for`](ArchiveEncoding::code_page_for) is the single
//! decision point).
//!
//! [`ZipArchiveProvider`]: crate::infrastructure::zip_provider::ZipArchiveProvider
//! [`LocalFileSystem`]: crate::infrastructure::local_filesystem::LocalFileSystem
//!
//! # Per-format default (#1633)
//!
//! The target is not only ZIP. LZH does not even have anything equivalent to the UTF-8 flag in its
//! header, so it needs the same rescue. However, **the default is not a setting value** — real LZH
//! files are almost all made with tools of the Japanese-speaking world, and CP932 applies even when
//! the viewer's ACP is 1252. So the format side declares its own default with
//! [`ArchiveProvider::filename_code_page_default`], and
//! [`code_page_for_format`](ArchiveEncoding::code_page_for_format) falls through in the order
//! **override → format default → setting**. Since this is in one place, the value used for decoding
//! and the "default" shown in the popup do not split.
//!
//! [`ArchiveProvider::filename_code_page_default`]:
//!     crate::domain::archive_provider::ArchiveProvider::filename_code_page_default
//!
//! # Per physical archive
//!
//! The unit of an override is **an archive that exists as a physical file**. An archive within an
//! archive (nested) is opened by writing the inner one out to a temporary file, so the physical
//! path the provider receives is a temporary path that changes on every run, and it structurally
//! does not correspond to a path the user can point at. Nesting is out of scope (the UI side drops
//! it at the time it resolves the target).
//!
//! # Session only
//!
//! The override is not written to the settings file. It is a temporary rescue, "this archive is
//! garbled so read it differently", and not the kind of setting you want remembered until the next
//! launch. To change it permanently, fix the default itself (`zip_filename_encoding`).

use std::path::Path;
use std::sync::RwLock;

/// One candidate listed in the manual-specification popup (#1502).
pub struct CodePageChoice {
    /// Windows code page number. The same as the value written in the setting
    /// `zip_filename_encoding`.
    pub code_page: u32,
    /// Display name. Encoding names are proper nouns, so they are not i18n'd (the same treatment as
    /// #1361). The number is shown alongside so that it can be used as is when copying it
    /// permanently into the settings file.
    pub label: &'static str,
}

/// The canonical list of candidates listed in the popup (#1502).
///
/// Lists **the code pages actually used for ZIP entry names**.
/// [`TextEncoding::MENU_CANDIDATES`](crate::application::preview::TextEncoding::MENU_CANDIDATES) is
/// not reused — that one is the candidates for text **content**, and includes ones such as UTF-16
/// and ISO-2022-JP that do not appear as ZIP names, while on the contrary it lacks CP437 / CP850,
/// which DOS-era archives use. This is one step further out than "what is shown as the whole of the
/// same type is made a separate constant" (#1361): **the vocabulary itself is different**.
///
/// The order is Unicode → Japanese → other CJK → DOS → the national languages of Windows.
pub const MENU_CANDIDATES: &[CodePageChoice] = &[
    CodePageChoice {
        code_page: 65001,
        label: "UTF-8 (65001)",
    },
    CodePageChoice {
        code_page: 932,
        label: "Shift_JIS (932)",
    },
    CodePageChoice {
        code_page: 936,
        label: "GBK (936)",
    },
    CodePageChoice {
        code_page: 949,
        label: "UHC (949)",
    },
    CodePageChoice {
        code_page: 950,
        label: "Big5 (950)",
    },
    CodePageChoice {
        code_page: 437,
        label: "OEM US (437)",
    },
    CodePageChoice {
        code_page: 850,
        label: "OEM Latin-1 (850)",
    },
    CodePageChoice {
        code_page: 1250,
        label: "Windows-1250 (1250)",
    },
    CodePageChoice {
        code_page: 1251,
        label: "Windows-1251 (1251)",
    },
    CodePageChoice {
        code_page: 1252,
        label: "Windows-1252 (1252)",
    },
    CodePageChoice {
        code_page: 874,
        label: "Windows-874 (874)",
    },
];

/// The decision point of the file name encoding of archives (#1502).
///
/// Holds one default and an override per physical archive. Exactly **one** is made for the whole
/// app, and the same `Arc` is handed to both the browsing side and the extraction side (see the
/// description of the module).
pub struct ArchiveEncoding {
    /// The code page used when there is no override. The setting `zip_filename_encoding` (UTF-8 if
    /// not yet determined).
    default_code_page: u32,
    /// Pairs of the UTF-16 sequence of a physical archive path (unconverted) and a code page.
    ///
    /// **Not a `HashMap`.** "Whether it is the same archive" is decided by the Windows ordinal,
    /// case-insensitive comparator ([`same_archive`]), and there is no way to make a hash
    /// consistent with it, so entries are matched linearly. The number of entries is **the number
    /// of archives the user specified in this session** (normally 0 to a few), and if nothing is
    /// specified, the comparison itself never runs.
    overrides: RwLock<Vec<(Vec<u16>, u32)>>,
}

/// Whether two paths point at the same archive. **The only rule for "is it the same archive"**
/// (#1502).
///
/// The lookup of an override ([`ArchiveEncoding::override_for`]) and the decision of which tabs to
/// sweep out after a specification must **always go through this one**. If only one of them writes
/// a different way of folding, they diverge in the form "the override took effect but the sweep did
/// not run" (or the reverse).
///
/// The decision itself is delegated to [`path_identity::same_path`]. The reasons are collected in
/// the doc of that function (that it must be an ordinal comparison, that it must not go through
/// `String`, and that it must not bring in I/O).
///
/// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
pub fn same_archive(left: &Path, right: &Path) -> bool {
    crate::infrastructure::path_identity::same_path(left, right)
}

impl ArchiveEncoding {
    /// Builds with the default code page specified.
    pub fn new(default_code_page: u32) -> Self {
        Self {
            default_code_page,
            overrides: RwLock::new(Vec::new()),
        }
    }

    /// The code page used when there is no override (the setting `zip_filename_encoding`).
    pub fn default_code_page(&self) -> u32 {
        self.default_code_page
    }

    /// The code page that decodes the entry names of `archive_path`. **The only decision point of
    /// the browsing side and the extraction side**.
    ///
    /// The entry point for a format that has no per-format default (ZIP). For a format that has
    /// one, use [`code_page_for_format`](Self::code_page_for_format).
    pub fn code_page_for(&self, archive_path: &Path) -> u32 {
        self.code_page_for_format(archive_path, None)
    }

    /// The decision point that takes the default of the format
    /// ([`ArchiveProvider::filename_code_page_default`]) into account (#1633).
    ///
    /// The priority order is **per-archive override → format default → setting
    /// `zip_filename_encoding`**. The format default takes priority over the setting because it is
    /// a value declared as "decided by the origin of the archive, not by the viewer's environment"
    /// (CP932 of LZH). Only an override the user explicitly chose overrides it.
    ///
    /// [`ArchiveProvider::filename_code_page_default`]:
    ///     crate::domain::archive_provider::ArchiveProvider::filename_code_page_default
    pub fn code_page_for_format(&self, archive_path: &Path, format_default: Option<u32>) -> u32 {
        self.override_for(archive_path)
            .unwrap_or_else(|| self.effective_default(format_default))
    }

    /// The value used when there is no override. The "default" display of the specification popup
    /// also looks up here (#1633).
    pub fn effective_default(&self, format_default: Option<u32>) -> u32 {
        format_default.unwrap_or(self.default_code_page)
    }

    /// The value if `archive_path` has a manual specification (`None` if not).
    ///
    /// Unlike [`code_page_for`](Self::code_page_for), it **does not fall back to the default**. The
    /// check position of the popup is decided by "whether it is specified", and it must distinguish
    /// the state of having chosen a value that happens to equal the default from the state of
    /// having specified nothing.
    pub fn override_for(&self, archive_path: &Path) -> Option<u32> {
        use crate::infrastructure::path_identity;

        let entries = self.overrides.read().ok()?;
        if entries.is_empty() {
            // Having no specification at all is the normal state. Leave without calling the
            // comparator.
            return None;
        }
        let wide = path_identity::wide(archive_path);
        entries
            .iter()
            .find(|(stored, _)| path_identity::same_wide(stored, &wide))
            .map(|(_, code_page)| *code_page)
    }

    /// Sets the manual specification of `archive_path` (`None` clears it = returns to the default).
    pub fn set_override(&self, archive_path: &Path, code_page: Option<u32>) {
        use crate::infrastructure::path_identity;

        let wide = path_identity::wide(archive_path);
        let Ok(mut entries) = self.overrides.write() else {
            return;
        };
        // If an existing spelling remains, it becomes unclear which one hits in the next lookup.
        // For both setting and clearing, first drop every entry that points at the same archive,
        // then put it in again.
        entries.retain(|(stored, _)| !path_identity::same_wide(stored, &wide));
        if let Some(code_page) = code_page {
            entries.push((wide, code_page));
        }
    }
}

impl Default for ArchiveEncoding {
    /// A fallback for tests and backward compatibility, built without settings. Treats ZIP entry
    /// names as UTF-8 (the same default as the browsing side `ZipArchiveProvider::default` / the
    /// extraction side `LocalFileSystem::new`).
    fn default() -> Self {
        Self::new(crate::infrastructure::code_page::CP_UTF8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn code_page_falls_back_to_the_default_without_an_override() {
        let encoding = ArchiveEncoding::new(932);
        assert_eq!(encoding.code_page_for(Path::new(r"C:\a.zip")), 932);
        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), None);
    }

    #[test]
    fn override_applies_only_to_the_archive_it_was_set_on() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\cn.zip"), Some(936));

        assert_eq!(encoding.code_page_for(Path::new(r"C:\cn.zip")), 936);
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\jp.zip")),
            932,
            "The override is per archive. Other archives stay at the default"
        );
    }

    /// Clearing does not "put in the same value as the default" but **removes it from the table**
    /// (`override_for` returns to `None`). If a value equal to the default were left, the check of
    /// the popup would stay on that candidate instead of on "Auto".
    #[test]
    fn clearing_an_override_removes_the_entry() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\a.zip"), Some(936));
        encoding.set_override(Path::new(r"C:\a.zip"), None);

        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), None);
        assert_eq!(encoding.code_page_for(Path::new(r"C:\a.zip")), 932);
    }

    /// **Even if specified again under a different spelling, what it points at is kept to one.**
    ///
    /// The table is matched linearly, so if two entries pointing at the same archive remain, "which
    /// one hits" is left to the order. That settings must always drop the existing entry before
    /// putting it in again (the `retain` of `set_override`) is pinned down with spellings that
    /// differ in case.
    #[test]
    fn setting_an_override_again_with_different_casing_replaces_it() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\Temp\A.zip"), Some(936));
        encoding.set_override(&PathBuf::from(r"c:\temp\a.zip"), Some(949));

        assert_eq!(
            encoding.override_for(Path::new(r"C:\Temp\A.zip")),
            Some(949)
        );
        assert_eq!(
            encoding.override_for(Path::new(r"c:\temp\a.zip")),
            Some(949)
        );

        // Clearing also works across spellings (an entry of only one spelling does not remain).
        encoding.set_override(&PathBuf::from(r"C:\TEMP\A.ZIP"), None);
        assert_eq!(encoding.override_for(Path::new(r"C:\Temp\A.zip")), None);
    }

    /// **When a format declares a default, it takes priority over the setting
    /// `zip_filename_encoding`** (#1633).
    ///
    /// The default of LZH is CP932, not the viewer's ACP. If the setting value took priority, in a
    /// non-Japanese environment an archive that could be read before (with Shift_JIS hard-coded)
    /// would be garbled by default.
    #[test]
    fn a_format_default_wins_over_the_setting() {
        let encoding = ArchiveEncoding::new(1252);

        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\a.lzh"), Some(932)),
            932
        );
        assert_eq!(encoding.effective_default(Some(932)), 932);

        // A format that does not declare (ZIP) stays at the setting value. `code_page_for` returns
        // the same answer as no declaration.
        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\a.zip"), None),
            1252
        );
        assert_eq!(
            encoding.effective_default(None),
            encoding.default_code_page()
        );
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\a.zip")),
            encoding.code_page_for_format(Path::new(r"C:\a.zip"), None)
        );
    }

    /// **An override the user chose also overrides the format default** (#1633). If it could not,
    /// there would be no means of reading differently an LZH made with something other than CP932.
    #[test]
    fn an_override_wins_over_the_format_default() {
        let encoding = ArchiveEncoding::new(1252);
        encoding.set_override(Path::new(r"C:\cn.lzh"), Some(936));

        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\cn.lzh"), Some(932)),
            936
        );
        assert_eq!(
            encoding.code_page_for_format(Path::new(r"C:\jp.lzh"), Some(932)),
            932,
            "Other archives stay at the format default"
        );
    }

    /// The state of having **explicitly chosen** a value equal to the default is remembered
    /// distinguishably from no specification.
    #[test]
    fn an_override_equal_to_the_default_is_still_an_override() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(Path::new(r"C:\a.zip"), Some(932));

        assert_eq!(encoding.override_for(Path::new(r"C:\a.zip")), Some(932));
    }

    /// Windows paths are case-insensitive. The same archive must be found even if the spelling
    /// differs between the path the UI pointed at and the path the provider receives.
    ///
    /// **Non-ASCII is folded too.** An override specified after typing `C:\ärchiv\a.zip` into the
    /// address bar and opening it there must also take effect when extracting from the list of the
    /// parent folder with the real spelling `C:\Ärchiv\a.zip` — if it does not, only browsing uses
    /// the new code page and extraction returns to the default (PR#1631 re-review).
    #[test]
    fn lookup_ignores_path_case() {
        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\Temp\Sample.ZIP"), Some(936));
        assert_eq!(
            encoding.code_page_for(Path::new(r"c:\temp\sample.zip")),
            936
        );

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&PathBuf::from(r"C:\ärchiv\a.zip"), Some(936));
        assert_eq!(
            encoding.code_page_for(Path::new(r"C:\Ärchiv\a.zip")),
            936,
            "The override specified with the hand-typed spelling does not reach the extraction with the real spelling"
        );
        assert!(same_archive(
            Path::new(r"C:\ärchiv\a.zip"),
            Path::new(r"C:\Ärchiv\a.zip")
        ));
    }

    /// An archive path made from a path that contains an unpaired surrogate. When `lead` is
    /// changed, an implementation that goes through `String` gets different paths that **collapse
    /// into the same `U+FFFD` and become indistinguishable** (the same material as
    /// `lone_surrogate_name_with` of #1563).
    fn lone_surrogate_archive(lead: u16) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// **Two archives that differ only in an unpaired surrogate are treated as different things**
    /// (the contract of #1563 × #1502).
    ///
    /// A Windows file name does not have to be valid UTF-16, and the list returns such names as a
    /// `PathBuf` as they are. If the lookup key is made with `to_string_lossy()`, both collapse
    /// into `U+FFFD` and look like the same archive, so a code page specified for one **is applied
    /// to the browsing and extraction of the other too** (PR #1631 review P2). The decision of the
    /// sweep target gets dragged in as well, so both are pinned down.
    #[test]
    fn archives_differing_only_in_a_lone_surrogate_are_distinct() {
        let a = lone_surrogate_archive(0xD800);
        let b = lone_surrogate_archive(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "Premise: two paths that cannot be told apart by lossy conversion"
        );

        assert!(
            !same_archive(&a, &b),
            "Different archives are judged to be the same"
        );

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&a, Some(936));
        assert_eq!(encoding.code_page_for(&a), 936);
        assert_eq!(
            encoding.code_page_for(&b),
            932,
            "The override leaks to an archive that was not specified"
        );
        assert_eq!(encoding.override_for(&b), None);
    }

    /// [`same_archive`], which asks "is it the same archive", returns the **same answer** as the
    /// lookup of the override table.
    ///
    /// Which tabs are swept out after a specification is decided by this predicate, so if it
    /// diverges from the lookup it becomes "the override took effect but the list stays with the
    /// old names". An unpaired surrogate is used as the material because it is the combination that
    /// **actually splits** when only one of the two is rewritten into a lossy implementation.
    #[test]
    fn same_archive_agrees_with_the_override_lookup() {
        let stored = lone_surrogate_archive(0xD800);
        let other = lone_surrogate_archive(0xD801);

        let encoding = ArchiveEncoding::new(932);
        encoding.set_override(&stored, Some(936));

        // The same spelling is true for both, a different spelling is false for both — the two
        // judgments always agree.
        assert!(same_archive(&stored, &stored));
        assert_eq!(encoding.code_page_for(&stored), 936);
        assert!(!same_archive(&stored, &other));
        assert_eq!(encoding.code_page_for(&other), 932);
    }

    /// If the candidates are empty, the popup becomes one where "it can be specified but nothing
    /// can be chosen". The order and the duplication of display names are also watched together (if
    /// the same number is listed twice, the check appears in two places).
    #[test]
    fn menu_candidates_are_unique_and_non_empty() {
        assert!(!MENU_CANDIDATES.is_empty());

        let mut code_pages: Vec<u32> = MENU_CANDIDATES.iter().map(|c| c.code_page).collect();
        let count = code_pages.len();
        code_pages.sort_unstable();
        code_pages.dedup();
        assert_eq!(
            code_pages.len(),
            count,
            "The code pages of the candidates are duplicated"
        );

        let mut labels: Vec<&str> = MENU_CANDIDATES.iter().map(|c| c.label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(
            labels.len(),
            count,
            "The display names of the candidates are duplicated"
        );
    }
}
