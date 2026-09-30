//! 外部差分ツール（既定候補は WinMerge）の検出と起動（#1382）。
//!
//! 設定は `[diff] command` の**前置き 1 本**（`[editor]` / `[viewer]` と同じ流儀）で、
//! 末尾へ左・右の絶対パスを 1 本ずつ引用して足す。起動は独自に `CreateProcessW` を呼ばず
//! [`external_app_launch`](crate::infrastructure::external_app_launch) へ合流させる。

use crate::domain::error::AppError;
use crate::infrastructure::external_app_launch::{fits_command_line, open_in_external_app};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// WinMerge の実行ファイルの相対位置（インストール先の下）。
const WINMERGE_RELATIVE: &str = r"WinMerge\WinMergeU.exe";

/// WinMerge の既定の置き場所の候補（優先順）。環境変数が無いものは飛ばし、重複は除く。
///
/// 機械全体（`ProgramFiles` / `ProgramFiles(x86)`）とユーザー単位（`LOCALAPPDATA\Programs`）の
/// 両方を見る——WinMerge のインストーラーは両方の形を作る。
pub fn winmerge_candidates(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let roots = [
        env("ProgramFiles").map(PathBuf::from),
        env("ProgramFiles(x86)").map(PathBuf::from),
        env("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs")),
    ];
    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in roots.into_iter().flatten() {
        let candidate = root.join(WINMERGE_RELATIVE);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// 候補のうち**最初に存在したもの**。環境変数と存在確認は注入できる。
pub fn detect_winmerge_with(
    env: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    winmerge_candidates(env)
        .into_iter()
        .find(|candidate| exists(candidate))
}

/// 実環境での WinMerge 検出。
///
/// 見る場所は Program Files と LOCALAPPDATA というローカルディスクだけなので、
/// `is_file`（同期 stat）が SMB のように UI スレッドを長く止める懸念はない。
pub fn detect_winmerge() -> Option<PathBuf> {
    detect_winmerge_with(|name| std::env::var_os(name), |path| path.is_file())
}

/// 差分ツールのコマンドライン前置きを決める。設定値があればそれ、無ければ検出した
/// WinMerge のパスを引用した前置き。どちらも無ければ `None`（呼び出し側が案内を出す）。
///
/// 検出時は `/u`（最近使った項目へ載せない）だけを付ける。ほかのオプションは利用者の
/// 好みが分かれるので、必要なら `[diff] command` へ明示してもらう。
pub fn resolve_diff_command(
    configured: Option<&str>,
    detect: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    if let Some(command) = configured {
        return Some(command.to_string());
    }
    detect().map(|path| format!("\"{}\" /u", path.display()))
}

/// `command` の末尾へ `left` `right` を足したコマンドラインが `CreateProcessW` の上限に
/// 収まるか。偽なら起動を試みず、呼び出し側が専用の理由で断ること（試すと
/// 「登録したツールが悪い」という原因違いの案内になる）。
pub fn fits(command: &str, left: &Path, right: &Path) -> bool {
    fits_command_line(command, &[left.to_path_buf(), right.to_path_buf()])
}

/// 差分ツールを `left` `right` の順で起動する（1 プロセス）。
pub fn launch_diff(command: &str, left: &Path, right: &Path) -> Result<(), AppError> {
    open_in_external_app(command, &[left.to_path_buf(), right.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(*value))
        }
    }

    const FULL_ENV: &[(&str, &str)] = &[
        ("ProgramFiles", r"C:\Program Files"),
        ("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
    ];

    #[test]
    fn winmerge_candidates_cover_program_files_x86_and_localappdata() {
        assert_eq!(
            winmerge_candidates(env_of(FULL_ENV)),
            vec![
                PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe"),
                PathBuf::from(r"C:\Program Files (x86)\WinMerge\WinMergeU.exe"),
                PathBuf::from(r"C:\Users\u\AppData\Local\Programs\WinMerge\WinMergeU.exe"),
            ]
        );
        // 無い環境変数は飛ばし、同じ場所は 1 本にする。
        assert_eq!(
            winmerge_candidates(env_of(&[
                ("ProgramFiles", r"C:\P"),
                ("ProgramFiles(x86)", r"C:\P"),
            ])),
            vec![PathBuf::from(r"C:\P\WinMerge\WinMergeU.exe")]
        );
    }

    #[test]
    fn detect_winmerge_returns_first_existing() {
        let second = PathBuf::from(r"C:\Program Files (x86)\WinMerge\WinMergeU.exe");
        let third = PathBuf::from(r"C:\Users\u\AppData\Local\Programs\WinMerge\WinMergeU.exe");
        let found = detect_winmerge_with(env_of(FULL_ENV), |p| p == second || p == third);
        assert_eq!(found, Some(second));
    }

    #[test]
    fn detect_winmerge_none_when_absent() {
        assert_eq!(detect_winmerge_with(env_of(FULL_ENV), |_| false), None);
        assert_eq!(detect_winmerge_with(env_of(&[]), |_| true), None);
    }

    #[test]
    fn resolve_prefers_configured() {
        let resolved = resolve_diff_command(Some("mydiff.exe -x"), || {
            panic!("設定があるときは検出しない")
        });
        assert_eq!(resolved.as_deref(), Some("mydiff.exe -x"));
        assert_eq!(resolve_diff_command(None, || None), None);
    }

    #[test]
    fn resolve_quotes_detected_path_with_spaces() {
        let resolved = resolve_diff_command(None, || {
            Some(PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe"))
        });
        assert_eq!(
            resolved.as_deref(),
            Some(r#""C:\Program Files\WinMerge\WinMergeU.exe" /u"#)
        );
    }
}
