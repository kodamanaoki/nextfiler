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
//!
//! # 環境変数と `$I`（#1537）
//!
//! `%NAME%` は定義されていれば値へ展開する（引数・作業ディレクトリ・実行ファイル）。未定義なら
//! `%NAME%` のまま出す。展開結果は引用しない（利用者が `"%X%"` と書いて囲む）。差し込んだ
//! マクロの値（パス）には展開を掛けない——ファイル名の `%` を守るため。`$I` の入力が空文字列
//! のときは値なし扱いで起動しない（空の引数を渡すと外部ツールが別の対象で動くため）。
//!
//! # 1 件ずつ繰り返し起動する登録（#1345）
//!
//! [`MacroValues::per_marked_item`] が「チェック項目 1 件ぶんずつの値」の並びを作る。**何回
//! 起こすか・そもそも割るかを決めるのはここではない**——テンプレートが項目を指しているか
//! （`CommandMacro::is_per_item`）と `per_item` の設定を突き合わせるのは呼び出し側で、ここは
//! 値の変換だけを受け持つ。[`run_user_command`] は 1 回ぶんを起こして戻る（終了は待たない）
//! ので、並びを順に渡すことが「マーク順に起こす」ことそのものになる。

use crate::domain::user_command::{CommandMacro, Token};
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, to_wide};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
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
    /// 逆ペインのカーソル項目のフルパス（`$OF` / `$OC` / `$OX`）。1 ペイン表示・`..`・
    /// ローカル実体でない場合は `None`。
    pub other_focused: Option<PathBuf>,
    /// 逆ペインのチェック項目すべて（`$MO`）。未チェックならカーソル項目 1 件が入る。
    pub other_marked: Vec<PathBuf>,
    /// `$I` の入力値。尋ねる前・空入力は `None`（空文字列は値なし扱い。空の引数を渡すと
    /// 外部ツールが別の対象で動くため）。
    pub input: Option<OsString>,
    /// NextFiler の実行ファイルのフォルダー（`$~`）。
    pub app_dir: Option<PathBuf>,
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

    /// チェック項目 1 件ぶんずつの値へ割る（#1345）。並びは [`marked`](Self::marked) の順。
    ///
    /// 各要素では `$F` / `$N` / `$MF` がその 1 件だけを指し、`$D` / `$O` は据え置く——
    /// 場所を指すマクロは項目ごとに変わらない。逆ペインの値（`$OF` 系・`$MO`）・`$I`・`$~` も
    /// 同じく据え置く（チェック項目 1 件ごとには変わらない）。
    ///
    /// # `focused_name` を引き継ぐ条件
    ///
    /// 呼び出し側が明示した名前（#1735 のツリーノード）は、**その名前が指していた項目**の
    /// ぶんにだけ引き継ぐ。無条件に配ると、複数件へ割ったときに全部が同じ名前になり、
    /// `$N` が「別の項目の名前」で埋まる（外部ツールは成功するので気付けない）。
    /// 引き継がなかった要素はパスから導く既定の経路へ落ちる。
    ///
    /// `marked` が空なら空を返す。呼び出し側は「割った結果が空なら反復しない」ではなく
    /// **割る前に値の有無を判定する**こと——`$MF` の値が無いことは起動を止める理由
    /// （[`MissingMacro`]）であって、0 回起動して成功したことにしてよい状態ではない。
    pub fn per_marked_item(&self) -> Vec<MacroValues> {
        self.marked
            .iter()
            .map(|path| MacroValues {
                focused: Some(path.clone()),
                focused_name: (self.focused.as_deref() == Some(path.as_path()))
                    .then(|| self.focused_name.clone())
                    .flatten(),
                current_dir: self.current_dir.clone(),
                marked: vec![path.clone()],
                other_pane: self.other_pane.clone(),
                other_focused: self.other_focused.clone(),
                other_marked: self.other_marked.clone(),
                input: self.input.clone(),
                app_dir: self.app_dir.clone(),
            })
            .collect()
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
            CommandMacro::OtherFullPath => self.one(self.other_focused.as_deref()),
            CommandMacro::OtherName => self.one(
                self.other_focused
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(Path::new),
            ),
            CommandMacro::OtherStem => self
                .other_focused
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| vec![stem_of(name)])
                .unwrap_or_default(),
            CommandMacro::OtherMarked => self
                .other_marked
                .iter()
                .map(|path| path.as_os_str().to_os_string())
                .collect(),
            // 空入力は値なし（空の引数で起動しない）。
            CommandMacro::Input => self
                .input
                .iter()
                .filter(|input| !input.is_empty())
                .cloned()
                .collect(),
            CommandMacro::AppDir => self.one(self.app_dir.as_deref()),
        }
    }

    fn one(&self, value: Option<&Path>) -> Vec<OsString> {
        value
            .map(|path| vec![path.as_os_str().to_os_string()])
            .unwrap_or_default()
    }
}

/// ファイル名から拡張子を除いたもの（`$OX`）。規則は
/// [`split_stem_ext`](crate::domain::file_name::split_stem_ext) と同じ（最後の `.` 以降が
/// 拡張子。先頭ドットのみ・末尾ドットは拡張子扱いしない）。未対サロゲートを含みうるので
/// `String` を通さず UTF-16 単位で処理する。
fn stem_of(name: &OsStr) -> OsString {
    let wide: Vec<u16> = name.encode_wide().collect();
    let dot = u16::from(b'.');
    let end = match wide.iter().rposition(|&unit| unit == dot) {
        Some(index) if index > 0 && index + 1 < wide.len() => index,
        _ => wide.len(),
    };
    OsString::from_wide(&wide[..end])
}

/// 環境変数の引き当て。注入できるようにして、テストが実環境に依存しないようにする。
type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// `program` と展開済みテンプレートから、起動用のコマンドライン（NUL 終端）を組み立てる。
fn command_line_for(
    program: &str,
    tokens: &[Token],
    values: &MacroValues,
) -> Result<Vec<u16>, MissingMacro> {
    command_line_with(program, tokens, values, &|name| std::env::var_os(name))
}

fn command_line_with(
    program: &str,
    tokens: &[Token],
    values: &MacroValues,
    env: EnvLookup<'_>,
) -> Result<Vec<u16>, MissingMacro> {
    let mut command_line: Vec<u16> = Vec::new();
    let program = OsString::from_wide(&expand_env_only(program, env));
    push_program(&mut command_line, &program);

    let args = expand_with(tokens, values, true, env)?;
    if !args.is_empty() {
        command_line.push(SPACE);
        command_line.extend_from_slice(&args);
    }

    command_line.push(0);
    Ok(command_line)
}

/// 実行ファイルを 1 引数として置く。利用者が既に `"` で囲んでいればそのまま通す。
fn push_program(out: &mut Vec<u16>, program: &OsStr) {
    if program.encode_wide().next() == Some(u16::from(b'"')) {
        out.extend(program.encode_wide());
    } else {
        push_quoted(out, program);
    }
}

/// 環境変数 1 つぶんを UTF-16 で出す。未定義なら `%name%` のまま。
fn push_env(out: &mut Vec<u16>, name: &str, env: EnvLookup<'_>) {
    match env(name) {
        Some(value) => out.extend(value.encode_wide()),
        None => {
            out.push(u16::from(b'%'));
            out.extend(name.encode_utf16());
            out.push(u16::from(b'%'));
        }
    }
}

/// `$` を解釈せず `%NAME%` だけを展開する（実行ファイルの欄用）。
fn expand_env_only(text: &str, env: EnvLookup<'_>) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for token in crate::domain::user_command::parse_env_only(text) {
        match token {
            Token::Literal(text) => out.extend(text.encode_utf16()),
            Token::Env(name) => push_env(&mut out, &name, env),
            Token::Macro(_) => unreachable!("parse_env_only はマクロを返さない"),
        }
    }
    out
}

/// トークン列を UTF-16 の文字列へ展開する。
///
/// `quote_values` が真なら差し込む値を Win32 の引用規則で囲む（コマンドライン用）。作業
/// ディレクトリのように「1 引数として解釈されない」文字列を作るときは囲まない——`"` ごと
/// パスの一部として扱われ、存在しないディレクトリになる。
fn expand_with(
    tokens: &[Token],
    values: &MacroValues,
    quote_values: bool,
    env: EnvLookup<'_>,
) -> Result<Vec<u16>, MissingMacro> {
    let mut out: Vec<u16> = Vec::new();
    for token in tokens {
        match token {
            Token::Literal(text) => out.extend(text.encode_utf16()),
            // 展開結果は引用しない。差し込んだマクロの値には掛けない（下の腕で直接出す）。
            Token::Env(name) => push_env(&mut out, name, env),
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

/// 作業ディレクトリのテンプレートで、**実際に 2 件以上の値へ広がる**マクロを返す（#2395）。
///
/// 作業ディレクトリは 1 つのパスしか受け取れないので、そこへ複数の値を差し込むと空白で
/// 連結された存在しないパスになる。判定を `CommandMacro::is_multi_valued` ではなく**値の件数**
/// で行うのは、1 件に落ちる場面では正当な 1 つのパスになるため——「チェックしたフォルダーで
/// 起動する」登録をそれで書ける。`$MF` はチェック 1 件以下・`per_item` の各回・ツリーや
/// タブからの起動で、`$MO` は逆ペインのチェックが 1 件以下のときに 1 件になる（`$MO` は
/// `per_item` で割られない）。
///
/// 起動前の判定（UI 側）と組み立て（[`working_dir_with`]）が**同じ判断**を使うために公開する
/// （[`MacroValues::has_value`] と同じ理由）。
pub fn working_dir_conflict(template: Option<&str>, values: &MacroValues) -> Option<CommandMacro> {
    // 空欄の扱いは組み立て側（`working_dir_with`）と揃える。
    let template = template.filter(|t| !t.trim().is_empty())?;
    let tokens = crate::domain::user_command::parse_template(template);
    crate::domain::user_command::macros_used(&tokens)
        .into_iter()
        .find(|&command_macro| values.values(command_macro).len() > 1)
}

/// 作業ディレクトリのテンプレートを展開する（NUL 終端）。テンプレートが空なら `None`。
fn working_dir_for(
    template: Option<&str>,
    values: &MacroValues,
) -> Result<Option<Vec<u16>>, UserCommandError> {
    working_dir_with(template, values, &|name| std::env::var_os(name))
}

fn working_dir_with(
    template: Option<&str>,
    values: &MacroValues,
    env: EnvLookup<'_>,
) -> Result<Option<Vec<u16>>, UserCommandError> {
    let Some(template) = template.filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };
    // 複数の値を空白で連結して 1 本のパスにはしない（#2395）。UI 側の判定を通らない経路が
    // できても、存在しないパスで起動することはない。
    if let Some(command_macro) = working_dir_conflict(Some(template), values) {
        return Err(UserCommandError::MultiValuedWorkingDir(command_macro));
    }
    let tokens = crate::domain::user_command::parse_template(template);
    let mut expanded = expand_with(&tokens, values, false, env)?;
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
    /// 作業ディレクトリのマクロが複数の値へ広がった（#2395）。作業ディレクトリは 1 つしか
    /// 受け取れない。
    MultiValuedWorkingDir(CommandMacro),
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

    /// チェック項目ごとに割った値は、項目系マクロだけがその 1 件を指す（#1345）。
    ///
    /// 場所（`$D` / `$O`）まで割ってしまうと、2 件目以降の作業ディレクトリや逆ペインが
    /// 消えて **`$D` を併記した登録だけが 1 件目しか動かない**。順序を落とすと、外部ツールへ
    /// 渡る並びがマーク順と食い違う（連番を振る用途で結果が変わる）。
    #[test]
    fn splitting_per_marked_item_moves_only_the_item_macros() {
        let split = values().per_marked_item();

        assert_eq!(split.len(), 2, "チェック件数ぶんに割れる");
        for (index, (expected, values)) in [r"C:\work\a.txt", r"C:\work\b c.txt"]
            .iter()
            .zip(&split)
            .enumerate()
        {
            let expected = PathBuf::from(expected);
            assert_eq!(
                values.focused.as_ref(),
                Some(&expected),
                "{index} 件目の $F"
            );
            assert_eq!(values.marked, vec![expected], "{index} 件目の $MF");
            // 場所は据え置き。
            assert_eq!(values.current_dir, Some(PathBuf::from(r"C:\work")));
            assert_eq!(values.other_pane, Some(PathBuf::from(r"D:\backup")));
        }

        // 引数の組み立てまで通して、実際に 1 件ずつのコマンドラインになること。
        let tokens = parse_template("$MF");
        let built: Vec<String> = split
            .iter()
            .map(|values| text(&command_line_for("tool.exe", &tokens, values).expect("値がある")))
            .collect();
        assert_eq!(
            built,
            vec![
                r#""tool.exe" "C:\work\a.txt""#,
                r#""tool.exe" "C:\work\b c.txt""#,
            ]
        );
    }

    /// 明示された名前（#1735）は、その名前が指していた項目のぶんにだけ引き継ぐ（#1345）。
    ///
    /// 無条件に配ると全要素の `$N` が同じ名前で埋まり、**2 件目以降が別の項目の名前で
    /// 起動する**。引き継がなかった要素はパスから導く既定の経路へ落ちる。
    #[test]
    fn an_explicit_name_follows_only_its_own_item() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            focused_name: Some(OsString::from("C:")),
            marked: vec![PathBuf::from(r"C:\"), PathBuf::from(r"C:\work\a.txt")],
            ..Default::default()
        };
        let split = values.per_marked_item();

        assert_eq!(split[0].focused_name.as_deref(), Some(OsStr::new("C:")));
        assert_eq!(split[1].focused_name, None, "別の項目へは配らない");
        // 引き継がなかった側は `file_name()` から導かれる。
        assert_eq!(
            split[1].values(CommandMacro::Name),
            vec![OsString::from("a.txt")]
        );
        // 引き継いだ側は、パスからは導けない名前をそのまま出す。
        assert_eq!(
            split[0].values(CommandMacro::Name),
            vec![OsString::from("C:")]
        );
    }

    /// チェックが無ければ割る先も無い（#1345）。呼び出し側が「0 回起動して成功」にしない
    /// ための足場——`$MF` の値が無いことは [`MissingMacro`] であって、静かに何もしない
    /// 状態ではない。
    #[test]
    fn splitting_an_empty_selection_yields_nothing() {
        let values = MacroValues {
            marked: Vec::new(),
            ..values()
        };
        assert!(values.per_marked_item().is_empty());
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$MF"), &values),
            Err(MissingMacro(CommandMacro::Marked))
        );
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
            Err(UserCommandError::Missing(CommandMacro::OtherPane))
        );
    }

    /// 作業ディレクトリが止まるのは、マクロが**実際に 2 件以上へ広がったとき**だけ（#2395）。
    ///
    /// `is_multi_valued` で判定すると、チェック 1 件の `$MF`（チェックしたフォルダーで起動する
    /// 登録）まで止まる。逆に判定を外すと、2 件が空白で連結された存在しないパスになる。
    #[test]
    fn working_dir_conflict_only_when_values_actually_spread() {
        let two = values(); // marked は 2 件
        let one = MacroValues {
            marked: vec![PathBuf::from(r"C:\work\sub")],
            other_marked: vec![PathBuf::from(r"D:\backup\x")],
            ..values()
        };
        let other_two = MacroValues {
            other_marked: vec![PathBuf::from(r"D:\a"), PathBuf::from(r"D:\b")],
            ..one.clone()
        };
        // (説明, テンプレート, 値, 期待)
        let cases = [
            ("2 件の $MF", Some("$MF"), &two, Some(CommandMacro::Marked)),
            (
                "リテラルに続く 2 件の $MF",
                Some(r"$MF\sub"),
                &two,
                Some(CommandMacro::Marked),
            ),
            (
                "2 件の $MO",
                Some("$MO"),
                &other_two,
                Some(CommandMacro::OtherMarked),
            ),
            ("1 件の $MF", Some("$MF"), &one, None),
            ("1 件の $MO", Some("$MO"), &one, None),
            ("$D は単一値", Some("$D"), &two, None),
            ("テンプレートなし", None, &two, None),
        ];
        for (desc, template, values, expected) in cases {
            assert_eq!(working_dir_conflict(template, values), expected, "{desc}");
        }
    }

    /// 組み立て側も複数値を連結せずに拒否する（#2395）。UI の判定を通らない経路ができても、
    /// 空白で連結した存在しないパスで `CreateProcessW` を呼ばない番人。
    #[test]
    fn working_dir_with_rejects_multiple_values() {
        assert_eq!(
            working_dir_for(Some("$MF"), &values()),
            Err(UserCommandError::MultiValuedWorkingDir(
                CommandMacro::Marked
            ))
        );
        let one = MacroValues {
            marked: vec![PathBuf::from(r"C:\My Work")],
            ..values()
        };
        let dir = working_dir_for(Some("$MF"), &one)
            .expect("1 件なら展開できる")
            .expect("テンプレートがある");
        assert_eq!(text(&dir), r"C:\My Work");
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

    fn with_other() -> MacroValues {
        MacroValues {
            other_focused: Some(PathBuf::from(r"D:\backup\x y.tar.gz")),
            other_marked: vec![
                PathBuf::from(r"D:\backup\x y.tar.gz"),
                PathBuf::from(r"D:\backup\z.txt"),
            ],
            ..values()
        }
    }

    /// 注入した環境変数 `X`→`VAL` だけが定義されている世界。
    fn fake_env(name: &str) -> Option<OsString> {
        (name == "X").then(|| OsString::from("VAL"))
    }

    fn built_with_env(program: &str, template: &str, values: &MacroValues) -> String {
        text(
            &command_line_with(program, &parse_template(template), values, &fake_env)
                .expect("値は揃っている"),
        )
    }

    /// 逆ペインのマクロは other_focused / other_marked から展開される（#1537）。
    #[test]
    fn other_pane_macros_expand_to_the_other_pane_values() {
        let values = with_other();
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template("$OF $OC $OX $MO"), &values).unwrap()),
            r#""t.exe" "D:\backup\x y.tar.gz" "x y.tar.gz" "x y.tar" "D:\backup\x y.tar.gz" "D:\backup\z.txt""#
        );
    }

    /// `$OX` は `split_stem_ext` と同じ規則（#1537）。
    #[test]
    fn other_stem_follows_split_stem_ext() {
        for name in [
            "a.txt",
            "archive.tar.gz",
            "noext",
            ".gitignore",
            "trailing.",
            "dir.d",
        ] {
            let values = MacroValues {
                other_focused: Some(PathBuf::from(format!(r"D:\{name}"))),
                ..Default::default()
            };
            assert_eq!(
                values.values(CommandMacro::OtherStem),
                vec![OsString::from(
                    crate::domain::file_name::split_stem_ext(name).0
                )],
                "{name}"
            );
        }
        let table = [
            ("a.txt", "a"),
            ("archive.tar.gz", "archive.tar"),
            ("noext", "noext"),
            (".gitignore", ".gitignore"),
            ("trailing.", "trailing."),
        ];
        for (name, stem) in table {
            assert_eq!(stem_of(OsStr::new(name)), OsString::from(stem), "{name}");
        }
    }

    /// 未対サロゲートを含む名前でも `$OX` は欠落・置換しない。
    #[test]
    fn other_stem_keeps_lone_surrogates() {
        let raw = [0xD800, 0x002E, 0x0074];
        assert_eq!(
            stem_of(&OsString::from_wide(&raw)),
            OsString::from_wide(&[0xD800])
        );
    }

    #[test]
    fn missing_other_focus_blocks_launch() {
        let values = MacroValues {
            other_focused: None,
            other_marked: Vec::new(),
            ..values()
        };
        assert_eq!(
            command_line_for("t.exe", &parse_template("$OF"), &values),
            Err(MissingMacro(CommandMacro::OtherFullPath))
        );
        assert_eq!(
            command_line_for("t.exe", &parse_template("$MO"), &values),
            Err(MissingMacro(CommandMacro::OtherMarked))
        );
    }

    /// 空入力は値なし（空の引数で外部ツールを起こさない）。
    #[test]
    fn empty_input_is_missing() {
        let empty = MacroValues {
            input: Some(OsString::new()),
            ..values()
        };
        assert_eq!(
            command_line_for("t.exe", &parse_template("$I"), &empty),
            Err(MissingMacro(CommandMacro::Input))
        );
        let some = MacroValues {
            input: Some(OsString::from("x y")),
            ..values()
        };
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template("$I"), &some).unwrap()),
            r#""t.exe" "x y""#
        );
    }

    #[test]
    fn app_dir_expands() {
        let values = MacroValues {
            app_dir: Some(PathBuf::from(r"C:\Program Files\NextFiler")),
            ..values()
        };
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template(r"$~\tool.exe"), &values).unwrap()),
            r#""t.exe" "C:\Program Files\NextFiler"\tool.exe"#
        );
    }

    /// リテラルの `%X%` は展開し、差し込んだパスの `%X%` は展開しない。
    #[test]
    fn env_vars_expand_in_literals_but_not_in_substituted_paths() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\p\%X%.txt")),
            ..values()
        };
        assert_eq!(
            built_with_env("t.exe", "--a=%X% $F", &values),
            r#""t.exe" --a=VAL "C:\p\%X%.txt""#
        );
    }

    #[test]
    fn undefined_env_var_stays_literal() {
        assert_eq!(
            built_with_env("t.exe", "--a=%NOPE%", &values()),
            r#""t.exe" --a=%NOPE%"#
        );
    }

    #[test]
    fn env_vars_expand_in_program_and_working_dir() {
        let values = values();
        assert_eq!(
            built_with_env(r"%X%\tool.exe", "", &values),
            r#""VAL\tool.exe""#
        );
        assert_eq!(
            built_with_env(r#""%X%\tool.exe""#, "", &values),
            r#""VAL\tool.exe""#
        );
        let dir = working_dir_with(Some(r"%X%\w"), &values, &fake_env)
            .unwrap()
            .unwrap();
        assert_eq!(text(&dir), r"VAL\w");
    }

    #[test]
    fn per_marked_item_keeps_other_pane_and_input() {
        let values = MacroValues {
            input: Some(OsString::from("in")),
            app_dir: Some(PathBuf::from(r"C:\app")),
            ..with_other()
        };
        let split = values.per_marked_item();
        assert_eq!(split.len(), 2);
        for item in &split {
            assert_eq!(item.other_focused, values.other_focused);
            assert_eq!(item.other_marked, values.other_marked);
            assert_eq!(item.input, values.input);
            assert_eq!(item.app_dir, values.app_dir);
        }
    }
}
