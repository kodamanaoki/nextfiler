//! カレントフォルダーを Windows のエクスプローラーで開く（#1360）。
//!
//! 起動は [`crate::infrastructure::process_launch`] の共通部（`CreateProcessW` 直呼び）に
//! 載せる。`ShellExecuteW` を使わないのは、何も起動できなくても成功を返すことがあり
//! **失敗検出の材料にならない**ため（#877 / #1030）。
//!
//! `CREATE_NEW_CONSOLE` は付けない。ターミナル（#877）だけがコンソールアプリを起こすので
//! あのフラグが要るのであって、GUI アプリに付けると起動のたびに空のコンソールが出る。
//!
//! 作業ディレクトリ（`lpCurrentDirectory`）も渡さない。開く場所は引数で渡しており、
//! こちらを渡すと**起動したプロセスがそのフォルダーを掴む**（削除・改名が弾かれる）。
//!
//! なお `explorer.exe` は起動するとすぐ終了し、実際の表示は常駐しているシェルのプロセスが
//! 引き受ける。したがって `CreateProcessW` の成否で分かるのは「`explorer.exe` を起こせたか」
//! までで、ウィンドウが出たかどうかまでは追えない。

use crate::domain::error::AppError;
use crate::infrastructure::process_launch::{push_quoted, resolve_program, spawn_detached};
use std::ffi::OsStr;
use std::path::Path;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

/// 起動する実行ファイル名。パス解決は `CreateProcessW` に委ねる。
const EXPLORER: &str = "explorer.exe";

/// 起動に失敗したときトーストへ差し込む名前。
///
/// `error-external-open` の文言（「対応するアプリがインストールされているか確認してください」）に
/// 収まる形にする。
const EXPLORER_PRODUCT: &str = "Explorer";

/// `dir` を開くコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる（理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。引用するのは、`explorer.exe` が
/// 受け取った文字列を `CommandLineToArgvW` の規則で解くため——空白はもちろん、`,` を含む
/// フォルダー名も引用しないと途中で切られる（`explorer.exe` は `/select,<パス>` のように
/// カンマを区切りに使う）。
///
/// **カンマは実機で測った**（2026-08-14）。`…\1360\a,b` と `…\1360\a` を両方作ってから
/// `CreateProcessW` へ同じ形で渡すと、引用したほうは `a,b` を開き、引用しないほうは
/// **`a` を開いた**（起動は成功するので失敗にも見えない）。空白と違い、カンマは
/// `CommandLineToArgvW` の段階では切れないので**引用しない実装でも一見動いてしまう**。
fn command_line_for(program: &OsStr, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = Vec::new();
    push_quoted(&mut command_line, program);
    command_line.push(b' ' as u16);
    push_quoted(&mut command_line, dir.as_os_str());
    command_line.push(0);
    command_line
}

/// `dir` をエクスプローラーで開く。
///
/// 起動できなければ [`AppError::ExternalOpenFailed`] を返す。呼び出し側は無反応にせず
/// トーストで知らせること。
pub fn open_in_explorer(dir: &Path) -> Result<(), AppError> {
    // 実行ファイルは**現在ディレクトリを見ずに**解決する。裸の名前のままだと、そこに置かれた
    // 同名の exe が起動しうる（理由は [`process_launch`](crate::infrastructure::process_launch)）。
    let Some(program) = resolve_program(EXPLORER) else {
        log::warn!("open_in_explorer: {EXPLORER} を解決できない");
        return Err(AppError::ExternalOpenFailed(EXPLORER_PRODUCT.to_string()));
    };
    let mut command_line = command_line_for(&program, dir);

    match spawn_detached(&mut command_line, None, PROCESS_CREATION_FLAGS(0)) {
        Ok(()) => {
            log::info!("open_in_explorer: {} で起動 ({})", EXPLORER, dir.display());
            Ok(())
        }
        Err(error) => {
            log::warn!("open_in_explorer: {} を起動できず ({error})", EXPLORER);
            Err(AppError::ExternalOpenFailed(EXPLORER_PRODUCT.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NUL 終端のコマンドラインを、比較しやすいよう文字列へ戻す。
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "NUL 終端であること");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("妥当な UTF-16")
    }

    /// 解決済みの実行ファイルパスを使う。テストは実環境の解決結果に依存しないよう、
    /// 空白を含む固定のパスを渡す。
    fn program() -> std::ffi::OsString {
        std::ffi::OsString::from(r"C:\Program Files\Fake\explorer.exe")
    }

    /// **実行ファイルのパスも引用する**。解決先には空白が入りうるので、裸で置くと
    /// `C:\Program` を起動しようとして失敗する。
    #[test]
    fn the_program_path_is_quoted_too() {
        let command_line = command_line_for(&program(), Path::new(r"C:\work\project"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\work\project""#
        );
    }

    #[test]
    fn folder_is_passed_as_a_quoted_argument() {
        let command_line = command_line_for(
            std::ffi::OsStr::new(r"C:\Windows\explorer.exe"),
            Path::new(r"C:\work\project"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\Windows\explorer.exe" "C:\work\project""#
        );
    }

    /// 実環境で `explorer.exe` が解決でき、しかも**現在ディレクトリではなく**
    /// Windows ディレクトリの実体に決まること（#1360 / PR #1629 のレビュー指摘）。
    #[test]
    fn explorer_resolves_to_an_absolute_path_outside_the_current_directory() {
        let resolved = resolve_program(EXPLORER).expect("explorer.exe は必ず解決できる");
        let path = Path::new(&resolved);
        assert!(path.is_absolute(), "絶対パスであること: {}", path.display());
        assert!(path.is_file(), "実体を指していること: {}", path.display());
    }

    /// 末尾の `\` は倍にして閉じ引用符を守る。`"C:\"` のままでは `CommandLineToArgvW` が
    /// 引用符をエスケープ済みとみなし、`explorer.exe` へ `C:"` が渡る（ドライブ直下で必ず起きる）。
    ///
    /// 引用規則そのものの検証は [`process_launch`](crate::infrastructure::process_launch) に
    /// あるので、ここでは**この経路が実際にその規則を通っている**ことだけを見る。
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        let command_line = command_line_for(&program(), Path::new(r"C:\"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\\""#
        );
    }

    /// UNC 共有もそのまま渡す。先頭の `\\` は閉じ引用符の直前ではないので倍にしない。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for(&program(), Path::new(r"\\server\share\docs"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "\\server\share\docs""#
        );
    }

    /// `,` を含むフォルダー名を引用で守る。`explorer.exe` はカンマを引数の区切りに使うため
    /// （`/select,<パス>`）、裸で渡すと途中で切られて別の場所が開く。
    #[test]
    fn commas_in_folder_names_stay_inside_the_quotes() {
        let command_line = command_line_for(&program(), Path::new(r"C:\a,b\c"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\a,b\c""#
        );
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）も欠落させない。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、**存在しない別のパス**が
    /// 渡る（`explorer.exe` の起動自体は成功するので、失敗にすら見えない）。
    #[test]
    fn lone_surrogates_in_folder_names_survive() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\`
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x005C];
        let dir = OsString::from_wide(&raw);

        let command_line = command_line_for(&program(), Path::new(&dir));

        let mut expected: Vec<u16> =
            r#""C:\Program Files\Fake\explorer.exe" ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        // 末尾の `\` を倍にしてから閉じる。
        expected.extend("\\\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
