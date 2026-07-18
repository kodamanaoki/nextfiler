//! シングルインスタンス化 + 名前付きパイプ IPC（Issue #487）。
//!
//! 外部アプリ / コマンドライン / エクスプローラーの「送る」からの起動を、既存の 1 プロセスへ
//! 集約する。二重起動を防ぎつつ、渡されたパスを既存ウィンドウで開く／選択する／プロパティを
//! 表示する。Dolphin の `org.freedesktop.FileManager1` に相当する連携口を Windows で提供する。
//!
//! - [`protocol`] — 搬送するコマンド型 [`IpcCommand`](protocol::IpcCommand)（JSON）。
//! - [`pipe`] — シングルインスタンス判定（`FILE_FLAG_FIRST_PIPE_INSTANCE`）と送受信。

pub mod pipe;
pub mod protocol;

pub use pipe::{InstanceRole, PipeServer, acquire, pipe_name, send_command};
pub use protocol::IpcCommand;

use std::path::PathBuf;

/// コマンドライン引数（実行ファイル名を除いたパス群）を単一の [`IpcCommand`] へ分類する。
///
/// - パスが無ければ [`IpcCommand::Activate`]（引数なし二重起動 → 既存ウィンドウ前面化）。
/// - すべてディレクトリなら [`IpcCommand::ShowFolders`]（各フォルダーをタブで開く）。
/// - ファイルが 1 つでも含まれれば [`IpcCommand::ShowItems`]（親を開いて選択）。
///
/// ディレクトリ判定は `is_dir` クロージャに委譲し、純粋関数としてテスト可能にする
/// （本番は [`std::path::Path::is_dir`] を渡す）。
pub fn classify_paths<F>(paths: Vec<PathBuf>, is_dir: F) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    if paths.is_empty() {
        return IpcCommand::Activate;
    }
    if paths.iter().all(&is_dir) {
        IpcCommand::ShowFolders(paths)
    } else {
        IpcCommand::ShowItems(paths)
    }
}

/// 実行ファイル名を除いたコマンドライン引数を [`IpcCommand`] へ分類する（本番用）。
pub fn command_from_args() -> IpcCommand {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    classify_paths(paths, |p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_args_is_activate() {
        assert_eq!(classify_paths(vec![], |_| false), IpcCommand::Activate);
    }

    #[test]
    fn all_dirs_is_show_folders() {
        let paths = vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")];
        assert_eq!(
            classify_paths(paths.clone(), |_| true),
            IpcCommand::ShowFolders(paths)
        );
    }

    #[test]
    fn any_file_is_show_items() {
        let dir = PathBuf::from(r"C:\dir");
        let file = PathBuf::from(r"C:\dir\f.txt");
        let paths = vec![dir.clone(), file.clone()];
        // dir だけ true、file は false を返す判定。
        let cmd = classify_paths(paths.clone(), move |p| *p == dir);
        assert_eq!(cmd, IpcCommand::ShowItems(paths));
    }

    #[test]
    fn single_file_is_show_items() {
        let file = PathBuf::from(r"C:\dir\f.txt");
        assert_eq!(
            classify_paths(vec![file.clone()], |_| false),
            IpcCommand::ShowItems(vec![file])
        );
    }
}
