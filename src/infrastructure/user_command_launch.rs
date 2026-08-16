//! ユーザー定義外部コマンドの起動（#867）。
//!
//! 設定 `[[user_commands]]` に登録された「実行ファイル + 引数テンプレート + 作業ディレクトリ」
//! を、選択状態から取った値で埋めて起動する。テンプレートの読み方（マクロの綴り）は
//! [`user_command`](crate::domain::user_command) が持ち、ここは**値の差し込みと引用**だけを
//! 受け持つ。
//!
//! # 引用の責任分界（ビューアー #855 との違い）
//!
//! ビューアーの設定は「コマンドラインの前置き 1 本」で、引用は利用者の責任だった（引数付きの
//! 登録をそのまま通すため）。こちらは実行ファイルと引数を別々に持つので、**引用はすべて
//! こちらで行う**:
//!
//! - 実行ファイル: 常に 1 引数として引用する（`C:\Program Files\...` を利用者が囲まなくてよい）。
//!   ただし利用者が自分で `"` を付けていたらそのまま通す（二重引用にしない）。
//! - マクロで差し込むパス: 1 つずつ引用する。`$MF` は**チェックした件数ぶんの引数**へ広がる。
//! - テンプレートのリテラル部分: そのまま。オプションの綴り（`--diff=`）を壊さないため。
//!
//! したがってテンプレートに `"$F"` と書く必要はない（書くと二重引用になる）。
//!
//! # 起動できない場合
//!
//! 使っているマクロの値が今の選択状態から取れないとき（`$O` を使うのに 1 ペイン表示、
//! `$F` を使うのにカーソル行が無い）は起動せず [`MissingMacro`] を返す。値を空文字列で
//! 埋めて起動すると、外部ツールは「引数が足りない」ではなく**別の対象**（多くはカレント
//! ディレクトリ）に対して動いてしまう。

use crate::domain::user_command::{CommandMacro, Token};
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, to_wide};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

const SPACE: u16 = b' ' as u16;

/// マクロへ差し込む値。呼び出し側（UI）が現在の選択状態から埋める。
///
/// パスは `String` を経由せず [`PathBuf`] のまま持つ（`to_string_lossy()` を挟むと未対
/// サロゲートが U+FFFD へ置換され、存在しない別のパスが外部ツールへ渡る）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MacroValues {
    /// カーソル項目のフルパス（`$F` / `$N`）。無ければ `None`。
    pub focused: Option<PathBuf>,
    /// `$N` に使う名前を**呼び出し側が明示する**ときの値（#1735）。未設定なら
    /// [`focused`](Self::focused) の `file_name()` から作る。
    ///
    /// ツリーのドライブルート（`C:\`）のように、**対象としては正当なのに `file_name()` が
    /// `None` になる**ものがあるため。パスから機械的に導けない名前を知っているのは、その
    /// ノードを選んだ側だけである（一覧の項目は必ず名前を持つので供給しない）。
    pub focused_name: Option<OsString>,
    /// アクティブペインのカレントフォルダー（`$D`）。
    pub current_dir: Option<PathBuf>,
    /// チェック項目すべて（`$MF`）。未チェックならカーソル項目 1 件が入る。
    pub marked: Vec<PathBuf>,
    /// 逆ペインのカレントフォルダー（`$O`）。1 ペイン表示なら `None`。
    pub other_pane: Option<PathBuf>,
}

/// 値が無くて起動できなかったマクロ。UI はどれが足りないかを文言に差し込む。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingMacro(pub CommandMacro);

impl MacroValues {
    /// このマクロへ差し込める値があるか。
    ///
    /// 起動前の可否判定（UI 側）と実際の組み立てが**同じ判断**を使うために公開する。
    /// 別々に持つと「起動できると判定したのに組み立てで拒否される」がずれて出る。
    pub fn has_value(&self, command_macro: CommandMacro) -> bool {
        !self.values(command_macro).is_empty()
    }

    /// マクロ 1 つが展開する値の並び。値が無ければ空。
    fn values(&self, command_macro: CommandMacro) -> Vec<OsString> {
        match command_macro {
            CommandMacro::FullPath => self.one(self.focused.as_deref()),
            // 名前だけ（拡張子込み）。呼び出し側が名前を明示していればそれを使い、
            // 無ければパスから作る。ドライブ直下のように親を持たないパスでは `file_name()` が
            // `None` になるので、明示も無ければ値なし扱いにする（#867 / #1735）。
            CommandMacro::Name => match &self.focused_name {
                Some(name) => vec![name.clone()],
                None => self.one(
                    self.focused
                        .as_deref()
                        .and_then(Path::file_name)
                        .map(Path::new),
                ),
            },
            CommandMacro::Dir => self.one(self.current_dir.as_deref()),
            CommandMacro::Marked => self
                .marked
                .iter()
                .map(|path| path.as_os_str().to_os_string())
                .collect(),
            CommandMacro::OtherPane => self.one(self.other_pane.as_deref()),
        }
    }

    fn one(&self, value: Option<&Path>) -> Vec<OsString> {
        value
            .map(|path| vec![path.as_os_str().to_os_string()])
            .unwrap_or_default()
    }
}

/// `program` と展開済みテンプレートから、起動用のコマンドライン（NUL 終端）を組み立てる。
fn command_line_for(
    program: &str,
    tokens: &[Token],
    values: &MacroValues,
) -> Result<Vec<u16>, MissingMacro> {
    let mut command_line: Vec<u16> = Vec::new();
    push_program(&mut command_line, program);

    let args = expand(tokens, values, true)?;
    if !args.is_empty() {
        command_line.push(SPACE);
        command_line.extend_from_slice(&args);
    }

    command_line.push(0);
    Ok(command_line)
}

/// 実行ファイルを 1 引数として置く。利用者が既に `"` で囲んでいればそのまま通す。
fn push_program(out: &mut Vec<u16>, program: &str) {
    if program.starts_with('"') {
        out.extend(program.encode_utf16());
    } else {
        push_quoted(out, OsStr::new(program));
    }
}

/// トークン列を UTF-16 の文字列へ展開する。
///
/// `quote_values` が真なら差し込む値を Win32 の引用規則で囲む（コマンドライン用）。作業
/// ディレクトリのように「1 引数として解釈されない」文字列を作るときは囲まない——`"` ごと
/// パスの一部として扱われ、存在しないディレクトリになる。
fn expand(
    tokens: &[Token],
    values: &MacroValues,
    quote_values: bool,
) -> Result<Vec<u16>, MissingMacro> {
    let mut out: Vec<u16> = Vec::new();
    for token in tokens {
        match token {
            Token::Literal(text) => out.extend(text.encode_utf16()),
            Token::Macro(command_macro) => {
                let expanded = values.values(*command_macro);
                if expanded.is_empty() {
                    return Err(MissingMacro(*command_macro));
                }
                for (index, value) in expanded.iter().enumerate() {
                    // 複数値（`$MF`）は空白区切りの別々の引数にする。
                    if index > 0 {
                        out.push(SPACE);
                    }
                    if quote_values {
                        push_quoted(&mut out, value);
                    } else {
                        out.extend(to_wide(value).iter().take_while(|&&c| c != 0));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// 作業ディレクトリのテンプレートを展開する（NUL 終端）。テンプレートが空なら `None`。
fn working_dir_for(
    template: Option<&str>,
    values: &MacroValues,
) -> Result<Option<Vec<u16>>, MissingMacro> {
    let Some(template) = template.filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };
    let tokens = crate::domain::user_command::parse_template(template);
    let mut expanded = expand(&tokens, values, false)?;
    if expanded.is_empty() {
        return Ok(None);
    }
    expanded.push(0);
    Ok(Some(expanded))
}

/// 登録された外部コマンドを起動する。
///
/// 起動できたかどうかだけを返す（終了は待たない）。実行ファイルが見つからない・値が
/// 足りないといった失敗は呼び出し側がトーストで知らせること——無反応にすると、登録内容の
/// 打ち間違いに気付く手段が無い。
pub fn run_user_command(
    program: &str,
    args_template: &str,
    working_dir_template: Option<&str>,
    values: &MacroValues,
) -> Result<(), UserCommandError> {
    let tokens = crate::domain::user_command::parse_template(args_template);
    let mut command_line = command_line_for(program, &tokens, values)?;
    let working_dir = working_dir_for(working_dir_template, values)?;

    match spawn_detached(
        &mut command_line,
        working_dir.as_deref(),
        // ビューアー（#855）と同じく GUI アプリ前提なので `CREATE_NEW_CONSOLE` は付けない
        // （付けると起動のたびに空のコンソールウィンドウが出る）。
        PROCESS_CREATION_FLAGS(0),
    ) {
        Ok(()) => {
            log::info!("run_user_command: {program} を起動");
            Ok(())
        }
        Err(error) => {
            log::warn!("run_user_command: {program} を起動できず ({error})");
            Err(UserCommandError::LaunchFailed)
        }
    }
}

/// 起動できなかった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserCommandError {
    /// テンプレートが使っているマクロの値が今の状態から取れない。
    Missing(CommandMacro),
    /// `CreateProcessW` が失敗した（実行ファイルが無い・パスの打ち間違い）。
    LaunchFailed,
}

impl From<MissingMacro> for UserCommandError {
    fn from(missing: MissingMacro) -> Self {
        UserCommandError::Missing(missing.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::user_command::parse_template;

    /// NUL 終端のコマンドラインを、比較しやすいよう文字列へ戻す。
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "NUL 終端であること");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("妥当な UTF-16")
    }

    fn values() -> MacroValues {
        MacroValues {
            focused: Some(PathBuf::from(r"C:\work\a.txt")),
            current_dir: Some(PathBuf::from(r"C:\work")),
            marked: vec![
                PathBuf::from(r"C:\work\a.txt"),
                PathBuf::from(r"C:\work\b c.txt"),
            ],
            other_pane: Some(PathBuf::from(r"D:\backup")),
            ..Default::default()
        }
    }

    fn built(program: &str, template: &str) -> String {
        let tokens = parse_template(template);
        text(&command_line_for(program, &tokens, &values()).expect("値は揃っている"))
    }

    /// 実行ファイルとマクロは引用し、テンプレートのリテラルはそのまま通す（#867）。
    ///
    /// 引用を落とすと空白を含むパスが複数の引数へ割れ（外部ツールが「存在しないファイル」を
    /// 開く）、逆にリテラルまで引用すると `--diff=` のようなオプションの綴りが壊れる。
    #[test]
    fn program_and_macro_values_are_quoted_but_literals_are_not() {
        // (説明, 実行ファイル, 引数テンプレート, 期待するコマンドライン)
        let cases = [
            ("引数なしの登録", "notepad.exe", "", r#""notepad.exe""#),
            (
                "空白を含む実行ファイルは利用者が囲まなくてよい",
                r"C:\Program Files\Tool\tool.exe",
                "$F",
                r#""C:\Program Files\Tool\tool.exe" "C:\work\a.txt""#,
            ),
            (
                "利用者が囲んでいれば二重にしない",
                r#""C:\Program Files\Tool\tool.exe""#,
                "$F",
                r#""C:\Program Files\Tool\tool.exe" "C:\work\a.txt""#,
            ),
            (
                "オプションのリテラルは引用しない",
                "tool.exe",
                "--input $F --quiet",
                r#""tool.exe" --input "C:\work\a.txt" --quiet"#,
            ),
            (
                "オプションに直結する値も引用は値だけ",
                "tool.exe",
                "--input=$F",
                r#""tool.exe" --input="C:\work\a.txt""#,
            ),
            (
                "2 ペインの差分ツール",
                "diff.exe",
                "$D $O",
                r#""diff.exe" "C:\work" "D:\backup""#,
            ),
            (
                "名前だけのマクロ",
                "tool.exe",
                "$N",
                r#""tool.exe" "a.txt""#,
            ),
            (
                "チェック項目は件数ぶんの引数へ広がる",
                "tool.exe",
                "$MF",
                r#""tool.exe" "C:\work\a.txt" "C:\work\b c.txt""#,
            ),
        ];

        for (desc, program, template, expected) in cases {
            assert_eq!(built(program, template), expected, "{desc}");
        }
    }

    /// 値が取れないマクロを使っていたら起動しない（#867）。
    ///
    /// 空文字列で埋めて起動すると、外部ツールは引数不足ではなく**別の対象**（多くはカレント
    /// ディレクトリ）に対して動く。どれが足りないかを返して、UI がその旨を知らせる。
    #[test]
    fn missing_values_stop_the_launch_and_name_the_macro() {
        let no_other_pane = MacroValues {
            other_pane: None,
            ..values()
        };
        assert_eq!(
            command_line_for("diff.exe", &parse_template("$D $O"), &no_other_pane),
            Err(MissingMacro(CommandMacro::OtherPane))
        );

        // 使っていないマクロの値が無いことは妨げにならない。
        assert!(command_line_for("tool.exe", &parse_template("$D"), &no_other_pane).is_ok());

        let nothing_selected = MacroValues {
            focused: None,
            marked: Vec::new(),
            ..values()
        };
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$F"), &nothing_selected),
            Err(MissingMacro(CommandMacro::FullPath))
        );
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$MF"), &nothing_selected),
            Err(MissingMacro(CommandMacro::Marked))
        );
    }

    /// 作業ディレクトリは**引用しない**（1 引数として解釈される場所ではない）。
    ///
    /// 引用すると `"` ごとディレクトリ名の一部になり、`CreateProcessW` が
    /// 「そんなディレクトリは無い」で失敗する＝コマンド全体が起動しない。
    #[test]
    fn the_working_directory_is_expanded_without_quotes() {
        let values = MacroValues {
            current_dir: Some(PathBuf::from(r"C:\My Work")),
            ..values()
        };
        let dir = working_dir_for(Some("$D"), &values)
            .expect("値は揃っている")
            .expect("テンプレートがある");
        assert_eq!(text(&dir), r"C:\My Work");

        // 未設定・空欄は「指定しない」。
        assert_eq!(working_dir_for(None, &values), Ok(None));
        assert_eq!(working_dir_for(Some("   "), &values), Ok(None));
    }

    /// 作業ディレクトリのマクロも値が無ければ起動しない。
    #[test]
    fn the_working_directory_reports_missing_values_too() {
        let no_other_pane = MacroValues {
            other_pane: None,
            ..values()
        };
        assert_eq!(
            working_dir_for(Some("$O"), &no_other_pane),
            Err(MissingMacro(CommandMacro::OtherPane))
        );
    }

    /// 妥当な UTF-16 でないファイル名（未対のサロゲート）も欠落させない。
    ///
    /// 経路として `String` を通していないことの番人。通すとサロゲートが U+FFFD へ置換され、
    /// 外部ツールには**存在しない別のファイル**が渡る（起動はするので失敗に見えない）。
    #[test]
    fn lone_surrogates_reach_the_command_line() {
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let values = MacroValues {
            focused: Some(PathBuf::from(OsString::from_wide(&raw))),
            ..Default::default()
        };

        let command_line =
            command_line_for("tool.exe", &parse_template("$F"), &values).expect("値は揃っている");

        let mut expected: Vec<u16> = r#""tool.exe" ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.extend("\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        assert!(!command_line.contains(&0xFFFD));
    }

    /// ドライブ直下（`C:\`）が対象でも引用規則を通る。`$N` は名前を持たないので値なし。
    ///
    /// **これは「パスから名前を導けない」ことの規定**であって、「ドライブルートでは `$N` を
    /// 使えない」という規定ではない。名前を知っている側が
    /// [`MacroValues::focused_name`] で供給すればそちらが勝つ（#1735。下のテスト）。
    #[test]
    fn drive_roots_have_no_name_but_still_expand_as_a_path() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$F"), &values).unwrap()),
            r#""tool.exe" "C:\\""#
        );
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$N"), &values),
            Err(MissingMacro(CommandMacro::Name))
        );
    }

    /// 明示された名前は `file_name()` より優先される（#1735）。
    ///
    /// ツリーのドライブルートのように、対象としては正当なのにパスから名前を導けないものを
    /// 呼び出し側が救うための経路。これが無いと、`$N` を使う登録がドライブノードでだけ
    /// 「値が取れない」で止まる。
    #[test]
    fn an_explicit_name_wins_over_the_path() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            focused_name: Some(OsString::from("C:")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$N"), &values).unwrap()),
            r#""tool.exe" "C:""#
        );

        // 名前を持つ対象でも、明示された値が勝つ（供給側が 1 か所で決められる）。
        let renamed = MacroValues {
            focused: Some(PathBuf::from(r"C:\work\a.txt")),
            focused_name: Some(OsString::from("表示名")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$N"), &renamed).unwrap()),
            r#""tool.exe" "表示名""#
        );
    }
}
