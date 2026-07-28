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
use windows::Win32::Storage::FileSystem::GetFullPathNameW;
use windows::core::PCWSTR;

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

/// 引数 1 件を送信側プロセスのパス解決状態で完全修飾する。
///
/// 相対パスのまま先へ流すと 2 つ壊れる（#1073）:
///
/// - `Cargo.toml` のような区切りを持たない相対ファイルは [`Path::parent`] が `Some("")` になり、
///   [`show_items_target`] が「親なし」と誤認してファイル自体を開いてしまう（親を開いて選択する
///   という [`IpcCommand::ShowItems`] の契約を外れる）。
/// - 第 2 インスタンスから転送された相対パスは、受け側（第 1 インスタンス）の異なるカレント
///   ディレクトリで解決されてしまう。**送り側で完全修飾する**のが正しい。
///
/// 解決は自前の連結ではなく `GetFullPathNameW` に委ねる。Windows の相対パスには
/// カレントディレクトリ相対（`foo`）・ルート相対（`\foo`）だけでなく **ドライブ相対
/// （`X:foo` = X ドライブのプロセス固有カレント基準）** があり、[`Path::join`] は最後の形を
/// 解決できずそのまま返す。それを転送すると受け側の別のドライブカレントで解決され、後段の
/// `normalize_path_buf` に渡れば `X:\foo`（ドライブルート基準）と解釈されて元の指定先とずれる。
/// `GetFullPathNameW` はこの 3 形すべてをプロセスのパス解決規則どおりに完全修飾する
/// （ファイルシステムへは触れない純粋な字句 + カレント解決）。
///
/// 疑似パス（`drives://` 等）は `is_absolute()` が false になるが実体のパスではないので素通しする
/// （[`needs_full_qualification`] が弾く）。解決に失敗した場合は入力をそのまま返す。
pub fn absolutize_arg(path: PathBuf) -> PathBuf {
    if !needs_full_qualification(&path) {
        return path;
    }
    full_path_name(&path).unwrap_or(path)
}

/// [`absolutize_arg`] が `GetFullPathNameW` へ渡すべきパスか。
///
/// [`Path::is_absolute`] は Windows では「プレフィックス + ルートを持つ（＝完全修飾）」の意味なので、
/// `X:foo` / `\foo` はここで `true`（要解決）になる。
pub fn needs_full_qualification(path: &Path) -> bool {
    !path.is_absolute() && !is_pseudo_root_path(path)
}

/// `GetFullPathNameW` でパスを完全修飾する。失敗時は `None`。
fn full_path_name(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide は null 終端済み。1 回目で必要長を得て確保し、2 回目で書き込む
    // （`transfer::match_key` の GetLongPathNameW と同じ二段呼び出し）。
    unsafe {
        let len = GetFullPathNameW(PCWSTR(wide.as_ptr()), None, None);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = GetFullPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf), None);
        if written == 0 || written as usize >= buf.len() {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &buf[..written as usize],
        )))
    }
}

/// [`IpcCommand::ShowItems`] 1 件分の「開く場所」と「開いた後に選択する項目名」を決める。
///
/// 親があれば親を開いて対象を選択する。親が無ければ（ドライブ直下・疑似ルートなど）パス自体を開く。
///
/// [`Path::parent`] は `"drives://"` や `"foo"`（区切りを含まない相対名）に対して **`Some("")`**
/// を返す。これをそのままナビゲーションへ渡すと空パスのタブが開き、タブ名が空文字列になって
/// `DrawTextW` が空スライスで呼ばれ、プロセスごと落ちていた（#1073）。空の親は「親なし」として
/// 扱い、パス自体を開く。
///
/// 実体のパスは [`absolutize_arg`] が入口で絶対化するため、ここへ空の親で到達するのは疑似ルートと
/// ドライブ直下だけになる（相対ファイルはカレントディレクトリを親として持って来る）。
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
///
/// 分類の前に [`absolutize_arg`] で完全修飾パスへ揃える（自プロセスで起動する場合も、
/// 第 1 インスタンスへ転送する場合も、送り側のこの時点で解決しておく必要がある）。
pub fn command_from_args() -> IpcCommand {
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .map(absolutize_arg)
        .collect();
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

    /// 解決対象の判定。Windows の相対パスは 3 形（カレント相対・ルート相対・ドライブ相対）あり、
    /// `Path::is_absolute()` はそのいずれにも false を返す（＝すべて要解決）。
    #[test]
    fn needs_full_qualification_covers_all_relative_forms() {
        for p in ["Cargo.toml", r"src\domain", r"\foo", r"X:foo", "."] {
            assert!(
                needs_full_qualification(Path::new(p)),
                "{p} should be resolved"
            );
        }
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "drives://",
            "wsl://",
            "cloud://",
        ] {
            assert!(
                !needs_full_qualification(Path::new(p)),
                "{p} should be passed through"
            );
        }
    }

    /// 区切りを持たない相対ファイルはカレント基準で完全修飾され、親（カレント）を開いて選択される
    /// （#1073 レビュー指摘）。完全修飾しないと `Path::parent()` が `Some("")` になり、
    /// `show_items_target` が「親なし」と誤認してファイル自体を開いてしまう。
    #[test]
    fn relative_file_is_qualified_then_opens_parent() {
        let cwd = std::env::current_dir().expect("cwd");
        let abs = absolutize_arg(PathBuf::from("Cargo.toml"));
        assert_eq!(abs, cwd.join("Cargo.toml"));

        let (open, name) = show_items_target(&abs);
        assert_eq!(open, cwd);
        assert_eq!(name.as_deref(), Some("Cargo.toml"));
    }

    /// 相対サブディレクトリも同様。
    #[test]
    fn relative_subdir_is_qualified() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            absolutize_arg(PathBuf::from(r"src\domain")),
            cwd.join(r"src\domain")
        );
    }

    /// **ドライブ相対（`X:foo`）も完全修飾される**（#1073 レビュー指摘 P2）。`Path::join` は
    /// この形を解決できずそのまま返すため、転送すると受け側の別のドライブカレントで解決され得た。
    /// X ドライブにカレントが設定されていない環境ではドライブルート基準になる。
    #[test]
    fn drive_relative_is_fully_qualified() {
        let resolved = absolutize_arg(PathBuf::from(r"X:foo"));
        assert!(
            resolved.is_absolute(),
            "ドライブ相対のまま残してはいけない: {resolved:?}"
        );
        assert!(
            resolved
                .to_string_lossy()
                .to_uppercase()
                .starts_with(r"X:\"),
            "指定ドライブは変わらない: {resolved:?}"
        );
        assert!(
            resolved.ends_with("foo"),
            "末尾要素は保たれる: {resolved:?}"
        );
    }

    /// ルート相対（`\foo`）はカレントのドライブを引き継ぐ。
    #[test]
    fn root_relative_inherits_current_drive() {
        let cwd = std::env::current_dir().expect("cwd");
        let prefix = cwd.components().next().expect("prefix");
        let mut expected = PathBuf::from(prefix.as_os_str());
        expected.push(r"\");
        expected.push("foo");
        assert_eq!(absolutize_arg(PathBuf::from(r"\foo")), expected);
    }

    /// 疑似パスは `is_absolute()` が false でも解決しない（カレントと連結すると壊れる）。
    #[test]
    fn pseudo_root_is_not_qualified() {
        for p in ["drives://", "wsl://", "cloud://"] {
            assert_eq!(absolutize_arg(PathBuf::from(p)), PathBuf::from(p));
        }
    }

    /// 完全修飾済みの絶対パス・UNC はそのまま。
    #[test]
    fn absolute_and_unc_are_unchanged() {
        for p in [r"C:\Windows\notepad.exe", r"\\server\share\f.txt"] {
            assert_eq!(absolutize_arg(PathBuf::from(p)), PathBuf::from(p));
        }
    }
}
