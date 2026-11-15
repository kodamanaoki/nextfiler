//! The format table for writing native formats such as Google Docs out into byte sequences that can
//! be taken out (#1874 / #1885).
//!
//! The native formats of Drive (`application/vnd.google-apps.*`) have an entity only on Drive, and
//! `?alt=media` returns 403 (#1868). To carry the content outside, the only way is to have it
//! **converted into another format** with `files/{id}/export?mimeType=…`.
//!
//! # Why this is the only correspondence table
//!
//! The export affects two places at once — **the `mimeType` of the URL that is fired** (the reader
//! in infrastructure) and **the extension of the name made at the destination** (the copy in
//! application / the descriptor in presentation). If these two held separate spellings, breaking
//! one would not change the shape of the output and **neither mutation would be caught** (the
//! "second spelling that returns the same answer" learned in #1842). A discrepancy such as
//! requesting `docx` and making `.xlsx` is, to the user, nothing but "a file that cannot be opened".
//!
//! So a single [`ExportFormatSpec`] holds **both** the mime and the extension, and there is only
//! this one place for the spelling of each format. Even a format such as `pdf` that appears in 4
//! kinds is written only as [`PDF`].
//!
//! # The format can be chosen (#1885)
//!
//! Each kind has [`DocumentFormat`] / [`SpreadsheetFormat`] / [`PresentationFormat`] /
//! [`DrawingFormat`], and [`GoogleExportFormats`] bundles those four. **Because each kind has a
//! separate type, a combination such as choosing `epub` for a spreadsheet cannot be written** —
//! [`GoogleNativeKind::spec`] merely looks up the field of the corresponding type from the kind with
//! a `match`, and there is no need for an arm that rejects an invalid combination at run time (the
//! flip side of what was learned in #1873, "adding a variant to an enum is not guarded by the
//! compiler": **make it a type that cannot express the combination**).
//!
//! The default is Drive's own download default (document → `.docx`, spreadsheet → `.xlsx`, slides →
//! `.pptx`, drawing → `.png`), which is exactly the fixed value of #1874. The output of a user who
//! has not written the setting does not change.
//!
//! Apps Script and Vids have no choice, because Drive returns only one format for them. The reason
//! **a combo with a single choice is not shown** is that it would look as if it could be set while
//! actually being unable to change anything.
//!
//! # How the choice reaches the writing-out side
//!
//! The `FileSystem` instance of Google Drive holds an [`ExportFormatCell`], and `export_plan` reads
//! from it. **What is distributed is not the setting but the resolved value** (the same shape as
//! #1375 / #1502).
//!
//! The 2 routes that pass through the export — a cross-FS copy (`copy_one_item`) and D&D / paste to
//! the outside (the descriptor collection of `virtual_data_object`) — **both call the FS's
//! `export_plan`**, so there being a single cell directly means "the 2 routes see the same choice".
//! The shape of carrying the setting around per route (the `TransferPolicy` of #1486) is not taken —
//! the external D&D goes through `EntrySet` and does not pass through the job layer, so the same
//! move is not available.
//!
//! **The cost**: the cell is rewritten while running, so if the setting is changed during a copy,
//! the format may change per item within the same job. The convention of `TransferPolicy`, "two
//! generations do not get mixed in the middle of the same operation", does not hold here. The name
//! and the content of the destination are always correct as a pair ([`ExportFormatSpec`] keeps the
//! pair), and nothing is lost, so it is accepted in exchange for the wiring that runs through the
//! routes.
//!
//! # Kinds that cannot be exported remain "cannot"
//!
//! Forms / Sites / Maps / Jamboard are outside the scope of `export`. The listing marks them
//! [`ItemSubkind::GoogleApp`] (only for their icon, #3066), and `export_plan` makes a plan only for
//! [`ItemSubkind::GoogleNative`], so those items remain falling to
//! [`AppError::GoogleDriveNotDownloadable`] of #1868 — **that implementation is still alive after
//! #1874**. It is not that "every native format can now be carried". The row that decides which
//! side a MIME type lands on is in [`GOOGLE_FILE_TYPES`].
//! [`AppError::GoogleDriveNotDownloadable`]: crate::domain::error::AppError::GoogleDriveNotDownloadable

use super::file_system::{ExportPlan, ItemSubkind};
use std::sync::{Arc, RwLock};

/// One format to export — **a pair of the `mimeType` to fire and the extension to append**.
///
/// It is made one value as a pair, so only one of them cannot be swapped out. A discrepancy such as
/// requesting `docx` and making `.xlsx` cannot be expressed in the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportFormatSpec {
    /// The format passed to `files/{id}/export?mimeType=`.
    pub mime: &'static str,
    /// The extension appended to the destination name (without the leading `.`).
    pub extension: &'static str,
}

// ── Spellings of the formats (**one place here per format**) ─────────────────────────────
//
// The spellings are those of Drive's public specification (Export MIME types). If even one character
// differs, 400 is returned, and to the user it becomes "only that format cannot be exported".

/// Microsoft Word.
pub const DOCX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    extension: "docx",
};
/// OpenDocument Text.
pub const ODT: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.text",
    extension: "odt",
};
/// Rich text.
pub const RTF: ExportFormatSpec = ExportFormatSpec {
    mime: "application/rtf",
    extension: "rtf",
};
/// PDF. **The only format that all 4 kinds can choose**, so the spelling exists only here.
pub const PDF: ExportFormatSpec = ExportFormatSpec {
    mime: "application/pdf",
    extension: "pdf",
};
/// Plain text (documents and slides can choose it).
pub const TXT: ExportFormatSpec = ExportFormatSpec {
    mime: "text/plain",
    extension: "txt",
};
/// EPUB.
pub const EPUB: ExportFormatSpec = ExportFormatSpec {
    mime: "application/epub+zip",
    extension: "epub",
};
/// Markdown.
pub const MD: ExportFormatSpec = ExportFormatSpec {
    mime: "text/markdown",
    extension: "md",
};
/// Microsoft Excel.
pub const XLSX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    extension: "xlsx",
};
/// OpenDocument Spreadsheet.
pub const ODS: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.spreadsheet",
    extension: "ods",
};
/// CSV. **Only the first sheet** is exported (Drive's specification).
pub const CSV: ExportFormatSpec = ExportFormatSpec {
    mime: "text/csv",
    extension: "csv",
};
/// TSV. As with CSV, **only the first sheet**.
pub const TSV: ExportFormatSpec = ExportFormatSpec {
    mime: "text/tab-separated-values",
    extension: "tsv",
};
/// Microsoft PowerPoint.
pub const PPTX: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    extension: "pptx",
};
/// OpenDocument Presentation.
pub const ODP: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.oasis.opendocument.presentation",
    extension: "odp",
};
/// PNG image.
pub const PNG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/png",
    extension: "png",
};
/// JPEG image. The extension is `jpg` (not `jpeg`), aligned with Drive's table.
pub const JPEG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/jpeg",
    extension: "jpg",
};
/// SVG image.
pub const SVG: ExportFormatSpec = ExportFormatSpec {
    mime: "image/svg+xml",
    extension: "svg",
};
/// The JSON of Apps Script. **There is no choice** (Drive returns no other format).
pub const SCRIPT_JSON: ExportFormatSpec = ExportFormatSpec {
    mime: "application/vnd.google-apps.script+json",
    extension: "json",
};
/// The MP4 of Vids. **There is no choice.**
pub const MP4: ExportFormatSpec = ExportFormatSpec {
    mime: "video/mp4",
    extension: "mp4",
};

/// What the export format of each kind can answer in common (#1885).
///
/// The 4 combos of the settings panel differ only in their content and are **completely identical in
/// construction**, so they are run through this with a single piece of code. The order, the saved
/// string and the display name are all produced by [`google_export_format!`] from the same
/// declaration, so the single source does not break even with a trait in between.
///
/// The point of this shape is that each kind can be handled as a separate type, and it is not made
/// `dyn` — if a `SpreadsheetFormat` could be passed where a `DocumentFormat` is expected, the meaning
/// of splitting [`GoogleExportFormats`] by type would vanish.
pub trait ExportFormatChoice: Copy + Default + PartialEq + Sized + 'static {
    /// The whole of the formats that can be chosen (in declaration order). The order of the combo is
    /// this.
    fn all() -> &'static [Self];
    /// The string written to config.
    fn config_key(self) -> &'static str;
    /// The display name shown in the combo.
    fn label(self) -> &'static str;
    /// Restores from a config string (unknown / unset gives the default).
    fn from_config_key(key: &str) -> Self;
}

/// Generates the export-format enum of one kind **from a declaration in one place** (#1885).
///
/// If `ALL` and `spec()` / `config_key()` / `label()` were written separately, updating only one of
/// them when adding a format would still pass the type check (`ALL` is a mere array literal, so
/// completeness cannot be enforced). If they are expanded from the same declaration by a macro,
/// adding one line makes the list, the correspondence table, the saved string, the display name and
/// the tests that run through them all follow (the same shape as [`ArchiveFormat`]).
///
/// **The format written first is the default.** The default is aligned with Drive's own download
/// default, and the output of a user who has not written the setting is unchanged from the time of
/// #1874.
///
/// [`ArchiveFormat`]: crate::domain::archive_format::ArchiveFormat
macro_rules! google_export_format {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $variant:ident => $key:literal, $spec:expr, $label:literal );* $(;)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $( #[doc = $label] $variant, )*
        }

        impl $name {
            /// The whole of the formats that can be chosen (**in declaration order**). The order of
            /// the settings combo also comes from here.
            pub const ALL: &'static [$name] = &[ $( $name::$variant, )* ];

            /// The `mimeType` to fire and the extension to append.
            pub const fn spec(self) -> ExportFormatSpec {
                match self { $( $name::$variant => $spec, )* }
            }

            /// The string written to config. It is made **identical to the extension** so that a
            /// person reading the config can understand it (the same convention as
            /// `ArchiveFormat::config_key`).
            pub const fn config_key(self) -> &'static str {
                match self { $( $name::$variant => $key, )* }
            }

            /// The display name shown in the settings combo. **Format names are proper nouns, so
            /// they are not translated** (the same convention as `ArchiveFormat::label`).
            pub const fn label(self) -> &'static str {
                match self { $( $name::$variant => $label, )* }
            }

            /// Restores from a config string. **An unknown value and an unset one fall to the
            /// default.**
            ///
            /// It is easier to notice that the setting is not taking effect than to be silently
            /// exported in a different format when the spelling is wrong (the same way of falling as
            /// `IconMode::from_config_str` of #1374). The reason it is not returned as an `Option`
            /// to have the caller fall back is **not to increase the places that copy the way of
            /// falling** — there is only one place that reads, in config.
            pub fn from_config_key(key: &str) -> Self {
                let key = key.trim().to_ascii_lowercase();
                Self::ALL
                    .iter()
                    .copied()
                    .find(|f| f.config_key() == key)
                    .unwrap_or_default()
            }
        }

        impl Default for $name {
            /// The default is the first in declaration order = Drive's own download default (the
            /// fixed value of #1874).
            fn default() -> Self {
                Self::ALL[0]
            }
        }

        /// A port for running the 4 combos of the settings panel with a single piece of code
        /// (forwarding to the inherent methods).
        impl ExportFormatChoice for $name {
            fn all() -> &'static [Self] {
                Self::ALL
            }
            fn config_key(self) -> &'static str {
                Self::config_key(self)
            }
            fn label(self) -> &'static str {
                Self::label(self)
            }
            fn from_config_key(key: &str) -> Self {
                Self::from_config_key(key)
            }
        }
    };
}

google_export_format! {
    /// The export format of Google Docs (#1885).
    DocumentFormat {
        Docx => "docx", DOCX, "Microsoft Word (.docx)";
        Odt  => "odt",  ODT,  "OpenDocument (.odt)";
        Rtf  => "rtf",  RTF,  "Rich Text (.rtf)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Txt  => "txt",  TXT,  "Plain Text (.txt)";
        Epub => "epub", EPUB, "EPUB (.epub)";
        Md   => "md",   MD,   "Markdown (.md)";
    }
}

google_export_format! {
    /// The export format of Google Sheets (#1885).
    ///
    /// **`csv` / `tsv` export only the first sheet** (Drive's specification). If a multi-sheet
    /// workbook is exported with these, the remaining sheets are silently dropped.
    SpreadsheetFormat {
        Xlsx => "xlsx", XLSX, "Microsoft Excel (.xlsx)";
        Ods  => "ods",  ODS,  "OpenDocument (.ods)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Csv  => "csv",  CSV,  "CSV (.csv)";
        Tsv  => "tsv",  TSV,  "TSV (.tsv)";
    }
}

google_export_format! {
    /// The export format of Google Slides (#1885).
    PresentationFormat {
        Pptx => "pptx", PPTX, "Microsoft PowerPoint (.pptx)";
        Odp  => "odp",  ODP,  "OpenDocument (.odp)";
        Pdf  => "pdf",  PDF,  "PDF (.pdf)";
        Txt  => "txt",  TXT,  "Plain Text (.txt)";
    }
}

google_export_format! {
    /// The export format of Google Drawings (#1885).
    DrawingFormat {
        Png  => "png", PNG,  "PNG (.png)";
        Pdf  => "pdf", PDF,  "PDF (.pdf)";
        Jpeg => "jpg", JPEG, "JPEG (.jpg)";
        Svg  => "svg", SVG,  "SVG (.svg)";
    }
}

/// The export format chosen for each kind (#1885).
///
/// Because **each kind has a separate type**, `SpreadsheetFormat::Csv` cannot be put into
/// `document`. [`GoogleNativeKind::spec`] merely looks up the field here from the kind, and there is
/// no need for an arm that rejects "there is no such combination" at run time.
///
/// [`Default`] has all 4 kinds at Drive's own download default = the fixed value of #1874.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GoogleExportFormats {
    /// Google Docs.
    pub document: DocumentFormat,
    /// Google Sheets.
    pub spreadsheet: SpreadsheetFormat,
    /// Google Slides.
    pub presentation: PresentationFormat,
    /// Google Drawings.
    pub drawing: DrawingFormat,
}

/// A shared cell that delivers the choice of export format to the `FileSystem` instance of Google
/// Drive (#1885).
///
/// It is written with [`set`](Self::set) at startup and when the settings change, and `export_plan`
/// reads it with [`get`](Self::get). **There is one place that writes and one entity that is read**,
/// so the 2 routes, copy and external D&D, never see settings of different generations (see the
/// module description).
///
/// [`Clone`] is a duplication of a handle pointing at the same cell, not a duplication of the value.
#[derive(Debug, Clone, Default)]
pub struct ExportFormatCell(Arc<RwLock<GoogleExportFormats>>);

impl ExportFormatCell {
    /// Creates one with an initial value.
    pub fn new(formats: GoogleExportFormats) -> Self {
        Self(Arc::new(RwLock::new(formats)))
    }

    /// The current choice.
    ///
    /// **It reads the inner value even if the lock is poisoned.** If it fell to the default here, the
    /// user's choice would be silently discarded triggered by a panic in an unrelated place. What is
    /// done while holding it is only reading and writing a `Copy` value, so even if poisoned the value
    /// itself is not broken.
    pub fn get(&self) -> GoogleExportFormats {
        *self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Replaces the choice. Called when settings are applied.
    pub fn set(&self, formats: GoogleExportFormats) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = formats;
    }
}

/// Google-native kinds that **cannot be exported** (Forms, Sites, Maps, Jamboards, Fusion Tables,
/// Vids).
///
/// They exist only to carry the icon kind in the listing; they do not change the export/copy
/// behaviour (the diagnosis of #1868 stays).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoogleAppKind {
    /// Google Forms.
    Form,
    /// Google Sites.
    Site,
    /// Google My Maps.
    Map,
    /// Google Jamboard.
    Jam,
    /// Google Fusion Tables.
    FusionTable,
    /// Google Vids (`…apps.vid`). Drive refuses `files.export` for it (#3066).
    Vids,
}

/// The single table of Google-native file types: Drive `mimeType` → subkind → the file extension
/// Google Drive for desktop registers for its icon (`HKCR\.gdoc` → `GoogleDriveFS.gdoc`, #3065;
/// `None` when no extension is known for the kind).
///
/// **The only place in the product code that spells these MIME types.** Folders, shortcuts and
/// `drive-sdk` links are deliberately not in it.
pub const GOOGLE_FILE_TYPES: &[(&str, ItemSubkind, Option<&str>)] = &[
    (
        "application/vnd.google-apps.document",
        ItemSubkind::GoogleNative(GoogleNativeKind::Document),
        Some(".gdoc"),
    ),
    (
        "application/vnd.google-apps.spreadsheet",
        ItemSubkind::GoogleNative(GoogleNativeKind::Spreadsheet),
        Some(".gsheet"),
    ),
    (
        "application/vnd.google-apps.presentation",
        ItemSubkind::GoogleNative(GoogleNativeKind::Presentation),
        Some(".gslides"),
    ),
    (
        "application/vnd.google-apps.drawing",
        ItemSubkind::GoogleNative(GoogleNativeKind::Drawing),
        Some(".gdraw"),
    ),
    (
        "application/vnd.google-apps.script",
        ItemSubkind::GoogleNative(GoogleNativeKind::Script),
        Some(".gscript"),
    ),
    // "Google Drive video" in Drive's MIME type guide — **not Google Vids**, which #1874 assumed.
    // Kept as the exportable kind it was; no file of this type was seen, so no icon is claimed.
    (
        "application/vnd.google-apps.video",
        ItemSubkind::GoogleNative(GoogleNativeKind::Video),
        None,
    ),
    // Google Vids is `…apps.vid` (measured 2026-11-15, #3066: a real Vids file got its icon only
    // under this spelling). It is not exportable: `files.export` answers 403 "Google Vids does
    // not support files.export. Use files.download …", so it carries only its icon and copying
    // stops at the diagnosis of #1868.
    (
        "application/vnd.google-apps.vid",
        ItemSubkind::GoogleApp(GoogleAppKind::Vids),
        Some(".gvid"),
    ),
    (
        "application/vnd.google-apps.form",
        ItemSubkind::GoogleApp(GoogleAppKind::Form),
        Some(".gform"),
    ),
    (
        "application/vnd.google-apps.site",
        ItemSubkind::GoogleApp(GoogleAppKind::Site),
        Some(".gsite"),
    ),
    (
        "application/vnd.google-apps.map",
        ItemSubkind::GoogleApp(GoogleAppKind::Map),
        Some(".gmap"),
    ),
    (
        "application/vnd.google-apps.jam",
        ItemSubkind::GoogleApp(GoogleAppKind::Jam),
        Some(".gjam"),
    ),
    (
        "application/vnd.google-apps.fusiontable",
        ItemSubkind::GoogleApp(GoogleAppKind::FusionTable),
        Some(".gtable"),
    ),
];

/// The kinds of Google native formats that can be taken out with `export` (#1874).
///
/// **The spelling of `mimeType` itself is not carried around.** Folding it into a kind confines the
/// correspondence table to this one module, and the [`ItemSubkind`](super::file_system::ItemSubkind)
/// that the listing carries can also stay a small `Copy` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoogleNativeKind {
    /// Google Docs.
    Document,
    /// Google Sheets.
    Spreadsheet,
    /// Google Slides.
    Presentation,
    /// Google Drawings.
    Drawing,
    /// Google Apps Script.
    Script,
    /// `…apps.video`. #1874 took it for Google Vids, but Vids is `…apps.vid` and refuses
    /// `files.export` (measured in #3066), so Vids is [`GoogleAppKind::Vids`]. What Drive lists
    /// under `…video` is unmeasured; #3079 settles this kind.
    Video,
}

impl GoogleNativeKind {
    /// Looks up the kind from the Drive `mimeType`. **Kinds that cannot be exported and ordinary
    /// files give `None`.**
    ///
    /// `None` means "do not convert", not "broken". Ordinary files can be carried as they are with
    /// `?alt=media`, and the diagnostics of #1868 catch native formats that cannot be exported.
    ///
    /// **Not on the listing's path** since #3066: `DriveFile::to_file_item` calls
    /// [`ItemSubkind::from_google_mime`], and this is a view of the same table narrowed to the
    /// exportable rows.
    pub fn from_mime(mime: &str) -> Option<Self> {
        match ItemSubkind::from_google_mime(mime) {
            Some(ItemSubkind::GoogleNative(kind)) => Some(kind),
            _ => None,
        }
    }

    /// The format in which this kind is exported, following the choice (#1885).
    ///
    /// **Apps Script and Vids do not look at the choice.** Drive returns only one format, so there is
    /// no place to write "can be chosen" in the first place.
    pub const fn spec(self, formats: GoogleExportFormats) -> ExportFormatSpec {
        match self {
            Self::Document => formats.document.spec(),
            Self::Spreadsheet => formats.spreadsheet.spec(),
            Self::Presentation => formats.presentation.spec(),
            Self::Drawing => formats.drawing.spec(),
            Self::Script => SCRIPT_JSON,
            Self::Video => MP4,
        }
    }

    /// Decides the destination name and format from the name shown in the listing.
    ///
    /// **The extension is appended unconditionally.** Names of native formats ordinarily have no
    /// extension, but Drive allows `.` in item names, so a Google Doc named `報告書.docx` can exist.
    /// If that were read as "already attached" and not appended, it could not be told apart from a
    /// **`報告書.docx` whose content is not docx** (for example, a spreadsheet exported under a docx
    /// name). Drive's own download likewise appends unconditionally and makes `報告書.docx.docx`.
    pub fn plan(self, name: &str, formats: GoogleExportFormats) -> ExportPlan {
        let spec = self.spec(formats);
        ExportPlan {
            file_name: format!("{}.{}", name, spec.extension),
            mime_type: spec.mime,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `mimeType` of the 6 kinds maps to kinds. **The spellings are those of Drive's public
    /// specification**, and if even one character differs, it falls to the error of #1868 without
    /// being converted (= to the user, "it is not fixed").
    #[test]
    fn known_native_mimes_map_to_kinds() {
        for (mime, expected) in [
            (
                "application/vnd.google-apps.document",
                GoogleNativeKind::Document,
            ),
            (
                "application/vnd.google-apps.spreadsheet",
                GoogleNativeKind::Spreadsheet,
            ),
            (
                "application/vnd.google-apps.presentation",
                GoogleNativeKind::Presentation,
            ),
            (
                "application/vnd.google-apps.drawing",
                GoogleNativeKind::Drawing,
            ),
            (
                "application/vnd.google-apps.script",
                GoogleNativeKind::Script,
            ),
            ("application/vnd.google-apps.video", GoogleNativeKind::Video),
        ] {
            assert_eq!(
                GoogleNativeKind::from_mime(mime),
                Some(expected),
                "{mime} must map to a kind"
            );
        }
    }

    /// Every row of [`GOOGLE_FILE_TYPES`] maps to its subkind and icon extension. Fails if a row's
    /// subkind or extension is wrong.
    #[test]
    fn google_file_types_map_every_mime() {
        use GoogleAppKind as A;
        use GoogleNativeKind as N;
        let rows = [
            (
                "application/vnd.google-apps.document",
                ItemSubkind::GoogleNative(N::Document),
                ".gdoc",
            ),
            (
                "application/vnd.google-apps.spreadsheet",
                ItemSubkind::GoogleNative(N::Spreadsheet),
                ".gsheet",
            ),
            (
                "application/vnd.google-apps.presentation",
                ItemSubkind::GoogleNative(N::Presentation),
                ".gslides",
            ),
            (
                "application/vnd.google-apps.drawing",
                ItemSubkind::GoogleNative(N::Drawing),
                ".gdraw",
            ),
            (
                "application/vnd.google-apps.script",
                ItemSubkind::GoogleNative(N::Script),
                ".gscript",
            ),
            (
                "application/vnd.google-apps.video",
                ItemSubkind::GoogleNative(N::Video),
                "",
            ),
            (
                "application/vnd.google-apps.vid",
                ItemSubkind::GoogleApp(A::Vids),
                ".gvid",
            ),
            (
                "application/vnd.google-apps.form",
                ItemSubkind::GoogleApp(A::Form),
                ".gform",
            ),
            (
                "application/vnd.google-apps.site",
                ItemSubkind::GoogleApp(A::Site),
                ".gsite",
            ),
            (
                "application/vnd.google-apps.map",
                ItemSubkind::GoogleApp(A::Map),
                ".gmap",
            ),
            (
                "application/vnd.google-apps.jam",
                ItemSubkind::GoogleApp(A::Jam),
                ".gjam",
            ),
            (
                "application/vnd.google-apps.fusiontable",
                ItemSubkind::GoogleApp(A::FusionTable),
                ".gtable",
            ),
        ];
        for (mime, subkind, ext) in rows {
            assert_eq!(ItemSubkind::from_google_mime(mime), Some(subkind), "{mime}");
            // "" = no icon extension is claimed for the kind.
            let expected = (!ext.is_empty()).then_some(ext);
            assert_eq!(subkind.google_icon_extension(), expected, "{mime}");
        }
        assert_eq!(GOOGLE_FILE_TYPES.len(), rows.len());
        for mime in [
            "application/vnd.google-apps.folder",
            "application/vnd.google-apps.shortcut",
            "image/jpeg",
            "application/vnd.google-apps.unknown",
        ] {
            assert_eq!(ItemSubkind::from_google_mime(mime), None, "{mime}");
        }
        assert_eq!(ItemSubkind::Bookmark.google_icon_extension(), None);
    }

    /// **Native formats that cannot be exported, and folders, give `None`.** If this turns into
    /// `Some`, `export` would be fired at an item that cannot be exported, and the 403 would be read
    /// as "the conversion failed". Ordinary files (which can be carried with `?alt=media`) must also
    /// be `None`.
    #[test]
    fn non_exportable_mimes_have_no_kind() {
        for mime in [
            "application/vnd.google-apps.folder",
            "application/vnd.google-apps.form",
            "application/vnd.google-apps.site",
            "application/vnd.google-apps.map",
            "application/vnd.google-apps.jam",
            "application/vnd.google-apps.shortcut",
            // Google Vids: `files.export` answers 403 for it (#3066).
            "application/vnd.google-apps.vid",
            "application/pdf",
            "text/plain",
            "",
        ] {
            assert_eq!(
                GoogleNativeKind::from_mime(mime),
                None,
                "{mime} must be outside the scope of conversion"
            );
        }
    }

    /// **The default is exactly the fixed value of #1874.** If this moves, the output of a user who
    /// has never written a setting silently changes — this stops the accident of inserting a format
    /// at the **front** of the declaration when adding one.
    #[test]
    fn defaults_are_the_formats_drive_downloads_by_default() {
        let formats = GoogleExportFormats::default();
        for (kind, mime, ext) in [
            (
                GoogleNativeKind::Document,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "docx",
            ),
            (
                GoogleNativeKind::Spreadsheet,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "xlsx",
            ),
            (
                GoogleNativeKind::Presentation,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "pptx",
            ),
            (GoogleNativeKind::Drawing, "image/png", "png"),
            (
                GoogleNativeKind::Script,
                "application/vnd.google-apps.script+json",
                "json",
            ),
            (GoogleNativeKind::Video, "video/mp4", "mp4"),
        ] {
            let plan = kind.plan("memo", formats);
            assert_eq!(plan.mime_type, mime, "default mime of {kind:?}");
            assert_eq!(
                plan.file_name,
                format!("memo.{ext}"),
                "default name of {kind:?}"
            );
        }
    }

    /// **The chosen format takes effect on both the mime and the extension at the same time.** An
    /// implementation that takes effect on only one of them leaves a file that cannot be opened at
    /// the destination (the content is pdf but the name is `.docx`) and reports success.
    #[test]
    fn selecting_a_format_changes_both_the_mime_and_the_extension() {
        let formats = GoogleExportFormats {
            document: DocumentFormat::Pdf,
            spreadsheet: SpreadsheetFormat::Csv,
            presentation: PresentationFormat::Odp,
            drawing: DrawingFormat::Svg,
        };
        for (kind, mime, name) in [
            (GoogleNativeKind::Document, "application/pdf", "memo.pdf"),
            (GoogleNativeKind::Spreadsheet, "text/csv", "memo.csv"),
            (
                GoogleNativeKind::Presentation,
                "application/vnd.oasis.opendocument.presentation",
                "memo.odp",
            ),
            (GoogleNativeKind::Drawing, "image/svg+xml", "memo.svg"),
        ] {
            let plan = kind.plan("memo", formats);
            assert_eq!(plan.mime_type, mime, "mime of {kind:?}");
            assert_eq!(plan.file_name, name, "name of {kind:?}");
        }
    }

    /// **Apps Script and Vids do not look at the choice.** Drive returns only one format, so this
    /// must not move even if the choice of other kinds is changed (so as not to create "thinking one
    /// chose something that cannot be chosen").
    #[test]
    fn script_and_video_ignore_the_selection() {
        let formats = GoogleExportFormats {
            document: DocumentFormat::Pdf,
            spreadsheet: SpreadsheetFormat::Pdf,
            presentation: PresentationFormat::Pdf,
            drawing: DrawingFormat::Pdf,
        };
        assert_eq!(
            GoogleNativeKind::Script.plan("マクロ", formats).file_name,
            "マクロ.json"
        );
        assert_eq!(
            GoogleNativeKind::Video.plan("記録", formats).file_name,
            "記録.mp4"
        );
    }

    /// The extension is **appended** even when the name already has the same extension. This is the
    /// same convention as Drive's own download, and if it were omitted "because it is already
    /// attached", same-named files with different content could no longer be told apart.
    #[test]
    fn extension_is_appended_even_when_the_name_already_has_one() {
        let formats = GoogleExportFormats::default();
        assert_eq!(
            GoogleNativeKind::Document
                .plan("報告書.docx", formats)
                .file_name,
            "報告書.docx.docx"
        );
        assert_eq!(
            GoogleNativeKind::Spreadsheet
                .plan("集計.csv", formats)
                .file_name,
            "集計.csv.xlsx"
        );
    }

    /// The `config_key` of each enum is **unique within that enum** and round-trips through
    /// `from_config_key`. If there is a duplicate key, even choosing the later format restores the
    /// earlier format and the setting does not take effect.
    #[test]
    fn config_keys_are_unique_within_each_kind_and_round_trip() {
        macro_rules! check {
            ($ty:ident) => {{
                let mut seen: Vec<&str> = Vec::new();
                for f in $ty::ALL.iter().copied() {
                    let key = f.config_key();
                    assert!(
                        !seen.contains(&key),
                        "{}: config_key {key} is duplicated",
                        stringify!($ty)
                    );
                    seen.push(key);
                    assert_eq!(
                        $ty::from_config_key(key),
                        f,
                        "{}: {key} must round-trip",
                        stringify!($ty)
                    );
                }
                assert!(!seen.is_empty(), "{}: ALL is empty", stringify!($ty));
            }};
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// **config_key has the same spelling as the extension.** If they were separate, a user reading
    /// the config could not isolate "I wrote `pdf` but it does not become `.pdf`".
    #[test]
    fn config_keys_match_the_extension_they_produce() {
        macro_rules! check {
            ($ty:ident) => {
                for f in $ty::ALL.iter().copied() {
                    assert_eq!(
                        f.config_key(),
                        f.spec().extension,
                        "config_key and extension of {}::{f:?}",
                        stringify!($ty)
                    );
                }
            };
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// **Unknown, empty, uppercase and surrounding whitespace fall to the default.** It is easier to
    /// notice that the setting is not taking effect than to be silently dropped into a different
    /// format by a spelling mistake (the same as #1374).
    #[test]
    fn unknown_config_keys_fall_back_to_the_default() {
        assert_eq!(DocumentFormat::from_config_key(""), DocumentFormat::Docx);
        assert_eq!(
            DocumentFormat::from_config_key("word"),
            DocumentFormat::Docx
        );
        assert_eq!(
            SpreadsheetFormat::from_config_key("epub"),
            SpreadsheetFormat::Xlsx,
            "a format that can be chosen only in other kinds is also treated as unknown"
        );
        // Case and surrounding whitespace are absorbed (a hand-written config is passed through
        // straightforwardly).
        assert_eq!(
            DocumentFormat::from_config_key(" PDF "),
            DocumentFormat::Pdf
        );
        assert_eq!(DrawingFormat::from_config_key("Svg"), DrawingFormat::Svg);
    }

    /// **The same format has the same spelling.** `pdf` appears in 4 kinds, but the spelling of the
    /// mime and the extension exists in only one place, [`PDF`] — if this splits, it becomes a
    /// discrepancy that reproduces only per kind, such as "the PDF of a document can be opened but
    /// the PDF of a drawing cannot".
    #[test]
    fn the_same_format_has_the_same_spelling_in_every_kind() {
        assert_eq!(DocumentFormat::Pdf.spec(), PDF);
        assert_eq!(SpreadsheetFormat::Pdf.spec(), PDF);
        assert_eq!(PresentationFormat::Pdf.spec(), PDF);
        assert_eq!(DrawingFormat::Pdf.spec(), PDF);
        assert_eq!(DocumentFormat::Txt.spec(), TXT);
        assert_eq!(PresentationFormat::Txt.spec(), TXT);
    }

    /// The display name is not empty and **contains the extension of that format**. `OpenDocument`
    /// appears twice in the combo (`.odt` for documents and `.ods` for spreadsheets), so unless the
    /// extension is shown too, one cannot read which is being chosen.
    #[test]
    fn labels_name_the_extension_they_produce() {
        macro_rules! check {
            ($ty:ident) => {
                for f in $ty::ALL.iter().copied() {
                    let label = f.label();
                    assert!(
                        label.contains(&format!(".{}", f.spec().extension)),
                        "the label {label} of {}::{f:?} does not contain the extension",
                        stringify!($ty)
                    );
                }
            };
        }
        check!(DocumentFormat);
        check!(SpreadsheetFormat);
        check!(PresentationFormat);
        check!(DrawingFormat);
    }

    /// The cell **shares one entity**. A value written to a cloned handle can also be read from the
    /// original handle — if this became a duplication of the value, a settings change would not
    /// reach the live FS.
    #[test]
    fn the_cell_shares_one_value_across_handles() {
        let cell = ExportFormatCell::default();
        assert_eq!(cell.get(), GoogleExportFormats::default());

        let handle = cell.clone();
        let next = GoogleExportFormats {
            document: DocumentFormat::Md,
            ..GoogleExportFormats::default()
        };
        cell.set(next);
        assert_eq!(
            handle.get(),
            next,
            "the new value can also be read from the cloned handle"
        );
    }
}
