//! 登録済みのビューアーアプリでファイルを開く（#855）。
//!
//! 対象は「関連付けの既定アプリ」（`X` = [`ShellActionFileSystem::execute`]）でも「edit 動詞」
//! （`E`）でもなく、**利用者が設定に登録した閲覧専用アプリ**。設定は
//! [`AppConfig::viewer_command`](crate::domain::config::AppConfig::viewer_command) の
//! コマンドライン前置きで、ここではその末尾へ対象ファイルのパスを 1 引数として足して起動する。
//!
//! 起動は [`process_launch`](crate::infrastructure::process_launch) の共通部
//! （`CreateProcessW` 直接呼び出し・UTF-16 のままの組み立て）に委ねる。ターミナル（#877）と
//! 違い `CREATE_NEW_CONSOLE` は付けない——ビューアーは GUI アプリが前提で、付けると起動の
//! たびに空のコンソールウィンドウが出る。
//!
//! ## 対応するのは実行イメージだけ（`.bat` / `.cmd` は対象外）
//!
//! `CreateProcessW` の公開契約は、バッチファイルを実行するなら `lpApplicationName` を
//! `cmd.exe`、`lpCommandLine` を `/c` + バッチ名にすることを求めており、`lpApplicationName`
//! が `None` の場合を例外にしていない。実測では `None` 経由でもバッチが動くが、それは
//! **文書化されていないフォールバック**であって保証された起動経路ではない。
//!
//! そこで設定ダイアログの「参照…」フィルターは `*.exe` / `*.com` だけを提示し、バッチを
//! 「対応済み」として見せない（PR #1272 レビュー）。スクリプトを正式に対応するなら、
//! ここで `cmd.exe /d /s /c` へ明示的に分岐して引用規則を固定する必要がある——前置きを
//! そのまま渡す現在の設計とは引用の責任分界が変わるため、別途設計してから入れること。
//!
//! なお入力欄は自由記述なので、利用者が自分の判断でバッチのパスを書くこと自体は妨げない。
//! 起動できなければ [`AppError::ExternalOpenFailed`] としてトーストで返る。
//!
//! # コマンドラインの組み立て
//!
//! 前置きは**そのまま**先頭へ置く。引数付きの登録（`"C:\…\notepad++.exe" -multiInst`）を
//! そのまま通すためで、こちらで引用符を足すと実行ファイル名の一部として扱われてしまう。
//! 足すのは末尾の対象パスだけで、こちらは常に引用符で囲む（空白を含むパスが複数引数へ
//! 割れないため）。

use crate::domain::error::AppError;
use crate::infrastructure::process_launch::{push_quoted, spawn_detached};
use std::path::Path;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

const SPACE: u16 = b' ' as u16;

/// `command`（前置き）で `path` を開くためのコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる（理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。
fn command_line_for(command: &str, path: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = command.encode_utf16().collect();
    command_line.push(SPACE);
    push_quoted(&mut command_line, path.as_os_str());
    command_line.push(0);
    command_line
}

/// 登録済みビューアー `command` で `path` を開く。
///
/// 起動できなければ [`AppError::ExternalOpenFailed`] を返す。呼び出し側は無反応にせず
/// トーストで知らせること（登録したパスの打ち間違いはここでしか気付けない）。
pub fn open_in_viewer(command: &str, path: &Path) -> Result<(), AppError> {
    match launch(command, path) {
        Ok(()) => {
            log::info!("open_in_viewer: {} で起動 ({})", command, path.display());
            Ok(())
        }
        Err(error) => {
            log::warn!("open_in_viewer: {} を起動できず ({error})", command);
            // 文言（`error-external-open`）は「対応するアプリがインストールされているか
            // 確認してください」なので、差し込むのは利用者が設定を見直せる登録内容そのもの。
            Err(AppError::ExternalOpenFailed(command.to_string()))
        }
    }
}

/// 1 回分の起動。実行ファイルが無ければ `CreateProcessW` が失敗する。
///
/// 作業ディレクトリは指定しない（＝ NextFiler と同じ）。対象は絶対パスで渡すため影響しない。
fn launch(command: &str, path: &Path) -> windows::core::Result<()> {
    let mut command_line = command_line_for(command, path);
    spawn_detached(&mut command_line, None, PROCESS_CREATION_FLAGS(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NUL 終端のコマンドラインを、比較しやすいよう文字列へ戻す。
    /// 妥当な UTF-16 でない入力を扱うテストだけは `Vec<u16>` のまま突き合わせる。
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "NUL 終端であること");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("妥当な UTF-16")
    }

    /// 前置きの形を問わずそのまま先頭へ置き、対象パスだけを引用して足す（#855）。
    ///
    /// 前置きをこちらで引用してしまうと、引数付きの登録が丸ごと 1 つの実行ファイル名として
    /// 扱われて必ず起動に失敗する。逆に対象パスを引用しないと、空白を含むファイル名が
    /// 複数の引数へ割れてビューアーが「存在しないファイル」を開こうとする。
    #[test]
    fn the_prefix_is_passed_through_and_only_the_path_is_quoted() {
        // (説明, 登録された前置き, 対象パス, 期待するコマンドライン)
        let cases: [(&str, &str, &str, &str); 4] = [
            (
                "実行ファイル名だけ（PATH 解決に任せる）",
                "notepad.exe",
                r"C:\work\a.txt",
                r#"notepad.exe "C:\work\a.txt""#,
            ),
            (
                "空白を含む実行ファイルパスは利用者が引用済み",
                r#""C:\Program Files\Notepad++\notepad++.exe""#,
                r"C:\work\a.txt",
                r#""C:\Program Files\Notepad++\notepad++.exe" "C:\work\a.txt""#,
            ),
            (
                "引数付きの前置きもそのまま通る",
                r#""C:\app\viewer.exe" -readonly --no-splash"#,
                r"C:\work\a.txt",
                r#""C:\app\viewer.exe" -readonly --no-splash "C:\work\a.txt""#,
            ),
            (
                "空白を含む対象パスは引用符で 1 引数に保たれる",
                "notepad.exe",
                r"C:\My Documents\report draft.txt",
                r#"notepad.exe "C:\My Documents\report draft.txt""#,
            ),
        ];

        for (desc, command, path, expected) in cases {
            let command_line = command_line_for(command, Path::new(path));
            assert_eq!(text(&command_line), expected, "{desc}");
        }
    }

    /// UNC 共有上のファイルもそのまま渡す。先頭の `\\` は閉じ引用符の直前ではないので
    /// 倍にしない（倍にすると別のパスになる）。引用規則そのものの検証は
    /// [`process_launch`](crate::infrastructure::process_launch) 側にある。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for("notepad.exe", Path::new(r"\\server\share\a.txt"));
        assert_eq!(text(&command_line), r#"notepad.exe "\\server\share\a.txt""#);
    }

    /// 妥当な UTF-16 でないファイル名（未対のサロゲート）も欠落させない。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、ビューアーには**存在しない
    /// 別のファイル**が渡る（起動はするので、失敗にすら見えない）。
    #[test]
    fn lone_surrogates_in_file_names_survive() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let path = OsString::from_wide(&raw);

        let command_line = command_line_for("notepad.exe", Path::new(&path));

        let mut expected: Vec<u16> = "notepad.exe \"".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.extend("\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
