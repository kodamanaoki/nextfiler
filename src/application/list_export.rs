//! Pure formatting part of the CSV/TSV export of the list (#1366).
//!
//! All this module owns is "how to build a row" and "how to format a row"; fixing the target
//! (checked rows / all displayed rows), the options dialog, the save dialog and job submission are
//! handled by the presentation side (M2). The job body that involves scanning is
//! [`ExportListJob`](crate::application::job_manager::jobs::ExportListJob).
//!
//! # Value rules
//!
//! - The extension goes through [`FileItem::extension_str`] -- taken **from the name**. The `path`
//!   of Google Drive / Box is an opaque identifier such as `gdrive://{id}` and cannot be used to
//!   determine the extension (the same reason as the doc of `FileItem::extension_str`). For a
//!   folder it is always an empty string.
//! - Size is for files only. A folder's `size` is merely "the size of the folder itself" (0 on many
//!   FSs) and not the total of what is under it (the same reason as
//!   [`crate::application::folder_size`]), so it is left blank to avoid misunderstanding.
//! - Date and time are local time (`chrono::DateTime<Local>`). Writing out a `SystemTime` as it is
//!   does not convey the time zone.
//! - Attributes convert the Win32 `FILE_ATTRIBUTE_*` bits into the initials `R`/`H`/`S`/`A`. As in
//!   the domain layer, to avoid depending on the `windows` crate the constant values are matched
//!   directly (the same practice as [`FileItem::is_hidden`]).

use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use std::time::SystemTime;

/// Output format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Tsv,
}

/// Kinds of columns that can be output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportColumn {
    Name,
    Path,
    Extension,
    Size,
    Modified,
    Created,
    Attributes,
}

impl ExportColumn {
    /// All selectable columns (the order itself of the default column selection UI).
    pub const ALL: [ExportColumn; 7] = [
        ExportColumn::Name,
        ExportColumn::Path,
        ExportColumn::Extension,
        ExportColumn::Size,
        ExportColumn::Modified,
        ExportColumn::Created,
        ExportColumn::Attributes,
    ];

    /// The display name shown in the heading row.
    pub fn header_label(self) -> String {
        match self {
            ExportColumn::Name => crate::fl!("export-list-col-name"),
            ExportColumn::Path => crate::fl!("export-list-col-path"),
            ExportColumn::Extension => crate::fl!("export-list-col-extension"),
            ExportColumn::Size => crate::fl!("export-list-col-size"),
            ExportColumn::Modified => crate::fl!("export-list-col-modified"),
            ExportColumn::Created => crate::fl!("export-list-col-created"),
            ExportColumn::Attributes => crate::fl!("export-list-col-attributes"),
        }
    }
}

/// Export settings. The options dialog (M2) builds them and hands them to the job as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Whether to put a UTF-8 BOM at the start. The default, on the premise of opening in Excel, is
    /// `true` (without a BOM, non-ASCII characters are mistaken for Shift_JIS).
    pub bom: bool,
    pub columns: Vec<ExportColumn>,
    /// Whether to include what is under folders recursively.
    pub recursive: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Csv,
            bom: true,
            columns: vec![
                ExportColumn::Name,
                ExportColumn::Path,
                ExportColumn::Size,
                ExportColumn::Modified,
            ],
            recursive: false,
        }
    }
}

/// One output row. All values are already fixed for display (the order of columns is looked at by
/// [`render`] in the order of [`ExportOptions::columns`]).
#[derive(Clone, Debug)]
pub struct ExportRow {
    pub name: String,
    /// The path for display ([`DisplayPathFn`] builds it from the item).
    pub path: String,
    /// The extension (without the leading dot). An empty string for a folder.
    pub extension: String,
    /// The number of bytes of the file. `None` for a folder (output as blank).
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// The bit set of `FILE_ATTRIBUTE_*` (0 for an FS that has none).
    pub attributes: u32,
}

impl ExportRow {
    /// Builds one row from `item` and an already assembled display path.
    pub fn from_item(item: &FileItem, display_path: String) -> Self {
        let is_dir = item.is_dir();
        Self {
            name: item.name.clone(),
            path: display_path,
            extension: if is_dir {
                String::new()
            } else {
                item.extension_str().unwrap_or("").to_string()
            },
            size: if is_dir { None } else { Some(item.size) },
            modified: item.last_modified,
            created: item.created,
            attributes: item.attributes,
        }
    }
}

/// A function that turns one row into the string of the "Path" column. The presentation side (the
/// same rule as copying a path to the clipboard) builds it and hands it to the job. The first
/// argument is **the location of that row** (`is_dir` and `subkind` are taken from the item).
///
/// The job builds the location (#2434). For a top-level row it is the
/// [`ExportTarget::location`](crate::application::job_manager::jobs::ExportTarget::location) fixed
/// when the target was determined, and for a child row it is `sibling_from_fs_path(&child.path)` of
/// the parent's location. The `item.path` the enumeration returns is a path at the FS boundary, and
/// on connection-type FSs (SFTP / FTP / WebDAV / S3) and archives it does not carry the scheme,
/// host or archive location, so reading the location from the item's `path` alone drops them.
///
/// **A child row also does not inherit its name onto the parent's display path; it is built from
/// the item itself with this function.** The display path differs in form per FS (for Google Drive
/// / Box it is an ID URL such as `…open?id={id}`, for OneDrive it is an encoded webUrl), and
/// inheriting the name yields a string that points nowhere (PR review finding).
pub type DisplayPathFn = std::sync::Arc<dyn Fn(&VirtualPath, &FileItem) -> String + Send + Sync>;

/// Of `FILE_ATTRIBUTE_READONLY` / `HIDDEN` / `SYSTEM` / `ARCHIVE`, the ones that are set, in that
/// order, are concatenated as `R`/`H`/`S`/`A`. As in the domain layer, to avoid depending on the
/// `windows` crate the constant values are matched directly.
fn attribute_letters(attributes: u32) -> String {
    const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;

    let mut letters = String::new();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        letters.push('R');
    }
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        letters.push('H');
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        letters.push('S');
    }
    if attributes & FILE_ATTRIBUTE_ARCHIVE != 0 {
        letters.push('A');
    }
    letters
}

/// Converts to local time and formats it (`%Y-%m-%d %H:%M:%S`).
fn format_local_time(time: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Extracts the display value of one column (blank is an empty string).
fn field_value(row: &ExportRow, column: ExportColumn) -> String {
    match column {
        ExportColumn::Name => row.name.clone(),
        ExportColumn::Path => row.path.clone(),
        ExportColumn::Extension => row.extension.clone(),
        ExportColumn::Size => row.size.map(|s| s.to_string()).unwrap_or_default(),
        ExportColumn::Modified => row.modified.map(format_local_time).unwrap_or_default(),
        ExportColumn::Created => row.created.map(format_local_time).unwrap_or_default(),
        ExportColumn::Attributes => attribute_letters(row.attributes),
    }
}

/// Following RFC 4180, wraps a value in `"` only when needed (when it contains any of the
/// delimiter, `"`, CR or LF). An inner `"` is doubled to `""`.
fn quote_if_needed(value: &str, separator: u8) -> String {
    let needs_quote = value.as_bytes().contains(&separator)
        || value.contains('"')
        || value.contains('\r')
        || value.contains('\n');
    if !needs_quote {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// Joins one row with the delimiter, terminates it with CRLF and pushes it onto `out`.
fn write_row(out: &mut Vec<u8>, values: &[String], separator: u8) {
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            out.push(separator);
        }
        out.extend_from_slice(quote_if_needed(value, separator).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
}

/// Formats a set of rows into the format given by the options.
///
/// In the order: BOM (`EF BB BF` when `options.bom`) -> heading row -> each data row. Rewriting of
/// values (such as formula-injection countermeasures) is not done -- if that is to be done it
/// should be prevented by the Excel-side setting, and silently changing the user's data here would
/// cause another problem (such as a leading `'` staying on and mixing into searches).
///
/// The job does not build the whole thing at once but writes out one row at a time with
/// [`render_header`] and [`render_row`] (so that a large list is not piled up entirely in memory).
/// `render` always matches the two of them joined together.
pub fn render(rows: &[ExportRow], options: &ExportOptions) -> Vec<u8> {
    let mut out = render_header(options);
    for row in rows {
        out.extend_from_slice(&render_row(row, options));
    }
    out
}

fn separator_of(options: &ExportOptions) -> u8 {
    match options.format {
        ExportFormat::Csv => b',',
        ExportFormat::Tsv => b'\t',
    }
}

/// The start of the file -- the BOM (when `options.bom`) and the heading row.
pub fn render_header(options: &ExportOptions) -> Vec<u8> {
    let mut out = Vec::new();
    if options.bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    let headers: Vec<String> = options.columns.iter().map(|c| c.header_label()).collect();
    write_row(&mut out, &headers, separator_of(options));
    out
}

/// One data row (CRLF-terminated).
pub fn render_row(row: &ExportRow, options: &ExportOptions) -> Vec<u8> {
    let values: Vec<String> = options
        .columns
        .iter()
        .map(|&c| field_value(row, c))
        .collect();
    let mut out = Vec::new();
    write_row(&mut out, &values, separator_of(options));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn file_row(name: &str, path: &str, size: u64) -> ExportRow {
        ExportRow {
            name: name.to_string(),
            path: path.to_string(),
            extension: String::new(),
            size: Some(size),
            modified: None,
            created: None,
            attributes: 0,
        }
    }

    fn as_text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).expect("should be UTF-8")
    }

    /// A value containing `,` `"` CR LF is wrapped, and an inner `"` is doubled.
    #[test]
    fn render_quotes_fields_with_separator_quote_and_newlines() {
        let rows = vec![ExportRow {
            name: "a,b\"c\r\nd".to_string(),
            path: "plain".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            recursive: false,
        };
        // There is a line break inside the quotes, so do not split into lines -- compare what
        // follows the heading row as it is.
        let text = as_text(&render(&rows, &options));
        let (_, data) = text
            .split_once("\r\n")
            .expect("there should be a heading row");
        assert_eq!(
            data, "\"a,b\"\"c\r\nd\",plain\r\n",
            "a value containing the delimiter, a quote, CR or LF should be wrapped, and an inner \" should be doubled"
        );
    }

    /// In TSV a value containing a tab is wrapped, and a value with only a comma is not wrapped.
    #[test]
    fn render_tsv_quotes_tab_but_not_comma() {
        let rows = vec![ExportRow {
            name: "a\tb".to_string(),
            path: "x,y".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Tsv,
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            recursive: false,
        };
        let text = as_text(&render(&rows, &options));
        let (_, data) = text
            .split_once("\r\n")
            .expect("there should be a heading row");
        assert_eq!(
            data, "\"a\tb\"\tx,y\r\n",
            "a value containing a tab should be wrapped, and a value with only a comma should not be wrapped in TSV"
        );
    }

    /// The first bytes change depending on whether there is a BOM.
    #[test]
    fn render_bom_toggle() {
        let rows: Vec<ExportRow> = Vec::new();
        let columns = vec![ExportColumn::Name];

        let with_bom = render(
            &rows,
            &ExportOptions {
                format: ExportFormat::Csv,
                bom: true,
                columns: columns.clone(),
                recursive: false,
            },
        );
        assert_eq!(&with_bom[0..3], &[0xEF, 0xBB, 0xBF]);

        let without_bom = render(
            &rows,
            &ExportOptions {
                format: ExportFormat::Csv,
                bom: false,
                columns,
                recursive: false,
            },
        );
        assert!(
            without_bom.starts_with(ExportColumn::Name.header_label().as_bytes()),
            "without a BOM it should start with the heading"
        );
    }

    /// The column order follows `options.columns`, and each row is terminated with CRLF.
    #[test]
    fn render_follows_column_order_and_crlf() {
        let rows = vec![file_row("b.txt", "b.txt", 10)];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Path, ExportColumn::Name],
            recursive: false,
        };
        let bytes = render(&rows, &options);
        let text = as_text(&bytes);
        let mut lines = text.split("\r\n");
        assert_eq!(
            lines.next().unwrap(),
            format!(
                "{},{}",
                ExportColumn::Path.header_label(),
                ExportColumn::Name.header_label()
            )
        );
        assert_eq!(lines.next().unwrap(), "b.txt,b.txt");
        assert!(
            bytes.ends_with(b"\r\n"),
            "there should be a CRLF after the last line too"
        );
    }

    /// A folder has blank size and extension.
    #[test]
    fn directory_size_and_extension_are_blank() {
        let dir = ExportRow::from_item(
            &FileItem::new(
                "sub.dir".to_string(),
                std::path::PathBuf::from(r"C:\sub.dir"),
                crate::domain::file_system::FileType::Directory,
                4096,
                None,
                0,
            ),
            "sub.dir".to_string(),
        );
        assert_eq!(dir.size, None);
        assert_eq!(dir.extension, "");
    }

    /// An item without a date and time is blank.
    #[test]
    fn missing_dates_are_blank() {
        let rows = vec![ExportRow {
            name: "x".to_string(),
            path: "x".to_string(),
            extension: String::new(),
            size: None,
            modified: None,
            created: None,
            attributes: 0,
        }];
        let options = ExportOptions {
            format: ExportFormat::Csv,
            bom: false,
            columns: vec![ExportColumn::Modified, ExportColumn::Created],
            recursive: false,
        };
        let text = as_text(&render(&rows, &options));
        assert_eq!(text.lines().nth(1).unwrap(), ",");
    }

    /// Attributes are concatenated in the order R/H/S/A.
    #[test]
    fn attributes_letters_in_rhsa_order() {
        const READONLY: u32 = 0x1;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        const ARCHIVE: u32 = 0x20;
        assert_eq!(attribute_letters(0), "");
        assert_eq!(attribute_letters(READONLY), "R");
        assert_eq!(
            attribute_letters(READONLY | HIDDEN | SYSTEM | ARCHIVE),
            "RHSA"
        );
        assert_eq!(attribute_letters(HIDDEN | ARCHIVE), "HA");
    }

    /// The formatting of the time itself (local time, in units of seconds).
    #[test]
    fn format_local_time_uses_seconds_precision() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(0);
        let formatted = format_local_time(t);
        // The date can shift with the time zone, so look only at the format itself (the length and
        // the separators).
        assert_eq!(formatted.len(), "YYYY-mm-dd HH:MM:SS".len());
        assert_eq!(formatted.as_bytes()[4], b'-');
        assert_eq!(formatted.as_bytes()[7], b'-');
        assert_eq!(formatted.as_bytes()[10], b' ');
    }
}
