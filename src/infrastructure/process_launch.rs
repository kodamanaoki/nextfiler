//! 外部プロセスを起動する共通部（#867 で #855 / #877 から抽出）。
//!
//! 「登録されたアプリを起動する」経路は 3 つある——ビューアー（`V`、#855）・ターミナル
//! （#877）・ユーザー定義外部コマンド（`Shift+X`、#867）。どれも同じ 2 つの決めごとに
//! 従うため、コマンドラインの引用とプロセス生成をここへ集約する。各モジュールは
//! 「何を起動するか」だけを持つ。
//!
//! # 1. `CreateProcessW` を直接呼ぶ
//!
//! - **`std::process::Command`**: 標準ハンドルを継承させるため、NextFiler をコンソールから
//!   起動していると（`cargo run` 等）子プロセスの入出力が起動元の端末へ流れ込む
//!   （#877 で A/B 実測）。
//! - **`ShellExecuteW`**: 何も起動できなかった場合でも 32 より大きい値（＝成功）を返すことが
//!   あり、起動できたかどうかの判断材料にならない。登録内容の打ち間違いを利用者へ返す
//!   経路なので、失敗が失敗として返ることが要る。
//!
//! `lpApplicationName` は常に `None`。実行ファイルの検索を OS に任せると、PATH 上の名前だけの
//! 登録（`notepad.exe`）もアプリ実行エイリアス（`wt.exe`）も解決される。
//!
//! ただし**アプリが名前を決め打ちしている起動先**（ターミナル・エクスプローラー）は、
//! コマンドラインに載せる前に [`resolve_program`] で絶対パスへ解決する。裸の名前は
//! **現在ディレクトリを含む探索順**で解決されるため、そこに同名の exe を置かれると
//! 別のバイナリが起動する（`runas` の経路では、それへ UAC の同意を与えてしまう）。
//! 利用者が登録した外部コマンド（#855 / #867）は「利用者が書いた文字列をそのまま起動する」
//! のが仕様なので、こちらは解決しない。
//!
//! # 2. コマンドラインは UTF-16 のまま組み立てる
//!
//! Windows のファイル名は妥当な UTF-16 とは限らない（未対のサロゲートを含みうる）。
//! `to_string_lossy()` を挟むと U+FFFD へ置換され、**存在しない別のパス**が起動先へ渡る
//! （起動自体は成功するので失敗にすら見えない）。パスは [`push_quoted`] / [`to_wide`] で
//! `OsStr` から直接 `Vec<u16>` へ載せる。

use std::ffi::{OsStr, OsString};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{Owned, PCWSTR, PWSTR};

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// Win32 の引用規則で引数 1 個を囲んで `out` へ足す。
///
/// `CommandLineToArgvW` で元の 1 個の文字列へ戻る形にする。`\` は**直後が `"` のときだけ**
/// 意味を持つので、そこだけ手当てする:
///
/// - 閉じ引用符の直前の `\` は引用符をエスケープしてしまうため倍にする（`C:\` → `"C:\\"`）。
///   怠るとドライブ直下や末尾が `\` のパスで引用符が食われ、起動先へ壊れたパス（`C:"`）が渡る。
/// - 値の中の `"` は `\"` にし、その直前に連なる `\` も倍にする（`a\"b` → `"a\\\"b"`）。
///   パスには `"` が現れないので以前は扱っていなかったが、ユーザーコマンドの `$I`（#1537）は
///   任意の入力を 1 引数として渡すため、`a" b` が `"a" b"` になって `a` と `b` の 2 引数に
///   割れていた（PR #2394 レビュー P2）。
///
/// `"` を含まない値の出力はこれまでと同じ（パスの呼び出し元に影響しない）。
pub fn push_quoted(out: &mut Vec<u16>, value: &OsStr) {
    use std::os::windows::ffi::OsStrExt;

    out.push(QUOTE);
    let mut backslashes = 0usize;
    for unit in value.encode_wide() {
        match unit {
            BACKSLASH => backslashes += 1,
            QUOTE => {
                // 連なる `\` を倍にし、`"` 自身もエスケープする。
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
                out.push(QUOTE);
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                out.push(unit);
                backslashes = 0;
            }
        }
    }
    // 閉じ引用符の直前に来る `\` は倍にする。
    out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    out.push(QUOTE);
}

/// ワイド文字列（NUL 終端）へ変換する。`String` を経由しないので、妥当な UTF-16 でない
/// ファイル名も欠落しない。
pub fn to_wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// 実行ファイル名（`wt.exe` 等）を**現在ディレクトリを見ずに**絶対パスへ解決する（#1360）。
/// 見つからなければ `None`。
///
/// # なぜ裸の名前のまま渡さないか
///
/// `CreateProcessW`（`lpApplicationName` が `None`）も `ShellExecuteExW` も、パスを含まない
/// 実行ファイル名は**現在ディレクトリを含む探索順**で解決する。NextFiler の現在ディレクトリは
/// ショートカットの「作業フォルダー」次第で書き込み可能な場所になりうるので、そこに同名の
/// exe を置かれると**利用者が意図した端末のつもりで別のバイナリを起動する**。`runas` の
/// 経路では、その別のバイナリへ UAC の同意を与えてしまう（PR #1629 のレビュー指摘）。
///
/// 実測（2026-08-14）では、`wt.exe` / `pwsh.exe` / `powershell.exe` のいずれも、同名 exe を
/// 現在ディレクトリと `lpDirectory` の両方に置いても**本物が起動した**——`pwsh` と
/// `powershell` は `App Paths` の登録がファイルシステム探索より先に効くため、`wt.exe` は
/// アプリ実行エイリアスのため。だが**この保護は名前ごとにも環境ごとにも違う仕組みで、
/// こちらが制御できない**（`App Paths` を持たない配置の `pwsh.exe` はファイルシステム探索へ
/// 落ちる）。昇格を伴う起動で非保証の挙動に頼らない。
///
/// # 探索する場所
///
/// システムディレクトリ → Windows ディレクトリ → `PATH` の**絶対パスのエントリ**だけ。
/// 相対エントリ（`.` や `bin` など）は現在ディレクトリ基準で解決されるため落とす。
/// システムディレクトリを先頭に置くのは、`PATH` を汚されても `powershell.exe` が
/// System32 の実体に決まるようにするため。
pub fn resolve_program(program: &str) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;

    let search_path = safe_search_path();
    let file = to_wide(OsStr::new(program));

    let mut buffer = vec![0u16; 512];
    // 1 回目で足りなければ必要長が返るので、取り直しは 1 回で足りる。
    for _ in 0..2 {
        // SAFETY: 2 つの入力は NUL 終端のワイド文字列で呼び出し中は生存している。
        //         `lpbuffer` は書き込み先で、返り値が実際の長さを教える。
        let written = unsafe {
            SearchPathW(
                PCWSTR(search_path.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                Some(&mut buffer),
                None,
            )
        } as usize;
        if written == 0 {
            return None;
        }
        if written < buffer.len() {
            return Some(OsString::from_wide(&buffer[..written]));
        }
        // バッファ不足。返り値は NUL を含む必要長。
        buffer = vec![0u16; written];
    }
    None
}

/// [`resolve_program`] が探索するディレクトリ列（`;` 区切り・NUL 終端）。
fn safe_search_path() -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let mut dirs: Vec<OsString> = Vec::new();
    if let Some(dir) = system_directory(GetSystemDirectoryW) {
        dirs.push(dir);
    }
    if let Some(dir) = system_directory(GetWindowsDirectoryW) {
        dirs.push(dir);
    }
    if let Some(path) = std::env::var_os("PATH") {
        // `Path::is_absolute` は Windows では「プレフィックス + ルート」を要求するので、
        // `.` も `bin` も `\dir`（カレントドライブ基準）も落ちる。
        dirs.extend(
            std::env::split_paths(&path)
                .filter(|entry| entry.is_absolute())
                .map(|entry| entry.into_os_string()),
        );
    }

    let mut joined: Vec<u16> = Vec::new();
    for dir in dirs {
        if !joined.is_empty() {
            joined.push(b';' as u16);
        }
        joined.extend(dir.encode_wide());
    }
    joined.push(0);
    joined
}

/// `GetSystemDirectoryW` / `GetWindowsDirectoryW` を呼んでパスを取る。
fn system_directory(get: unsafe fn(Option<&mut [u16]>) -> u32) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;

    let mut buffer = vec![0u16; 512];
    // SAFETY: 渡すのは書き込み可能なバッファだけ。返り値が実際の長さ（NUL を含まない）。
    let written = unsafe { get(Some(&mut buffer)) } as usize;
    if written == 0 || written >= buffer.len() {
        return None;
    }
    Some(OsString::from_wide(&buffer[..written]))
}

/// NUL 終端の `command_line` でプロセスを起動し、待たずに戻る。
///
/// `working_dir` は NUL 終端のワイド文字列（`None` なら NextFiler と同じ作業ディレクトリ）。
/// `flags` は経路ごとの差で、コンソールアプリを起動するターミナル（#877）だけが
/// `CREATE_NEW_CONSOLE` を渡す——GUI アプリ前提の経路に付けると、起動のたびに空の
/// コンソールウィンドウが出る。
///
/// ハンドルは継承させない（`bInheritHandles = false`）。起動したアプリはユーザーが閉じるまで
/// 生きるので終了は待たず、こちらが持つハンドルだけ閉じる（閉じないとプロセスオブジェクトが
/// 終了後も解放されない）。
pub fn spawn_detached(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<()> {
    // 受け取ったプロセスハンドルは、使わないのでここで閉じる（`Owned` の Drop）。
    create_process(command_line, working_dir, flags).map(drop)
}

/// [`spawn_detached`] と同じ起動で、**プロセスのハンドルを呼び出し側へ渡す**（#1458）。
///
/// 外部エディターの終了を待つ（編集セッションを締める）ために使う。`hThread` はここで閉じ、
/// `hProcess` だけを [`Owned`] で返す——落とせば Drop が `CloseHandle` するので、待たない
/// 経路でも漏れない。引数の規約（NUL 終端・継承なし）は [`spawn_detached`] と同じ。
pub fn spawn_tracked(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<Owned<HANDLE>> {
    create_process(command_line, working_dir, flags)
}

/// `CreateProcessW` の呼び出し 1 本（[`spawn_detached`] / [`spawn_tracked`] の共通部）。
/// `hThread` は閉じ、`hProcess` を所有ハンドルで返す。
fn create_process(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<Owned<HANDLE>> {
    debug_assert_eq!(command_line.last(), Some(&0), "コマンドラインは NUL 終端");
    debug_assert!(
        working_dir.is_none_or(|dir| dir.last() == Some(&0)),
        "作業ディレクトリは NUL 終端"
    );

    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: 2 つのワイド文字列は NUL 終端で、呼び出し中は生存している（`CreateProcessW` は
    //         コマンドラインバッファを書き換えることがあるため可変で渡す）。
    //         `lpApplicationName` は `None`（PATH 解決を OS へ委ねる）。
    unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            working_dir.map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
            &startup_info,
            &mut process_info,
        )?;
    }

    // SAFETY: 成功時にだけ返る、まだ閉じていない有効なハンドル 2 本。スレッドは使わないので閉じ、
    //         プロセスの所有権は返り値の `Owned` が持つ。
    unsafe {
        let _ = CloseHandle(process_info.hThread);
        Ok(Owned::new(process_info.hProcess))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn quoted(path: &str) -> String {
        let mut out = Vec::new();
        push_quoted(&mut out, Path::new(path).as_os_str());
        String::from_utf16(&out).expect("妥当な UTF-16")
    }

    /// `push_quoted` で囲んだ値が、`CommandLineToArgvW` で**元の 1 個の文字列**へ戻る
    /// （PR #2394 レビュー P2）。
    ///
    /// 期待する綴りを手で並べるのではなく、起動先が実際に使う解析器へ通して往復で見る。
    /// 綴りの表だと「書いた期待値ごと間違えた」を拾えない。先頭に実行ファイル役の引数を
    /// 置くのは、`CommandLineToArgvW` が先頭の引数だけ別の規則（`\` を解釈しない）で読むため。
    #[test]
    fn quoted_values_round_trip_through_command_line_to_argv() {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;

        for value in [
            "plain",
            "with space",
            r"C:\",
            r"C:\dir\",
            r"C:\Program Files\x",
            r#"a" b"#,
            r#""quoted""#,
            r#"a\"b"#,
            r#"a\\"b"#,
            r#"end\\"#,
            r#"x\" y\"#,
            "",
        ] {
            let mut line: Vec<u16> = "tool.exe ".encode_utf16().collect();
            push_quoted(&mut line, OsStr::new(value));
            line.push(0);

            let mut argc = 0;
            let argv = unsafe { CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut argc) };
            assert!(!argv.is_null(), "{value:?} の解析に失敗");
            let args: Vec<String> = (0..argc as usize)
                .map(|i| unsafe { (*argv.add(i)).to_string() }.expect("妥当な UTF-16"))
                .collect();
            unsafe {
                let _ = LocalFree(Some(HLOCAL(argv.cast())));
            }

            assert_eq!(
                args,
                vec!["tool.exe".to_string(), value.to_string()],
                "{value:?} が 1 個の引数として戻るべき（組み立て: {}）",
                String::from_utf16_lossy(&line[..line.len() - 1])
            );
        }
    }

    /// `"` を含まない値（パス）の綴りは従来どおり（PR #2394 で引用規則を広げても変えない）。
    #[test]
    fn values_without_quotes_keep_their_spelling() {
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\a b\c"), r#""C:\a b\c""#);
        assert_eq!(quoted(r"\\server\share\"), r#""\\server\share\\""#);
    }

    /// [`safe_search_path`] に**現在ディレクトリを持ち込まない**（#1360 / PR #1629）。
    ///
    /// `PATH` に相対エントリ（`.` や `bin`、カレントドライブ基準の `\tools`）が混ざっていると、
    /// `SearchPathW` はそれを現在ディレクトリ基準で解決する——裸の名前を渡すのをやめた意味が
    /// そこで消える。**環境変数の中身に依存せず**判定できるよう、`PATH` を差し替えて測る。
    #[test]
    fn the_search_path_drops_relative_entries() {
        // 他のテストと `PATH` を取り合わないよう、この 1 か所でだけ差し替えて元へ戻す。
        let saved = std::env::var_os("PATH");
        // SAFETY: 単一スレッドで実行される 1 テスト内での差し替えで、最後に必ず戻す。
        unsafe {
            std::env::set_var("PATH", r".;bin;\tools;C:\abs\one;;D:\abs\two");
        }
        let joined = String::from_utf16(&safe_search_path()).expect("妥当な UTF-16");
        unsafe {
            match saved {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
        }

        let entries: Vec<&str> = joined.trim_end_matches('\0').split(';').collect();
        assert!(
            entries.contains(&r"C:\abs\one") && entries.contains(&r"D:\abs\two"),
            "絶対パスのエントリが落ちている: {entries:?}"
        );
        for dropped in [".", "bin", r"\tools", ""] {
            assert!(
                !entries.contains(&dropped),
                "相対エントリ `{dropped}` が残っている: {entries:?}"
            );
        }
        // システムディレクトリを先頭に置く（`PATH` を汚されても System32 の実体に決まる）。
        assert!(
            entries[0].to_ascii_lowercase().ends_with("system32"),
            "先頭がシステムディレクトリでない: {entries:?}"
        );
    }

    /// 実環境で解決でき、しかも**絶対パスの実体**に決まること。
    ///
    /// `cmd.exe` は System32 にあり、どの Windows にも必ずある。
    #[test]
    fn resolve_program_returns_an_absolute_existing_path() {
        let resolved = resolve_program("cmd.exe").expect("cmd.exe は必ず解決できる");
        let path = Path::new(&resolved);
        assert!(path.is_absolute(), "絶対パスでない: {}", path.display());
        assert!(path.is_file(), "実体でない: {}", path.display());
    }

    /// どこにも無い名前は `None`（呼び出し側は「その候補が居ない」として次へ進む）。
    #[test]
    fn resolve_program_reports_missing_programs() {
        assert!(resolve_program("nextfiler-no-such-program.exe").is_none());
    }

    /// 末尾の `\` は倍にして閉じ引用符を守る。`"C:\"` のままでは `CommandLineToArgvW` が
    /// 引用符をエスケープ済みとみなし、起動先へ `C:"` が渡る。
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\dir\"), r#""C:\dir\\""#);
        // 途中の `\` はそのまま。
        assert_eq!(quoted(r"C:\dir\a.txt"), r#""C:\dir\a.txt""#);
        // UNC の先頭 `\\` は閉じ引用符の直前ではないので倍にしない（倍にすると別のパス）。
        assert_eq!(quoted(r"\\server\share\a.txt"), r#""\\server\share\a.txt""#);
    }

    /// 妥当な UTF-16 でないファイル名（未対のサロゲート）も欠落させない。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、起動先には**存在しない
    /// 別のファイル**が渡る（起動はするので、失敗にすら見えない）。
    #[test]
    fn lone_surrogates_survive_quoting_and_conversion() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let path = OsString::from_wide(&raw);

        let mut quoted = Vec::new();
        push_quoted(&mut quoted, &path);
        let mut expected = vec![QUOTE];
        expected.extend_from_slice(&raw);
        expected.push(QUOTE);
        assert_eq!(quoted, expected);
        assert!(!quoted.contains(&0xFFFD), "置換文字が混ざってはいけない");

        let wide = to_wide(&path);
        assert_eq!(wide.last(), Some(&0), "NUL 終端であること");
        assert_eq!(&wide[..wide.len() - 1], raw.as_slice());
    }
}
