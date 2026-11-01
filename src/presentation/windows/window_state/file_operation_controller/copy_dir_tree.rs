//! How the targets of copying a folder structure (#1365) are chosen, and the string that goes onto
//! the clipboard.
//!
//! Only the folders underneath are put on the clipboard, as multi-line text of relative paths.
//! Pasting it into "New Folder" somewhere else folds the line breaks into ` | ` and creates each
//! `\` as a hierarchy in one batch (duplicating a folder layout as a template). The scan is done by
//! `CopyDirTreeJob` (in the background); this file holds only the stateless, pure parts — "what is
//! the origin" and "how are the lines joined".

use crate::domain::file_system::{FileItem, FileType};

/// There is no target (the selection holds only files, or there is no place that can be the
/// origin).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoTarget;

/// How the origin is determined when the list has focus.
#[derive(Debug)]
pub(crate) enum DirTreeTargets {
    /// The selected folders (each output line starts with the selected folder's name).
    Folders(Vec<FileItem>),
    /// Nothing is selected, so the whole tree under the current folder (the current folder itself
    /// is not output, and each line starts with a child folder's name).
    CurrentWhole,
}

/// Determines the origin from the list's selection (with `..` excluded).
///
/// - If even one folder is selected, only those folders (files are ignored).
/// - If the selection is empty, the whole tree under the current folder.
/// - If the selection holds only files, there is no target. **Do not fall back to the whole
///   current folder** — what a user who selected files and pressed the key meant was "those
///   things", and putting an unrelated whole tree on the clipboard would create a large number of
///   folders at the paste destination.
pub(crate) fn dir_tree_targets(selection: Vec<FileItem>) -> Result<DirTreeTargets, NoTarget> {
    let selection: Vec<FileItem> = selection
        .into_iter()
        .filter(|item| item.file_type != FileType::ParentDir)
        .collect();
    if selection.is_empty() {
        return Ok(DirTreeTargets::CurrentWhole);
    }
    let dirs: Vec<FileItem> = selection.into_iter().filter(FileItem::is_dir).collect();
    if dirs.is_empty() {
        Err(NoTarget)
    } else {
        Ok(DirTreeTargets::Folders(dirs))
    }
}

/// Joins the lines with CRLF (no trailing line break; the same convention as
/// `path_text::build_text`).
pub(crate) fn join_lines(lines: &[String]) -> String {
    lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn item(name: &str, file_type: FileType) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            file_type,
            0,
            None,
            0,
        )
    }

    #[test]
    fn nothing_selected_means_the_whole_current_folder() {
        assert!(matches!(
            dir_tree_targets(vec![]),
            Ok(DirTreeTargets::CurrentWhole)
        ));
    }

    /// A selection of only `..` is the same as "no selection" (`..` is never a target).
    #[test]
    fn only_the_parent_dir_entry_counts_as_no_selection() {
        assert!(matches!(
            dir_tree_targets(vec![item("..", FileType::ParentDir)]),
            Ok(DirTreeTargets::CurrentWhole)
        ));
    }

    /// If only files are selected, there is no target. Do not fall back to the whole current
    /// folder.
    #[test]
    fn files_only_selection_has_no_target() {
        assert!(matches!(
            dir_tree_targets(vec![
                item("a.txt", FileType::File),
                item("b.txt", FileType::File)
            ]),
            Err(NoTarget)
        ));
    }

    /// A mix of folders and files targets only the folders (the order stays as selected).
    #[test]
    fn folders_are_taken_and_files_are_ignored() {
        let result = dir_tree_targets(vec![
            item("z", FileType::Directory),
            item("a.txt", FileType::File),
            item("b", FileType::Directory),
        ]);
        let Ok(DirTreeTargets::Folders(dirs)) = result else {
            panic!("expected a folder selection: {result:?}");
        };
        let names: Vec<&str> = dirs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["z", "b"]);
    }

    #[test]
    fn lines_are_joined_with_crlf_and_no_trailing_newline() {
        let lines = vec!["T".to_string(), r"T\a".to_string(), r"T\a\x".to_string()];
        assert_eq!(join_lines(&lines), "T\r\nT\\a\r\nT\\a\\x");
        assert_eq!(join_lines(&[]), "");
    }
}
