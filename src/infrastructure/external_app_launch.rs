//! 設定に登録した外部アプリでファイルを開く（#855 ビューアー / #1490 エディター）。
//!
//! 対象は「関連付けの既定アプリ」（`X` = [`ShellActionFileSystem::execute`]）でも「edit 動詞」
//! （明示指定の無い `E`）でもなく、**利用者が設定に登録したアプリ**。設定は
//! [`AppConfig::viewer_command`](crate::domain::config::AppConfig::viewer_command) /
//! [`AppConfig::editor_command`](crate::domain::config::AppConfig::editor_command) の
//! コマンドライン前置きで、ここではその末尾へ対象ファイルのパスを引数として足して起動する。
//!
//! # 前置き規約の単一の実装
//!
//! ビューアー（#855）とエディター（#1490）は**同じ規約**（前置き 1 本・前置き側の引用は
//! 利用者の責任・末尾のパスだけこちらが引用）なので、組み立ても起動もこの 1 か所に置く。
//! 拡張子別の振り分け（#1358 / #1384）も同じ規約に乗る予定で、そのときここへ足す先が
//! 1 つであることが前提になる。規約が 2 つに割れると「`V` では動く書き方が `E` では動かない」
//! が起きる——引用の責任分界が違うもう一方の流儀（#867 ユーザーコマンド）とは
//! [`user_command_launch`](crate::infrastructure::user_command_launch) で分かれている。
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
//!
//! パスは**複数渡せる**（#1490 の `[editor] multiple = "together"`）。並びはそのまま
//! 空白区切りの引数列になり、1 本ずつ独立に引用される。0 件で呼ぶのは呼び出し側の誤りで、
//! 前置きだけを引数なしで起動すると**エディターが空のウィンドウを開く**か、引数を要求する
//! アプリでは使い方の表示だけが出る——どちらも「押したのに何も起きなかった」に見える。

use crate::domain::error::AppError;
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, spawn_tracked};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;
use windows::core::Owned;

const SPACE: u16 = b' ' as u16;

/// `CreateProcessW` の `lpCommandLine` の上限（終端 NUL を含む UTF-16 文字数）。
///
/// 公開契約の値そのもの。超えるとプロセス生成自体が失敗するので、**組み立てる前ではなく
/// 組み立てた結果**で測る必要がある（前置きの長さも引用符もパス区切りも数に入る）。
pub const MAX_COMMAND_LINE: usize = 32_767;

/// `command`（前置き）で `paths` を開くためのコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる（理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。
fn command_line_for(command: &str, paths: &[PathBuf]) -> Vec<u16> {
    let mut command_line: Vec<u16> = command.encode_utf16().collect();
    for path in paths {
        command_line.push(SPACE);
        push_quoted(&mut command_line, path.as_os_str());
    }
    command_line.push(0);
    command_line
}

/// この 1 回の起動が `CreateProcessW` の長さ制限に収まるか（#1490 の PR レビュー P2）。
///
/// **判定は実際に組み立てて測る。** 「パス長の合計 + α」のような見積もりを別に書くと、
/// 引用規則を変えたとき（末尾の `\` を倍にする、区切りを変える）に見積もりだけが古くなり、
/// 「収まると判定したのに起動に失敗する」がずれて出る。組み立ては打鍵 1 回につき 2 回走るが、
/// 数万文字の `Vec<u16>` 1 本ぶんで、正しさと引き換えにする価値はない。
///
/// 呼び出し側はこれが偽なら**起動を試みずに**専用の理由で断ること。試みると
/// `CreateProcessW` は失敗し、[`AppError::ExternalOpenFailed`] は前置きを差し込むので
/// 「登録したエディターが悪い」という**原因の違う案内**になる（実機で確認済み——
/// 200 件の長いパスで 1 件も開かず「外部アプリで開けませんでした（…）」だけが出た）。
pub fn fits_command_line(command: &str, paths: &[PathBuf]) -> bool {
    command_line_for(command, paths).len() <= MAX_COMMAND_LINE
}

/// 登録済みの外部アプリ `command` で `paths` を開く（1 プロセス）。
///
/// 起動できなければ [`AppError::ExternalOpenFailed`] を返す。呼び出し側は無反応にせず
/// トーストで知らせること（登録したパスの打ち間違いはここでしか気付けない）。
///
/// `paths` が空のときは**起動せずに成功を返す**。空の選択で外部アプリの空ウィンドウを
/// 開かないためで、対象が無いこと自体は呼び出し側が先に判定して黙って戻る規約になっている
/// （`FileExecuteController` の `Nothing`）。
pub fn open_in_external_app(command: &str, paths: &[PathBuf]) -> Result<(), AppError> {
    if paths.is_empty() {
        return Ok(());
    }
    match launch(command, paths) {
        Ok(()) => {
            log::info!(
                "open_in_external_app: {} で {} 件を起動",
                command,
                paths.len()
            );
            Ok(())
        }
        Err(error) => {
            log::warn!("open_in_external_app: {} を起動できず ({error})", command);
            // 文言（`error-external-open`）は「対応するアプリがインストールされているか
            // 確認してください」なので、差し込むのは利用者が設定を見直せる登録内容そのもの。
            Err(AppError::ExternalOpenFailed(command.to_string()))
        }
    }
}

/// 1 回分の起動。実行ファイルが無ければ `CreateProcessW` が失敗する。
///
/// 作業ディレクトリは指定しない（＝ NextFiler と同じ）。対象は絶対パスで渡すため影響しない。
fn launch(command: &str, paths: &[PathBuf]) -> windows::core::Result<()> {
    let mut command_line = command_line_for(command, paths);
    spawn_detached(&mut command_line, None, PROCESS_CREATION_FLAGS(0))
}

/// 登録済みの外部アプリ `command` で `path` 1 本を開き、**プロセスのハンドルを返す**（#1458）。
///
/// リモートファイルの編集（一時フォルダーへ取得したコピーをエディターで開く）で、エディターの
/// 終了を待ってセッションを締めるために使う。組み立て（前置き規約・引用）は
/// [`open_in_external_app`] と共有し、最後の起動だけが `spawn_tracked` に変わる。
///
/// 返るハンドルが指すのは**起動したプロセス**で、既存のウィンドウへ引き渡して即座に終わる
/// アプリ（単一インスタンスのエディター）では、ユーザーが編集を終える前に終了する。呼び出し側は
/// 終了を「編集の終わり」と決め打たず、保存の検知（ファイル監視）を主にすること。
///
/// 失敗の写し方は [`open_in_external_app`] と同じ（[`AppError::ExternalOpenFailed`]）。
pub fn open_in_external_app_tracked(command: &str, path: &Path) -> Result<Owned<HANDLE>, AppError> {
    let paths = [path.to_path_buf()];
    let mut command_line = command_line_for(command, &paths);
    match spawn_tracked(&mut command_line, None, PROCESS_CREATION_FLAGS(0)) {
        Ok(process) => {
            log::info!("open_in_external_app_tracked: {command} で起動");
            Ok(process)
        }
        Err(error) => {
            log::warn!("open_in_external_app_tracked: {command} を起動できず ({error})");
            Err(AppError::ExternalOpenFailed(command.to_string()))
        }
    }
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

    /// 1 本のパスを渡すときの短縮（既存のケースはすべてこの形）。
    fn one(path: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(path)]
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
            let command_line = command_line_for(command, &one(path));
            assert_eq!(text(&command_line), expected, "{desc}");
        }
    }

    /// 複数のパスは**1 本ずつ独立に**引用して、前置きの後ろへ並べる（#1490 の
    /// `[editor] multiple = "together"`）。
    ///
    /// まとめて 1 つの引用符で囲むと、エディターには空白を含む 1 個の名前として渡り、
    /// 「そんなファイルは無い」か**新規ファイルの作成**になる（後者は気付きにくい）。
    #[test]
    fn multiple_paths_are_quoted_one_by_one() {
        let paths = [
            PathBuf::from(r"C:\work\a.txt"),
            PathBuf::from(r"C:\My Documents\b c.txt"),
            PathBuf::from(r"C:\work\d.txt"),
        ];
        let command_line = command_line_for("code.exe -n", &paths);
        assert_eq!(
            text(&command_line),
            r#"code.exe -n "C:\work\a.txt" "C:\My Documents\b c.txt" "C:\work\d.txt""#
        );
    }

    /// 長さの判定は**終端 NUL を含めて** `MAX_COMMAND_LINE` ちょうどまでを通す（#1490 の
    /// PR レビュー P2）。
    ///
    /// 境界で測るのは、`CreateProcessW` の契約が「終端 NUL を含めて 32,767 文字」だから——
    /// NUL を数え忘れると 1 文字ぶん甘くなり、**ちょうど上限のときだけ**起動に失敗する。
    /// パスの長さから逆算して、ちょうど収まる並びと 1 文字だけ超える並びの両方を作る。
    #[test]
    fn the_command_line_limit_is_checked_inclusive_of_the_terminating_nul() {
        let command = "code.exe";
        // 1 本のパスを渡したときの長さは「前置き + 空白 + 引用符 2 つ + パス + NUL」。
        // 逆算してちょうど上限に並ぶパスを作る（末尾に `\` が無いので倍化は起きない）。
        let overhead = command.len() + 4;
        let exact = PathBuf::from("x".repeat(MAX_COMMAND_LINE - overhead));

        assert_eq!(
            command_line_for(command, std::slice::from_ref(&exact)).len(),
            MAX_COMMAND_LINE,
            "ちょうど上限に並べられていること"
        );
        assert!(
            fits_command_line(command, std::slice::from_ref(&exact)),
            "終端 NUL を含めてちょうど上限なら通す"
        );

        // 1 文字だけ超える。ここを `<` で書くと**ちょうど上限のときだけ**余計に断る。
        let mut over = exact.clone().into_os_string();
        over.push("x");
        let over = [PathBuf::from(over)];
        assert_eq!(command_line_for(command, &over).len(), MAX_COMMAND_LINE + 1);
        assert!(
            !fits_command_line(command, &over),
            "1 文字でも超えたら通さない"
        );
    }

    /// 判定は**組み立てた結果**を測るので、パスを増やしたぶんの引用符と区切りも数に入る
    /// （PR #1902 レビュー P2）。
    ///
    /// 「パス長の合計」だけで見積もる実装だと、1 本あたり 3 文字（空白と引用符 2 つ）を
    /// 取りこぼす。数万文字の並びでは数百文字ぶんずれ、境界で判定が食い違う。
    #[test]
    fn the_limit_counts_the_quoting_added_per_path() {
        let command = "code.exe";
        // 「前置き + 素のパス長の合計 + NUL」がちょうど上限に収まる 2 本を並べる。
        // 1 本あたり 3 文字（空白 + 引用符 2 つ）を数えなければ通ってしまう境界。
        let budget = MAX_COMMAND_LINE - command.len() - 1;
        let paths = vec![
            PathBuf::from("x".repeat(budget / 2)),
            PathBuf::from("x".repeat(budget - budget / 2)),
        ];

        let raw: usize = paths.iter().map(|p| p.as_os_str().len()).sum();
        assert_eq!(
            raw + command.len() + 1,
            MAX_COMMAND_LINE,
            "素のパス長の合計だけならちょうど収まる並びであること"
        );
        assert!(
            command_line_for(command, &paths).len() > MAX_COMMAND_LINE,
            "引用符と区切りを足すと超えること"
        );
        assert!(
            !fits_command_line(command, &paths),
            "組み立てた結果で測っていれば断る"
        );
    }

    /// 対象が空なら前置きだけのコマンドラインになる（起動側はここへ来る前に返す）。
    ///
    /// 組み立てが**末尾に空白を残さない**ことを見ている。残すと `CreateProcessW` の
    /// `lpApplicationName` が `None` の解決で、末尾の空白ごと実行ファイル名を探す形になる。
    #[test]
    fn no_paths_leaves_the_prefix_alone() {
        assert_eq!(text(&command_line_for("notepad.exe", &[])), "notepad.exe");
    }

    /// 対象 0 件では起動そのものを試みない（＝外部アプリの空ウィンドウを開かない）。
    ///
    /// 実行ファイル名に実在しないものを渡しているので、`launch` まで進めば必ず
    /// [`AppError::ExternalOpenFailed`] になる。`Ok` が返るのは手前で切っている証拠。
    #[test]
    fn no_paths_does_not_launch() {
        assert!(
            open_in_external_app("nextfiler-no-such-program.exe", &[]).is_ok(),
            "0 件は起動を試みずに成功で返る"
        );
    }

    /// UNC 共有上のファイルもそのまま渡す。先頭の `\\` は閉じ引用符の直前ではないので
    /// 倍にしない（倍にすると別のパスになる）。引用規則そのものの検証は
    /// [`process_launch`](crate::infrastructure::process_launch) 側にある。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for("notepad.exe", &one(r"\\server\share\a.txt"));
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

        let command_line = command_line_for("notepad.exe", &[PathBuf::from(&path)]);

        let mut expected: Vec<u16> = "notepad.exe \"".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.extend("\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
