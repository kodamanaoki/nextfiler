//! Archive formats that can be created (#866).
//!
//! Browsing (`ArchiveProvider`) has an independent provider per format, and "which format it is" is
//! expressed only by "which provider returned `supports()`". The creation side, on the contrary,
//! has to carry the format chosen in the UI to the job, so a **type that represents the format
//! itself** is defined here. The purpose differs from the extension list on the reading side (that
//! one is "can it be opened", this one is "can it be written"), so they are not unified. In fact,
//! `.rar` / `.iso` / `.lzh` and the like, which can be browsed, have no means of being written and
//! are not listed here.

use crate::domain::error::AppError;
use crate::domain::file_system::NameEquivalence;

/// Generates the list of formats, the extensions and the display labels from **one place**.
///
/// If `ALL` and `extension()` / `label()` were written separately, adding a format and updating
/// only one of them would still pass type checking (`ALL` is a mere array literal, so
/// exhaustiveness cannot be enforced). By expanding from the same definition with a macro, adding
/// one line here makes the list, the extensions, the labels and the tests that iterate over them
/// all follow.
///
/// Continuing with `| "alias"` makes an **alias extension used for detection only** (such as `.tgz`
/// for `.tar.gz`). The name given at creation and the display of the format combo are always the
/// primary extension (the first one), and an alias only takes effect on the input side of
/// [`from_file_name`](ArchiveFormat::from_file_name).
macro_rules! archive_formats {
    ($( $variant:ident => $ext:literal $(| $alias:literal)* , $label:literal );* $(;)?) => {
        /// An archive format that the compress command can create.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ArchiveFormat {
            $( #[doc = $label] $variant, )*
        }

        impl ArchiveFormat {
            /// All formats, as the choices in the UI and the targets of iteration (in declaration
            /// order).
            pub const ALL: &'static [ArchiveFormat] = &[ $( ArchiveFormat::$variant, )* ];

            /// The extension attached to the file name (without the leading `.`; a compound
            /// extension has the form `tar.gz`).
            pub const fn extension(self) -> &'static str {
                match self { $( ArchiveFormat::$variant => $ext, )* }
            }

            /// All extensions accepted as this format. **The first is the primary extension**, and
            /// the rest are aliases.
            pub const fn extensions(self) -> &'static [&'static str] {
                match self { $( ArchiveFormat::$variant => &[$ext $(, $alias)*], )* }
            }

            /// The display name shown in the format selection combo box. Format names are proper
            /// nouns, so they are not translated.
            pub const fn label(self) -> &'static str {
                match self { $( ArchiveFormat::$variant => $label, )* }
            }
        }
    };
}

// List **only the spellings that the browsing-side provider accepts** as aliases (the same set as
// `supported_extensions` of `tar_provider`). Adding a spelling that exists on only one side
// produces "can be created but cannot be opened" or the reverse. `.tar.zst` has no alias because
// the browsing side has no `.tzst`.
archive_formats! {
    Zip    => "zip",               "ZIP (.zip)";
    SevenZ => "7z",                "7z (.7z)";
    Tar    => "tar",               "TAR (.tar)";
    TarGz  => "tar.gz"  | "tgz",   "TAR + gzip (.tar.gz)";
    TarBz2 => "tar.bz2" | "tbz2",  "TAR + bzip2 (.tar.bz2)";
    TarXz  => "tar.xz"  | "txz",   "TAR + xz (.tar.xz)";
    TarZst => "tar.zst",           "TAR + zstd (.tar.zst)";
}

impl Default for ArchiveFormat {
    /// The default is ZIP (the only format before #866). It is also the initial selection when the
    /// settings hold no previous value.
    fn default() -> Self {
        ArchiveFormat::Zip
    }
}

impl ArchiveFormat {
    /// The string saved to the settings file. It is made identical to the extension so that a
    /// person reading the config can understand it.
    pub const fn config_key(self) -> &'static str {
        self.extension()
    }

    /// Restores from the settings string. An unknown value is `None` (the caller falls back to the
    /// default).
    ///
    /// The settings side holds it as an `Option<String>` to avoid an unknown value making the
    /// deserialization of the whole `AppConfig` fail and **the settings reverting entirely to the
    /// default** (`ConfigRepository::load` falls to `AppConfig::default()` on a conversion
    /// failure).
    pub fn from_config_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.config_key() == key)
    }

    /// Returns the format from the extension of the file name, together with **the extension that
    /// actually matched**. Case is not distinguished.
    ///
    /// There are combinations where one is a suffix of the other, like `.tar.gz` and `.tar`, so
    /// **the longest extension among the matches** is taken. `foo.tar.gz` does not end with `.tar`,
    /// so with the current list they do not actually conflict, but the decision is made by length so
    /// that nothing breaks silently when `.gz` alone is added in the future.
    ///
    /// The matched spelling is returned instead of the primary extension so that
    /// [`replace_extension`](Self::replace_extension) can decide the length to strip from an alias
    /// such as `data.tgz`. Cutting by the length of the primary extension (`tar.gz` = 6) would eat
    /// into the name body for an alias (`tgz` = 3).
    pub fn matched_extension(name: &str) -> Option<(Self, &'static str)> {
        let lower = name.to_lowercase();
        Self::ALL
            .iter()
            .copied()
            .flat_map(|f| f.extensions().iter().map(move |ext| (f, *ext)))
            .filter(|(_, ext)| {
                let suffix = format!(".{ext}");
                // A file name that is only an extension (`.zip`) has "an empty name", so it is not
                // regarded as a format.
                lower.len() > suffix.len() && lower.ends_with(&suffix)
            })
            .max_by_key(|(_, ext)| ext.len())
    }

    /// Determines the format from the extension of the file name. Case is not distinguished.
    pub fn from_file_name(name: &str) -> Option<Self> {
        Self::matched_extension(name).map(|(format, _)| format)
    }

    /// Decides the format actually used when the compress dialog is confirmed (#866).
    ///
    /// If the extension of the entered name is a known creatable format, **it takes precedence**.
    /// This is to let the operation of typing `backup.7z` straight into the name field, without
    /// touching the combo, go through naturally. The combo selection is used only when the name
    /// does not claim a format (`backup.old` / no extension).
    ///
    /// Changing the combo makes the extension in the name field follow, so normally the two do not
    /// disagree. They disagree only when typed by hand, and then the extension the user wrote last
    /// is closer to the intent.
    pub fn resolve_for_name(name: &str, chosen: ArchiveFormat) -> ArchiveFormat {
        Self::from_file_name(name).unwrap_or(chosen)
    }

    /// The compression levels selectable with this format (#1454). In **weakest-first order, not
    /// strongest-first** (the declaration order of `ALL`), and the dropdown of the UI shows this
    /// order as is. For a format that returns empty, the level cannot be chosen.
    ///
    /// It is an exhaustive `match` without a wildcard, so adding one format necessarily forces a
    /// decision here about "which levels to offer".
    ///
    /// The reason it splits three ways is the circumstances of each format themselves.
    ///
    /// - **ZIP / 7z have 6 levels.** No compression can be genuinely expressed as "store" (`Stored`
    ///   for ZIP, `COPY` for 7z).
    /// - **The 4 tar + compression formats have 5 levels, excluding no compression.** "No
    ///   compression" here is nothing other than *placing the tar as is*, and that is obtained by
    ///   **choosing the TAR format**. If the same thing could be written in two ways, an archive
    ///   named `.tar.gz` whose contents cannot be distinguished from a tar could be created.
    /// - **TAR is empty.** It is only a container and has no compression, so the concept of a level
    ///   does not exist (the UI disables the whole field).
    pub const fn compression_levels(self) -> &'static [CompressionLevel] {
        match self {
            ArchiveFormat::Zip | ArchiveFormat::SevenZ => CompressionLevel::ALL,
            ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => CompressionLevel::WITHOUT_STORE,
            ArchiveFormat::Tar => &[],
        }
    }

    /// Whether `level` can be chosen as is with this format (whether it is contained in
    /// [`compression_levels`](Self::compression_levels)).
    pub fn offers_level(self, level: CompressionLevel) -> bool {
        self.compression_levels().contains(&level)
    }

    /// The level closest to `level` among the levels selectable with this format. `None` for a
    /// format with no selectable level.
    ///
    /// Used to **keep the previously chosen level as far as possible** when the format is changed
    /// (choosing "no compression" with `.zip` and then switching to `.tar.gz` gives "fastest"). The
    /// distance is measured by the difference of indices in declaration order (weakest first).
    pub fn nearest_level(self, level: CompressionLevel) -> Option<CompressionLevel> {
        let target = level.order();
        self.compression_levels()
            .iter()
            .copied()
            .min_by_key(|candidate| candidate.order().abs_diff(target))
    }

    /// Whether a password-protected archive can be **created** with this format (#1650).
    ///
    /// It is an exhaustive `match` without a wildcard, so adding one format necessarily forces a
    /// decision on availability here. The formats that return `true` must match the formats that
    /// [`compress_items`](crate::domain::file_system::CompressibleFileSystem::compress_items) can
    /// actually encrypt and write (the UI decides the availability of the password field from this
    /// predicate alone, so if only one side grows it becomes "can be entered but is written in
    /// plain text" or "supported but cannot be entered").
    ///
    /// The tar family is `false` not because of implementation convenience but because **the format
    /// itself has no encryption**. tar is a container of archives, and `.gz` / `.bz2` / `.xz` /
    /// `.zst` all handle compression only.
    pub const fn supports_password(self) -> bool {
        match self {
            // ZIP is AES-256, and 7z is AES-256 (both are features of their respective crates).
            ArchiveFormat::Zip | ArchiveFormat::SevenZ => true,
            ArchiveFormat::Tar
            | ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => false,
        }
    }

    /// Replaces the extension of `name` with that of `self`.
    ///
    /// It strips only when the name ends with the extension of a known creatable format, and
    /// otherwise appends to the end. This is a rule so as not to cut a tail that "looks like an
    /// extension but is not a format", such as `report.2026`, and is used when the name field is
    /// rewritten by a change of the format combo selection.
    ///
    /// The length to strip is decided from **the matched spelling**. Cutting an alias (`data.tgz`)
    /// by the length of the primary extension would eat into the name body. What is reattached is
    /// always the primary extension, so `data.tgz` → `data.tar.gz`.
    pub fn replace_extension(self, name: &str) -> String {
        let stem = match Self::matched_extension(name) {
            Some((_, matched)) => &name[..name.len() - matched.len() - 1],
            None => name,
        };
        format!("{}.{}", stem, self.extension())
    }
}

/// Generates the list of compression levels, the settings keys and the label keys from **one
/// place** (#1454).
///
/// The reason is the same as `archive_formats!` — if `ALL` were written separately, adding a level
/// and updating only one of them would still pass type checking. The order is **weakest first**
/// (the first is no compression, the last is the highest compression), and [`CompressionLevel::order`]
/// and the computation of the "nearest level" depend on this order.
macro_rules! compression_levels {
    ($( $variant:ident => $key:literal, $label_key:literal );* $(;)?) => {
        /// The strength of compression (#1454). **The same 6 levels for every format**, and the
        /// translation into actual numbers is done per format by the writing side
        /// (`infrastructure::local_filesystem::archive`).
        ///
        /// The raw numbers of each crate (0-9 for gzip, 1-22 for zstd, …) are not carried as is
        /// because both the range and the default differ for each format, and the meaning of a
        /// single value carried from the UI would not be settled. Only the level is carried, and
        /// the translation is gathered in one place.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CompressionLevel {
            $( #[doc = $label_key] $variant, )*
        }

        impl CompressionLevel {
            /// All levels (**weakest first**). The dropdown of the UI is also listed in this order.
            pub const ALL: &'static [CompressionLevel] = &[ $( CompressionLevel::$variant, )* ];

            /// The string saved to the settings file.
            pub const fn config_key(self) -> &'static str {
                match self { $( CompressionLevel::$variant => $key, )* }
            }

            /// The i18n key of the display name. Unlike the format name
            /// ([`ArchiveFormat::label`]) it is not a proper noun, so it is translated. The
            /// resolution is done by the display side (`i18n::tr`), and only the key is returned
            /// here.
            pub const fn label_key(self) -> &'static str {
                match self { $( CompressionLevel::$variant => $label_key, )* }
            }
        }
    };
}

compression_levels! {
    Store   => "store",   "op-compress-level-store";
    Fastest => "fastest", "op-compress-level-fastest";
    Fast    => "fast",    "op-compress-level-fast";
    Normal  => "normal",  "op-compress-level-normal";
    Good    => "good",    "op-compress-level-good";
    Best    => "best",    "op-compress-level-best";
}

impl Default for CompressionLevel {
    /// The default is "normal". Before #1454 it was left to the default of each crate, so this is
    /// the closest to that position.
    fn default() -> Self {
        CompressionLevel::Normal
    }
}

impl CompressionLevel {
    /// All levels excluding no compression. The choices offered by the tar + compression formats
    /// (see [`ArchiveFormat::compression_levels`]).
    ///
    /// It is listed again instead of being derived from `ALL` because it cannot be narrowed down in
    /// a const context. To keep it from being left behind, a test binds that it "matches `ALL` minus
    /// `Store`".
    pub const WITHOUT_STORE: &'static [CompressionLevel] = &[
        CompressionLevel::Fastest,
        CompressionLevel::Fast,
        CompressionLevel::Normal,
        CompressionLevel::Good,
        CompressionLevel::Best,
    ];

    /// Restores from the settings string. An unknown value is `None` (the caller falls back to the
    /// default). The reason for holding it as a string is the same as
    /// [`ArchiveFormat::from_config_key`].
    pub fn from_config_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.config_key() == key)
    }

    /// The position in weakest-first order. 0 is no compression, and the larger, the stronger. Used
    /// to measure the distance between levels.
    pub fn order(self) -> usize {
        Self::ALL
            .iter()
            .position(|l| *l == self)
            .expect("CompressionLevel::ALL contains every variant (the macro generates it)")
    }
}

/// The specification gathered for creating one archive (the format of #866 + the password of #1650
/// + the compression level of #1454).
///
/// The format that used to be carried alone as an argument was bundled because the specifications
/// placed on the compress dialog grow. Adding an argument to
/// [`compress_items`](crate::domain::file_system::CompressibleFileSystem::compress_items) every
/// time they grow would mean rewriting the calls of all 5 layers from the UI to the job (the
/// compression level of #1454 actually needed only an addition here).
///
/// **It is made so that an invalid combination cannot be built.** A password can be attached only
/// to a format for which [`ArchiveFormat::supports_password`] is true, and [`new`](Self::new) is
/// the only way to build one (`password` is private). Unless it takes the form "only what passed
/// the check exists" rather than "run it through the check", a route that forgot to call the check
/// silently writes a plain-text archive.
///
/// [`Debug`] is not implemented (so as not to create a route by which the key falls into logs; the
/// same convention as #1397).
#[derive(Clone)]
pub struct CompressOptions {
    format: ArchiveFormat,
    /// The key applied to the whole archive. `None` means no encryption. **An empty string is
    /// normalized to `None`** — the password field of the dialog is empty by default, so
    /// interpreting empty as "a key of length 0" would encrypt the archive of a user who entered
    /// nothing.
    password: Option<String>,
    /// The strength of compression (#1454). **A level that the format does not offer as a choice
    /// can also get in here** — an extension typed directly into the name field takes precedence
    /// over the format combo ([`ArchiveFormat::resolve_for_name`]), so the route remains of
    /// choosing "no compression" with `.zip` and then retyping the name to `backup.tar.bz2`.
    /// Unlike the key ([`ArchiveFormat::supports_password`]), **this mismatch does no real harm**
    /// — the result is merely compressed more strongly than the user expected, and it does not
    /// become an accident like an unintended plain-text archive — so it is not rejected, and the
    /// writing side translates it per format (that is a `match` covering all levels).
    level: CompressionLevel,
}

impl CompressOptions {
    /// Builds from the format, the key and the compression level. Passing a key to a format that
    /// does not support keys fails with [`AppError::ArchivePasswordUnsupportedFormat`].
    pub fn new(
        format: ArchiveFormat,
        password: Option<String>,
        level: CompressionLevel,
    ) -> Result<Self, AppError> {
        let password = password.filter(|p| !p.is_empty());
        if password.is_some() && !format.supports_password() {
            return Err(AppError::ArchivePasswordUnsupportedFormat(
                format.label().to_string(),
            ));
        }
        Ok(Self {
            format,
            password,
            level,
        })
    }

    /// Builds with no key and the normal level. The same specification as in the days of #866, when
    /// only the format was specified.
    pub const fn plain(format: ArchiveFormat) -> Self {
        Self {
            format,
            password: None,
            level: CompressionLevel::Normal,
        }
    }

    pub const fn format(&self) -> ArchiveFormat {
        self.format
    }

    /// The strength of compression. The translation into numbers per format is done by the writing
    /// side.
    pub const fn level(&self) -> CompressionLevel {
        self.level
    }

    /// The key applied to the archive. `None` means no encryption.
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// The specification gathered for extracting one archive (#1364).
///
/// A container paired with [`CompressOptions`], bundled for the same reason — adding an argument to
/// [`extract_items`](crate::domain::file_system::CompressibleFileSystem::extract_items) every time
/// the specifications placed on the extract dialog grow would mean rewriting the calls of all
/// layers from the UI to the job.
///
/// Unlike the creation side, there is **no invalid combination**, so a plain [`Default`] and public
/// fields are enough.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractOptions {
    /// If the archive's contents are only a single folder, strip that one level and spread the
    /// contents directly under the extraction destination (#1364).
    ///
    /// When false, the names the archive holds are used as they are (the previous behavior). **The
    /// judgment of which archives can be stripped belongs to the extraction side** — this only
    /// carries the user's intent.
    pub skip_single_root: bool,
}

/// Decides the default archive name for compression (#866 / PR#1273 review P1).
///
/// Basically it is `<base_stem>.<extension of the format>`, but when that **has the same name as
/// any of the selected items**, it is avoided by inserting `~1` before the extension.
///
/// There is real harm if it is not avoided: when 7z is chosen with `backup.7z` selected, the
/// default name becomes that very `backup.7z`. The writing side truncates the destination with
/// `File::create(dest)` before scanning, so **if it is confirmed as is, the input archive is read
/// after it has become empty** (= the contents vanish). Pressing Enter with the default value is
/// the most natural operation, so collisions are avoided on the side of the default value.
///
/// The sequence number is **advanced until it no longer collides**. If `backup.7z` and
/// `backup~1.7z` are selected at the same time, `~1` also becomes another input itself, and Enter
/// with the default value would be rejected every time (PR#1273 review P2).
///
/// This only reduces "carelessness", and the guarantee is borne by the caller's destination check
/// (because the route of typing the same name by hand remains). `~N` is aligned with the same
/// notation as duplication (`resolve_duplicate_name`).
pub fn default_archive_name(
    base_stem: &str,
    format: ArchiveFormat,
    selected_names: &[String],
    case: NameEquivalence,
) -> String {
    let ext = format.extension();
    let collides = |name: &str| {
        selected_names
            .iter()
            .any(|s| case.name_key(s) == case.name_key(name))
    };

    let plain = format!("{base_stem}.{ext}");
    if !collides(&plain) {
        return plain;
    }

    // Pigeonhole principle: if as many candidates as the selection count + 1 are tried, one is
    // always free (the selected items can block at most `selected_names.len()` of them). The
    // `unwrap_or` is never reached.
    (1..=selected_names.len() + 1)
        .map(|n| format!("{base_stem}~{n}.{ext}"))
        .find(|candidate| !collides(candidate))
        .unwrap_or(plain)
}

/// Decides the archive name given to each selected item in separate compression mode (#1478).
///
/// When making 1 item = 1 archive, the name is built from each item's name without the extension
/// (`report.txt` → `report.zip`, folder `sub` → `sub.zip`). The way the base is assembled follows
/// the same rule that the default name ([`default_archive_name`]) applies to the first item.
///
/// **The things to avoid are not only the selected items.** The names built here can collide with
/// each other too — if `a.zip` and `a.txt` are selected and compressed separately to ZIP, building
/// naively makes both `a~1.zip`, and the later write truncates and erases the archive created
/// earlier (the same accident as destination = input, occurring not with a selected item but with
/// **the output this mode created itself**). The decided name is folded as is into the "blocked
/// names" of the next call, making them unique overall.
///
/// The return value has the same order and the same length as the input. Whether they exist is not
/// looked at — how to handle a file with the same name that already exists is the job side's
/// responsibility, as in single mode.
pub fn separate_archive_names(
    item_names: &[String],
    format: ArchiveFormat,
    case: NameEquivalence,
) -> Vec<String> {
    // In addition to the selected items, **the output names decided so far** are also treated as
    // blocked.
    let mut taken: Vec<String> = item_names.to_vec();
    let mut names = Vec::with_capacity(item_names.len());
    for item in item_names {
        let stem = std::path::Path::new(item)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| item.clone());
        let name = default_archive_name(&stem, format, &taken, case);
        taken.push(name.clone());
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_formats_have_unique_extensions_and_labels() {
        for (i, a) in ArchiveFormat::ALL.iter().enumerate() {
            for b in &ArchiveFormat::ALL[i + 1..] {
                assert_ne!(
                    a.extension(),
                    b.extension(),
                    "the extensions of {a:?} and {b:?} are duplicated"
                );
                assert_ne!(
                    a.label(),
                    b.label(),
                    "the labels of {a:?} and {b:?} are duplicated"
                );
                for ext in a.extensions() {
                    assert!(
                        !b.extensions().contains(ext),
                        "{a:?} and {b:?} compete for the extension {ext} (unless they are unique \
                         including aliases, the judgment of from_file_name depends on declaration \
                         order)"
                    );
                }
            }
        }
    }

    /// The primary extension is always the first of `extensions()`. If it were swapped here when
    /// an alias is added, the name given at creation would silently become the alias side.
    #[test]
    fn extensions_start_with_the_primary_extension() {
        for f in ArchiveFormat::ALL {
            assert_eq!(
                f.extensions().first().copied(),
                Some(f.extension()),
                "{f:?}: the first of extensions() is not the primary extension"
            );
        }
    }

    #[test]
    fn extension_never_carries_a_leading_dot() {
        for f in ArchiveFormat::ALL {
            assert!(
                !f.extension().starts_with('.'),
                "{f:?}: the convention is that an extension does not include the leading `.`"
            );
        }
    }

    #[test]
    fn config_key_round_trips_for_every_format() {
        for f in ArchiveFormat::ALL {
            assert_eq!(
                ArchiveFormat::from_config_key(f.config_key()),
                Some(*f),
                "{f:?}: the round trip of config_key failed"
            );
        }
    }

    #[test]
    fn unknown_config_key_falls_back_to_none() {
        assert_eq!(ArchiveFormat::from_config_key("rar"), None);
        assert_eq!(ArchiveFormat::from_config_key(""), None);
        assert_eq!(
            ArchiveFormat::from_config_key("ZIP"),
            None,
            "uppercase is a different value"
        );
    }

    #[test]
    fn from_file_name_detects_every_format() {
        for f in ArchiveFormat::ALL {
            let name = format!("archive.{}", f.extension());
            assert_eq!(
                ArchiveFormat::from_file_name(&name),
                Some(*f),
                "{name}: the format cannot be determined"
            );
            assert_eq!(
                ArchiveFormat::from_file_name(&name.to_uppercase()),
                Some(*f),
                "{name}: the same format should result in uppercase too"
            );
        }
    }

    /// Alias extensions (such as `.tgz`) are also determined as the same format. It spreads
    /// automatically when an alias is added to the declaration.
    #[test]
    fn from_file_name_detects_alias_extensions() {
        let mut checked = 0;
        for f in ArchiveFormat::ALL {
            for alias in &f.extensions()[1..] {
                let name = format!("archive.{alias}");
                assert_eq!(
                    ArchiveFormat::from_file_name(&name),
                    Some(*f),
                    "{name}: the format cannot be determined from the alias"
                );
                assert_eq!(
                    ArchiveFormat::from_file_name(&name.to_uppercase()),
                    Some(*f),
                    "{name}: case is not distinguished for an alias either"
                );
                checked += 1;
            }
        }
        assert!(
            checked > 0,
            "no format has an alias (this check would be vacuous)"
        );
    }

    /// For a name ending with an alias, the length to strip is decided from **the matched
    /// spelling**. Cutting by the length of the primary extension would strip 6 characters from
    /// `data.tgz` (3-character alias) and destroy the name body.
    #[test]
    fn replace_extension_strips_the_matched_alias_not_the_primary() {
        for f in ArchiveFormat::ALL {
            for alias in &f.extensions()[1..] {
                let name = format!("data.{alias}");
                assert_eq!(
                    f.replace_extension(&name),
                    format!("data.{}", f.extension()),
                    "{name}: should be normalized from the alias to the primary extension"
                );
                assert_eq!(
                    ArchiveFormat::Zip.replace_extension(&name),
                    "data.zip",
                    "{name}: should strip the alias and attach the extension of another format"
                );
            }
        }
    }

    #[test]
    fn from_file_name_prefers_the_longest_extension() {
        // `.tar.gz` is not taken by `.tar` or by `.gz` (which may be added in the future).
        assert_eq!(
            ArchiveFormat::from_file_name("backup.tar.gz"),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            ArchiveFormat::from_file_name("backup.tar"),
            Some(ArchiveFormat::Tar)
        );
    }

    #[test]
    fn from_file_name_rejects_non_archive_names() {
        assert_eq!(ArchiveFormat::from_file_name("readme.txt"), None);
        assert_eq!(ArchiveFormat::from_file_name("archive"), None);
        // A name that is only an extension has "an empty name", so it is not treated as a format.
        assert_eq!(ArchiveFormat::from_file_name(".zip"), None);
        // Without the separating `.` it is not an extension.
        assert_eq!(ArchiveFormat::from_file_name("myzip"), None);
    }

    #[test]
    fn replace_extension_swaps_between_every_pair() {
        for from in ArchiveFormat::ALL {
            let name = format!("data.{}", from.extension());
            for to in ArchiveFormat::ALL {
                assert_eq!(
                    to.replace_extension(&name),
                    format!("data.{}", to.extension()),
                    "the replacement {from:?} → {to:?} failed"
                );
            }
        }
    }

    #[test]
    fn replace_extension_appends_when_the_suffix_is_not_a_known_format() {
        assert_eq!(
            ArchiveFormat::Zip.replace_extension("report.2026"),
            "report.2026.zip",
            "a tail that is not a format is not cut"
        );
        assert_eq!(
            ArchiveFormat::Zip.replace_extension("archive"),
            "archive.zip"
        );
        assert_eq!(
            ArchiveFormat::SevenZ.replace_extension("photo.jpg"),
            "photo.jpg.7z"
        );
    }

    #[test]
    fn default_is_zip() {
        assert_eq!(ArchiveFormat::default(), ArchiveFormat::Zip);
    }

    /// The default name does not collide with the selected items. Checked for every format (it
    /// spreads automatically when a format is added).
    ///
    /// If it is confirmed while colliding, the writing side truncates the destination before
    /// reading, so the input vanishes.
    #[test]
    fn default_archive_name_avoids_colliding_with_the_selection() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            // The case where the selected item itself is `backup.<ext>` = building naively gives the
            // same name.
            let selected = vec![format!("backup.{ext}")];
            assert_eq!(
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase),
                format!("backup~1.{ext}"),
                "{format:?}: must not produce a default with the same name as a selected item"
            );
        }
    }

    /// If there is no collision, the plain name stays (`~1` is not attached unconditionally).
    #[test]
    fn default_archive_name_stays_plain_when_there_is_no_collision() {
        let selected = vec!["report.txt".to_string(), "sub".to_string()];
        assert_eq!(
            default_archive_name(
                "report",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "report.zip"
        );
    }

    /// If `~1` itself collides with another selected item, the sequence number is advanced until it
    /// is free (PR#1273 review P2).
    ///
    /// Without advancing, when `backup.7z` and `backup~1.7z` are selected at the same time, Enter
    /// with the default value is rejected by the destination check every time, and the contract
    /// "avoid collisions on the side of the default value" does not hold.
    #[test]
    fn default_archive_name_advances_the_suffix_until_it_is_free() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            let selected = vec![format!("backup.{ext}"), format!("backup~1.{ext}")];
            assert_eq!(
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase),
                format!("backup~2.{ext}"),
                "{format:?}: if `~1` is also a selected item it should advance to `~2`"
            );
        }

        // Even if consecutive ones are filled, it advances to the free one.
        let selected: Vec<String> = ["backup.zip", "backup~1.zip", "backup~2.zip", "backup~3.zip"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "backup~4.zip"
        );
    }

    /// The names for separate compression are built from each item's name without the extension
    /// (#1478).
    #[test]
    fn separate_archive_names_are_built_from_each_item() {
        let items = vec![
            "report.txt".to_string(),
            "sub".to_string(),
            "notes.tar.gz".to_string(),
        ];
        assert_eq!(
            separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase),
            vec![
                "report.zip".to_string(),
                "sub.zip".to_string(),
                // It is the same `file_stem` rule as the default name, so for a double extension only
                // the last one is dropped.
                "notes.tar.zip".to_string(),
            ]
        );
    }

    /// An output name collides with **none of the selected items** (#1478).
    ///
    /// If `backup.zip` is selected and compressed separately to ZIP, building naively makes the
    /// destination the input itself. It has to be avoided here too, for the same reason as the
    /// default name in single mode — letting it through makes the write truncate the destination
    /// before the scan, and the contents of the selected archive vanish.
    ///
    /// Two items with the same base (`backup.txt` and `backup.<ext>`) are lined up because **a
    /// self-collision cannot occur in principle with a compound-extension format**. `file_stem`
    /// drops only the last one, so the base of `backup.tar.gz` is `backup.tar` and the output is
    /// `backup.tar.tar.gz`. To create a collision in every format, another item with the base
    /// `backup` is needed.
    #[test]
    fn separate_archive_names_never_collide_with_the_selection() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            let items = vec!["backup.txt".to_string(), format!("backup.{ext}")];
            let names = separate_archive_names(&items, *format, NameEquivalence::IgnoreCase);

            assert_eq!(
                names[0],
                format!("backup~1.{ext}"),
                "{format:?}: the output must not have the same name as the selected item backup.{ext}"
            );
            for name in &names {
                assert!(
                    !items.iter().any(|s| s.eq_ignore_ascii_case(name)),
                    "{format:?}: the output {name} collides with a selected item"
                );
            }
            assert_ne!(
                names[0], names[1],
                "{format:?}: the outputs must not overlap each other either"
            );
        }
    }

    /// The output names do not collide with each other either (#1478).
    ///
    /// `a.zip` and `a.txt` both have the base `a`, so if only the selected items were avoided,
    /// **both would become `a~1.zip`**. The second job would truncate and overwrite the archive the
    /// first one created, so from the user's point of view "two were selected but only one was
    /// made".
    #[test]
    fn separate_archive_names_are_unique_among_themselves() {
        let items = vec!["a.zip".to_string(), "a.txt".to_string()];
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase);
        assert_eq!(
            names,
            vec!["a~1.zip".to_string(), "a~2.zip".to_string()],
            "output names must not overlap when items with the same base are lined up"
        );
    }

    /// The collision judgment between output names also follows the name rule of the FS (#1478).
    ///
    /// On Windows local (`IgnoreCase`), `A.ZIP` and `a.zip` point to the same single file, so
    /// treating bases that differ only in case as different things would make one of them vanish.
    #[test]
    fn separate_archive_names_follow_the_filesystem_name_rule() {
        let items = vec!["A.TXT".to_string(), "a.md".to_string()];
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::IgnoreCase);
        assert_eq!(names, vec!["A.zip".to_string(), "a~1.zip".to_string()]);

        // On an FS that distinguishes case (such as `sftp://`), both can coexist with their plain
        // names.
        let names = separate_archive_names(&items, ArchiveFormat::Zip, NameEquivalence::Exact);
        assert_eq!(names, vec!["A.zip".to_string(), "a.zip".to_string()]);
    }

    /// That one is always free if as many candidates as the selection count + 1 are tried
    /// (the pigeonhole principle) is pinned for every format in the form "the return value matches
    /// none of the selected items".
    #[test]
    fn default_archive_name_never_returns_a_selected_name() {
        for format in ArchiveFormat::ALL {
            let ext = format.extension();
            // Fill the plain name and `~1`..`~3` entirely.
            let mut selected = vec![format!("backup.{ext}")];
            selected.extend((1..=3).map(|n| format!("backup~{n}.{ext}")));

            let name =
                default_archive_name("backup", *format, &selected, NameEquivalence::IgnoreCase);
            assert!(
                !selected.iter().any(|s| s.eq_ignore_ascii_case(&name)),
                "{format:?}: the default name {name} collides with a selected item"
            );
        }
    }

    /// The collision judgment follows the name rule of the FS. On Windows local (`IgnoreCase`),
    /// names differing only in case are also the same name.
    #[test]
    fn default_archive_name_follows_the_filesystem_name_rule() {
        let selected = vec!["BACKUP.ZIP".to_string()];
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::IgnoreCase
            ),
            "backup~1.zip",
            "on an FS that does not distinguish case, BACKUP.ZIP and backup.zip are the same name"
        );
        assert_eq!(
            default_archive_name(
                "backup",
                ArchiveFormat::Zip,
                &selected,
                NameEquivalence::Exact
            ),
            "backup.zip",
            "on an FS that distinguishes case they are different names, so there is no need to avoid"
        );
    }

    /// `WITHOUT_STORE` must be "`ALL` minus no compression" (#1454).
    ///
    /// It is listed by hand because it cannot be narrowed down in a const context. If only one side
    /// is updated when a level is added, that level silently disappears from the dropdown of the
    /// tar family (or no compression comes back).
    #[test]
    fn levels_without_store_are_all_levels_minus_store() {
        let derived: Vec<CompressionLevel> = CompressionLevel::ALL
            .iter()
            .copied()
            .filter(|level| *level != CompressionLevel::Store)
            .collect();
        assert_eq!(CompressionLevel::WITHOUT_STORE, derived);
    }

    /// Neither the level names nor the settings keys are duplicated. If the settings keys
    /// overlapped, [`CompressionLevel::from_config_key`] would restore depending on declaration
    /// order.
    #[test]
    fn all_levels_have_unique_config_keys_and_label_keys() {
        for (i, a) in CompressionLevel::ALL.iter().enumerate() {
            for b in &CompressionLevel::ALL[i + 1..] {
                assert_ne!(
                    a.config_key(),
                    b.config_key(),
                    "the settings keys of {a:?} and {b:?} are duplicated"
                );
                assert_ne!(
                    a.label_key(),
                    b.label_key(),
                    "the label keys of {a:?} and {b:?} are duplicated"
                );
            }
        }
    }

    /// The settings keys round-trip (#1454). An unknown value is `None` (the caller falls back to
    /// the default).
    #[test]
    fn level_config_keys_round_trip() {
        for level in CompressionLevel::ALL {
            assert_eq!(
                CompressionLevel::from_config_key(level.config_key()),
                Some(*level)
            );
        }
        assert_eq!(CompressionLevel::from_config_key("ultra"), None);
        assert_eq!(CompressionLevel::from_config_key(""), None);
    }

    /// `order` is the declaration order (weakest first), with no compression first and the highest
    /// compression last. The computation of the "nearest level" depends on this order.
    #[test]
    fn level_order_follows_the_declaration_from_weakest_to_strongest() {
        let orders: Vec<usize> = CompressionLevel::ALL.iter().map(|l| l.order()).collect();
        assert_eq!(orders, (0..CompressionLevel::ALL.len()).collect::<Vec<_>>());
        assert_eq!(CompressionLevel::Store.order(), 0);
        assert!(CompressionLevel::Best.order() > CompressionLevel::Good.order());
    }

    /// The choices per format split three ways (#1454). `compression_levels` is an exhaustive
    /// `match` without a wildcard, so adding a format stops it from compiling, but this check is
    /// the side that explicitly pins **which way it was leaned** (the same pair as
    /// `only_zip_and_7z_support_passwords`).
    #[test]
    fn compression_levels_are_offered_per_format() {
        for format in ArchiveFormat::ALL {
            let expected: &[CompressionLevel] = match format {
                ArchiveFormat::Zip | ArchiveFormat::SevenZ => CompressionLevel::ALL,
                ArchiveFormat::Tar => &[],
                _ => CompressionLevel::WITHOUT_STORE,
            };
            assert_eq!(
                format.compression_levels(),
                expected,
                "choices of {format:?}"
            );
        }

        // Only a format that can genuinely express "store" offers no compression.
        let with_store: Vec<ArchiveFormat> = ArchiveFormat::ALL
            .iter()
            .copied()
            .filter(|f| f.offers_level(CompressionLevel::Store))
            .collect();
        assert_eq!(with_store, vec![ArchiveFormat::Zip, ArchiveFormat::SevenZ]);
    }

    /// **The default level can be chosen as is in every compressing format.** If this breaks, the
    /// selection moves to a different level the moment the compress dialog opens (even though the
    /// user touched nothing).
    #[test]
    fn the_default_level_is_offered_by_every_format_that_compresses() {
        for format in ArchiveFormat::ALL
            .iter()
            .filter(|f| !f.compression_levels().is_empty())
        {
            assert!(
                format.offers_level(CompressionLevel::default()),
                "{format:?} does not offer the default level"
            );
        }
    }

    /// Where the selection moves when the format is changed (#1454). If it can be chosen it is not
    /// moved, and if it cannot, it goes to the nearest level.
    #[test]
    fn nearest_level_keeps_the_choice_when_it_is_offered() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL {
                let nearest = format.nearest_level(*level);
                if format.compression_levels().is_empty() {
                    assert_eq!(nearest, None, "{format:?} has no level");
                    continue;
                }
                let nearest =
                    nearest.unwrap_or_else(|| panic!("{format:?} should have a destination"));
                assert!(
                    format.offers_level(nearest),
                    "{format:?}: the destination {nearest:?} is not among the choices"
                );
                if format.offers_level(*level) {
                    assert_eq!(
                        nearest, *level,
                        "{format:?}: a selectable level is not moved"
                    );
                }
            }
        }

        // It moves only when no compression is specified for the tar family. The destination is the
        // nearest, "fastest".
        assert_eq!(
            ArchiveFormat::TarGz.nearest_level(CompressionLevel::Store),
            Some(CompressionLevel::Fastest)
        );
        assert_eq!(
            ArchiveFormat::TarBz2.nearest_level(CompressionLevel::Best),
            Some(CompressionLevel::Best)
        );
    }

    /// The compression level goes into `CompressOptions` as is. Unlike the key, even a level the
    /// format does not offer is not rejected (no real harm, and the writing side translates it per
    /// format).
    #[test]
    fn compress_options_carries_the_level_even_when_the_format_does_not_offer_it() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL {
                let options = CompressOptions::new(*format, None, *level).unwrap_or_else(|_| {
                    panic!("{format:?}/{level:?}: should be buildable without a key")
                });
                assert_eq!(options.level(), *level);
            }
        }
    }

    /// `plain` is "no key, the default level". It is a `const fn`, so it cannot call `Default` and
    /// has the value written directly, which may be left behind when the default is changed.
    #[test]
    fn plain_options_use_the_default_level() {
        assert_eq!(CompressionLevel::default(), CompressionLevel::Normal);
        assert_eq!(
            CompressOptions::plain(ArchiveFormat::Zip).level(),
            CompressionLevel::default()
        );
    }

    /// Only ZIP and 7z can be password-protected (#1650). The tar family has no encryption in the
    /// format itself.
    ///
    /// `supports_password` is an exhaustive `match` without a wildcard, so adding a format **stops
    /// it from compiling**. This check is the side that explicitly pins "which way it was leaned",
    /// and forms a pair that keeps an added format from being silently funneled into `false`.
    #[test]
    fn only_zip_and_7z_support_passwords() {
        let with_password: Vec<ArchiveFormat> = ArchiveFormat::ALL
            .iter()
            .copied()
            .filter(|f| f.supports_password())
            .collect();
        assert_eq!(
            with_password,
            vec![ArchiveFormat::Zip, ArchiveFormat::SevenZ]
        );
    }

    /// For a format that supports keys, the key is kept as is.
    #[test]
    fn compress_options_keeps_the_password_for_supported_formats() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let options = CompressOptions::new(
                *format,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .expect("should be buildable for a format that supports keys");
            assert_eq!(options.format(), *format);
            assert_eq!(options.password(), Some("hunter2"));
        }
    }

    /// **Passing a key to a format that does not support keys cannot be built.** If this were made
    /// `Ok` and left to the caller's check, a route that forgot to call the check would silently
    /// write a plain-text archive.
    #[test]
    fn compress_options_rejects_a_password_on_formats_without_encryption() {
        for format in ArchiveFormat::ALL.iter().filter(|f| !f.supports_password()) {
            let err = CompressOptions::new(
                *format,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .err()
            .unwrap_or_else(|| panic!("{format:?}: must not be buildable with a key"));
            assert!(
                matches!(err, AppError::ArchivePasswordUnsupportedFormat(ref label) if label == format.label()),
                "{format:?}: should be a dedicated error carrying the format label (actually {err:?})"
            );
        }
    }

    /// **An empty string means "no key".** The password field of the dialog is empty by default,
    /// so interpreting it here as a key of length 0 would encrypt even the archive of a user who
    /// entered nothing. The tar family is not rejected for an "empty key" either (choosing tar
    /// without touching the field is a normal operation).
    #[test]
    fn compress_options_treats_an_empty_password_as_no_password() {
        for format in ArchiveFormat::ALL {
            let options =
                CompressOptions::new(*format, Some(String::new()), CompressionLevel::default())
                    .unwrap_or_else(|_| panic!("{format:?}: must not reject an empty field"));
            assert_eq!(options.password(), None);

            let omitted = CompressOptions::new(*format, None, CompressionLevel::default()).unwrap();
            assert_eq!(omitted.password(), None);
            assert_eq!(CompressOptions::plain(*format).password(), None);
        }
    }

    #[test]
    fn resolve_for_name_prefers_the_typed_extension() {
        // The case where the combo stays ZIP and `.7z` is typed into the name field.
        assert_eq!(
            ArchiveFormat::resolve_for_name("backup.7z", ArchiveFormat::Zip),
            ArchiveFormat::SevenZ
        );
        assert_eq!(
            ArchiveFormat::resolve_for_name("backup.tar.zst", ArchiveFormat::Zip),
            ArchiveFormat::TarZst
        );
    }

    #[test]
    fn resolve_for_name_falls_back_to_the_combo_selection() {
        for chosen in ArchiveFormat::ALL {
            // For a name that does not claim a format, the combo selection goes through as is.
            assert_eq!(
                ArchiveFormat::resolve_for_name("backup.old", *chosen),
                *chosen
            );
            assert_eq!(ArchiveFormat::resolve_for_name("backup", *chosen), *chosen);
        }
    }

    /// Passing the name right after the combo is operated (the result of `replace_extension`) to
    /// `resolve_for_name` always returns the format of that combo. A check that the two inputs of
    /// the UI do not contradict each other in the steady state.
    #[test]
    fn replace_extension_and_resolve_for_name_agree() {
        for chosen in ArchiveFormat::ALL {
            for start in ArchiveFormat::ALL {
                let name = chosen.replace_extension(&format!("data.{}", start.extension()));
                assert_eq!(
                    ArchiveFormat::resolve_for_name(&name, *chosen),
                    *chosen,
                    "{start:?} → {chosen:?}: the name {name} disagrees with the selection"
                );
            }
        }
    }
}
