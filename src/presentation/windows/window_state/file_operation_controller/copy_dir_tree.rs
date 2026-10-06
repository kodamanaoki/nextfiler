//! フォルダー構造のコピー（#1365）の、対象の決め方とクリップボードへ載せる文字列。
//!
//! 配下のフォルダーだけを相対パスの複数行テキストにして載せる。別の場所の［新規フォルダー
//! 作成］へ貼り付けると、改行は ` | ` に畳まれ `\` は階層として一括作成される（フォルダー構成の
//! テンプレート複製）。走査は `CopyDirTreeJob`（バックグラウンド）が行い、ここは状態を持たない
//! 純粋な部分——「何を起点にするか」「行をどう連結するか」——だけを持つ。

use crate::domain::file_system::{FileItem, FileType};

/// 対象が無い（選択にファイルしか無い、または起点にできる場所が無い）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoTarget;

/// 一覧フォーカスでの起点の決まり方。
#[derive(Debug)]
pub(crate) enum DirTreeTargets {
    /// 選んだフォルダー（出力の各行は選んだフォルダー名から始まる）。
    Folders(Vec<FileItem>),
    /// 選択が無いので、カレントの配下全体（カレント自身は出さず、行は子フォルダー名から始まる）。
    CurrentWhole,
}

/// 一覧の選択（`..` を除いたもの）から起点を決める。
///
/// - フォルダーが 1 つでも選ばれていれば、そのフォルダーだけ（ファイルは無視する）。
/// - 選択が空なら、カレントの配下全体。
/// - 選択にファイルしか無いなら対象なし。**カレント全体へ倒さない**——ファイルを選んで押した
///   利用者の意図は「そのもの」であって、無関係な全体を載せると貼り付け先で大量のフォルダーが
///   作られる。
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

/// 行を CRLF で連結する（末尾に改行を付けない。`path_text::build_text` と同じ流儀）。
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

    /// `..` だけの選択は「選択なし」と同じ（`..` は対象にならない）。
    #[test]
    fn only_the_parent_dir_entry_counts_as_no_selection() {
        assert!(matches!(
            dir_tree_targets(vec![item("..", FileType::ParentDir)]),
            Ok(DirTreeTargets::CurrentWhole)
        ));
    }

    /// ファイルしか選ばれていなければ対象なし。カレント全体へ倒さない。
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

    /// フォルダーとファイルの混在はフォルダーだけを対象にする（順序は選択のまま）。
    #[test]
    fn folders_are_taken_and_files_are_ignored() {
        let result = dir_tree_targets(vec![
            item("z", FileType::Directory),
            item("a.txt", FileType::File),
            item("b", FileType::Directory),
        ]);
        let Ok(DirTreeTargets::Folders(dirs)) = result else {
            panic!("フォルダー選択になるはず: {result:?}");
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
