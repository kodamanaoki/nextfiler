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

use crate::domain::virtual_path::is_pseudo_root_path;
use std::path::{Path, PathBuf};

/// コマンドライン引数（実行ファイル名を除いたパス群）を単一の [`IpcCommand`] へ分類する。
///
/// - パスが無ければ [`IpcCommand::Activate`]（引数なし二重起動 → 既存ウィンドウ前面化）。
/// - すべて「開ける場所」なら [`IpcCommand::ShowFolders`]（各フォルダーをタブで開く）。
/// - ファイルが 1 つでも含まれれば [`IpcCommand::ShowItems`]（親を開いて選択）。
///
/// ディレクトリ判定は `is_dir` クロージャに委譲し、純粋関数としてテスト可能にする
/// （本番は [`std::path::Path::is_dir`] を渡す）。
///
/// `drives://` / `wsl://` のような疑似パス（#1073）は実体を持たず `is_dir` が必ず false に
/// なるが、これらは「親を開いて選択する対象」ではなく「開ける場所」なので `ShowFolders`
/// 側へ入れる。これを怠ると、実ディレクトリと疑似パスを混ぜて渡したときに実ディレクトリ
/// まで `ShowItems` に落ちる。
pub fn classify_paths<F>(paths: Vec<PathBuf>, is_dir: F) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    if paths.is_empty() {
        return IpcCommand::Activate;
    }
    if paths.iter().all(|p| is_dir(p) || is_pseudo_root_path(p)) {
        IpcCommand::ShowFolders(paths)
    } else {
        IpcCommand::ShowItems(paths)
    }
}

/// [`IpcCommand::ShowItems`] 1 件分の「開く場所」と「開いた後に選択する項目名」を決める。
///
/// 親があれば親を開いて対象を選択する。親が無ければ（ドライブ直下など）パス自体を開く。
///
/// [`Path::parent`] は `"drives://"` や `"foo"`（区切りを含まない相対名）に対して **`Some("")`**
/// を返す。これをそのままナビゲーションへ渡すと空パスのタブが開き、タブ名が空文字列になって
/// `DrawTextW` が空スライスで呼ばれ、プロセスごと落ちていた（#1073）。空の親は「親なし」として
/// 扱い、パス自体を開く。
pub fn show_items_target(path: &Path) -> (PathBuf, Option<String>) {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (parent.to_path_buf(), Some(file_name))
        }
        None => (path.to_path_buf(), None),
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

    /// 疑似ルート単独。実体が無いので `is_dir` は false だが「開ける場所」として扱う（#1073）。
    #[test]
    fn pseudo_root_is_show_folders() {
        for p in ["drives://", "wsl://", "cloud://", "pinned://"] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );
        }
    }

    /// 実ディレクトリと疑似ルートの混在。疑似ルートに引きずられて実ディレクトリまで
    /// `ShowItems` に落ちないこと（#1073）。
    #[test]
    fn dir_and_pseudo_root_mix_is_show_folders() {
        let dir = PathBuf::from(r"C:\dir");
        let pseudo = PathBuf::from("wsl://");
        let paths = vec![dir.clone(), pseudo];
        let cmd = classify_paths(paths.clone(), move |p| *p == dir);
        assert_eq!(cmd, IpcCommand::ShowFolders(paths));
    }

    /// ファイルが混ざれば従来どおり `ShowItems`。
    #[test]
    fn pseudo_root_with_file_is_show_items() {
        let paths = vec![PathBuf::from("drives://"), PathBuf::from(r"C:\dir\f.txt")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }

    /// `C://Windows` はドライブレター + 二重スラッシュの物理パス。疑似ルート扱いしない。
    #[test]
    fn drive_letter_double_slash_is_not_pseudo_root() {
        let paths = vec![PathBuf::from("C://Windows")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }

    #[test]
    fn show_items_target_opens_parent_and_selects_file() {
        let (open, name) = show_items_target(Path::new(r"C:\dir\f.txt"));
        assert_eq!(open, PathBuf::from(r"C:\dir"));
        assert_eq!(name.as_deref(), Some("f.txt"));
    }

    /// `Path::parent()` が `Some("")` を返す形。空パスへ遷移せず、パス自体を開く（#1073）。
    #[test]
    fn show_items_target_treats_empty_parent_as_none() {
        for p in ["drives://", "wsl://", "foo"] {
            let (open, name) = show_items_target(Path::new(p));
            assert_eq!(open, PathBuf::from(p), "{p} should open itself");
            assert_eq!(name, None, "{p} should not select anything");
        }
    }

    /// ドライブ直下は `Path::parent()` が `None`。従来どおりそのまま開く。
    #[test]
    fn show_items_target_drive_root_opens_itself() {
        let (open, name) = show_items_target(Path::new(r"C:\"));
        assert_eq!(open, PathBuf::from(r"C:\"));
        assert_eq!(name, None);
    }
}
