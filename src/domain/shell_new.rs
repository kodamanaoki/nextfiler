//! The model of the shell's "New" templates (#884).
//!
//! The actual enumeration (scanning the registry) and generation (writing the file) are done by
//! the infrastructure layer (`infrastructure::shell_new`). What is placed here is only the
//! **values** that the application job (`CreateFromTemplateJob`) and the presentation menu hand
//! to each other. The same division of roles as [`shortcut`](crate::domain::shortcut).

use std::path::PathBuf;

/// The content of the file that a template generates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellNewContent {
    /// A 0-byte file (`NullFile` in the registry).
    NullFile,
    /// Copies a template file (`FileName`). The path is already resolved and environment-variable
    /// expanded.
    FileName(PathBuf),
    /// Writes the byte sequence out as is (`Data`).
    Data(Vec<u8>),
}

/// One template to list in the "New" submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellNewTemplate {
    /// The extension with a leading dot (`".docx"`).
    pub extension: String,
    /// The type name shown in the menu (`"Microsoft Word 文書"`). The registry side has already
    /// localized it.
    pub display_name: String,
    /// The default name of the product specified by the registry (`ShellNew\ItemName`; the
    /// extension is not included).
    ///
    /// **It is a different thing from the menu wording.** For `.zip`, the menu says
    /// `圧縮 (zip 形式) フォルダー` ("Compressed (zipped) Folder"), whereas this is
    /// `新しい圧縮された (ZIP) フォルダー` ("New Compressed (zipped) Folder"), and the file
    /// name that Explorer actually creates is this one. If not specified, the caller builds it from
    /// [`display_name`](Self::display_name).
    pub item_name: Option<String>,
    /// The content to generate.
    pub content: ShellNewContent,
}
