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

use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path};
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
/// `drives://` / `wsl://` のような疑似パス（#1073）、`https://` / `sftp://` のようなリモート
/// パス、`shell:` / `::{GUID}` のようなシェルパース名（#1078）は、ローカルに実体が無いため
/// `is_dir` が必ず false になる（判定は [`is_non_physical_arg`]）。しかしこれらは
/// 「親を開いて選択する対象」ではなく「開ける場所」なので `ShowFolders` 側へ入れる。
/// これを怠ると、実ディレクトリと混ぜて渡したときに実ディレクトリまで `ShowItems` に落ちる。
///
/// リモートのディレクトリ判定は通信しないと分からないので、物理パスでない引数は種別を問わず
/// 一律「開ける場所」に寄せる（ファイルを渡された場合の面倒は見ない）。
pub fn classify_paths<F>(paths: Vec<PathBuf>, is_dir: F) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    classify_paths_with(paths, is_dir, LaunchSwitches::default())
}

/// サインイン時の自動起動が付ける起動スイッチ（#2191）。トレイアイコンが出せたなら最初の窓を
/// 隠したまま建て、既存インスタンスがあれば何もせず終える。`Run` 値
/// （[`startup_registration::run_command_line`]）と [`split_switches`] の**単一ソース**——
/// 別々に書くと登録側だけ改名して起動側が「開けない場所」としてタブにする。
///
/// [`startup_registration::run_command_line`]: crate::infrastructure::startup_registration::run_command_line
pub const TRAY_SWITCH: &str = "--tray";

/// argv から剥がした起動スイッチ（#798）。パスではない引数はここへ集める。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaunchSwitches {
    /// `--new-window` / `-n`: 既存ウィンドウのタブではなく新しいウィンドウで開く。
    pub new_window: bool,
    /// [`TRAY_SWITCH`]: トレイ格納状態で静かに起動する（#2191）。
    pub tray: bool,
}

/// argv（実行ファイル名を除く）からスイッチを剥がし、残りを返す。
///
/// **[`normalize_args`] より前に通す**——通さないと `absolutize_arg` が `--new-window` を
/// カレントディレクトリ相対のパス `C:\cwd\--new-window` へ変形し、後段のどの判定にも
/// 掛からないまま「開けない場所」としてタブになる（#1078 の `shell:` と同じ型の事故）。
pub fn split_switches<I>(args: I) -> (LaunchSwitches, Vec<std::ffi::OsString>)
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut switches = LaunchSwitches::default();
    let mut rest = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some("--new-window") | Some("-n") => switches.new_window = true,
            Some(TRAY_SWITCH) => switches.tray = true,
            _ => rest.push(arg),
        }
    }
    (switches, rest)
}

/// [`classify_paths`] のスイッチ付き版。`new_window` が立っていればディレクトリ判定を
/// 待たずに [`IpcCommand::NewWindow`]（パス無しでも `Activate` にはならない——「新しい窓を
/// 開け」と言われて前面化だけで済ませない）。
pub fn classify_paths_with<F>(
    paths: Vec<PathBuf>,
    is_dir: F,
    switches: LaunchSwitches,
) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    if switches.new_window {
        return IpcCommand::NewWindow(paths);
    }
    if paths.is_empty() {
        return IpcCommand::Activate;
    }
    if paths.iter().all(|p| is_dir(p) || is_non_physical_arg(p)) {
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

/// 引用符に食われたパス区切りと**引数の境界**を復元する（#1641）。1 引数が複数へ割れうる。
///
/// `nextfiler.exe "C:\"` のように**末尾がパス区切りのパスを引用符で囲んで**渡されると、
/// `CommandLineToArgvW`（[`std::env::args_os`] の解釈規則）は `\"` を「引用符そのもの」と
/// 読む。[`jump_list::quote_argument`] が末尾の `\` を 2 倍にしているのと同じ規則の、
/// **書き手が自分でないぶん手が出せない側**。
///
/// [`jump_list::quote_argument`]: crate::infrastructure::jump_list
///
/// 壊れるのは末尾の区切りだけではない。**引用が閉じないまま次の引数を巻き込む**ので、
/// 区切りごと 1 引数へ融合する（2026-08-14 に `CommandLineToArgvW` へ直接食わせて実測）:
///
/// | 生のコマンドライン | 実際の argv |
/// | --- | --- |
/// | `"C:\"` | `C:"` |
/// | `"C:\" "D:\data"` | `C:" D:\data`（1 引数） |
/// | `"C:\" "D:\" "E:\x"` | `C:" D:"` と `E:\x` |
/// | `"C:\My Dir\" "D:\x"` | `C:\My Dir" D:\x`（1 引数） |
///
/// したがって「末尾の `"` を戻す」だけでは足りず、**`"` の位置で割り直す**。`"` は
/// 「元は `\` + 引数の区切り」だった跡なので、各断片へ `\` を戻し、続く空白を区切りとして落とす。
///
/// 引数の中の `"` は誤りだと**一意に決まる**——Windows のファイル名は `"` を使えないので、
/// `"` を含む argv 要素は上の変換を経たものしかない。リモートの正規 URL もこの位置に生の `"` を
/// 持たない（パーセントエンコードされる）。`"` を含まない引数は一切触らない。
///
/// **[`absolutize_arg`] より前**に行う必要がある。`C:"` は「ドライブ相対」に見えるため、
/// 先に `GetFullPathNameW` へ渡すとカレントディレクトリ基準で解決され、**まったく別の場所**が
/// 開く（実際、`C:\` を開いたつもりが worktree のディレクトリが開いた）。
fn repair_shell_quoted_paths(path: PathBuf) -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    // `CommandLineToArgvW` が引数の区切りとみなす空白（空白とタブ）。
    const DELIMITERS: [u16; 2] = [b' ' as u16, b'\t' as u16];

    // UTF-16 単位で見るのは、`to_string_lossy` が非 UTF-8 のパスを潰すため（#1563）。
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !units.contains(&QUOTE) {
        return vec![path];
    }

    let pieces: Vec<&[u16]> = units.split(|unit| *unit == QUOTE).collect();
    let last = pieces.len() - 1;
    let mut out = Vec::with_capacity(pieces.len());
    for (index, piece) in pieces.iter().enumerate() {
        // 融合した引数では、`"` の**直後**に元の区切り（空白）が残っている。落としてよいのは
        // そこだけ——**先頭の断片は最初の `"` より前、つまり元のパスそのもの**なので、
        // 先頭の空白はファイル名の一部（Windows は先頭の空白を持つ名前を作れる）。
        // ここを一律に trim すると、`" foo\"` が `foo\` になって別の場所を開く（PR#1642 レビュー）。
        let piece = if index == 0 {
            &piece[..]
        } else {
            let start = piece
                .iter()
                .position(|unit| !DELIMITERS.contains(unit))
                .unwrap_or(piece.len());
            &piece[start..]
        };
        if piece.is_empty() {
            continue;
        }
        let mut restored = piece.to_vec();
        // 最後の断片の後ろには `"` が無い＝区切りを食われていないので、`\` は戻さない。
        if index != last {
            restored.push(BACKSLASH);
        }
        out.push(PathBuf::from(OsString::from_wide(&restored)));
    }
    out
}

/// argv / IPC の引数が「ローカルの物理パスではない」形か。
///
/// スキーム付き（`https://` / `sftp://` / `wsl://` …。判定は [`is_pseudo_root_path`]）と
/// シェルパース名（`shell:` / `::{GUID}`）が該当する。
///
/// **この集合は 3 箇所で一致していなければならない**（PR#1083 レビュー P2）:
///
/// - [`needs_full_qualification`] — 物理パス向けのカレント基準解決を通してはいけないもの。
/// - [`virtual_path_from_arg`] — [`VirtualPath::from_string`] に解決させるもの。
/// - [`classify_paths`] — ローカルの `is_dir()` で判定できず「開ける場所」に寄せるもの。
///
/// ずれると、前処理が引数を物理パスへ変形した結果、後段の判定が空振りする。実際
/// `shell:Desktop` は `is_pseudo_root_path` が false（`://` を含まない）なので
/// `GetFullPathNameW` に渡され、`C:\<cwd>\shell:Desktop` になってから
/// [`virtual_path_from_arg`] へ届いていた。
fn is_non_physical_arg(path: &Path) -> bool {
    is_pseudo_root_path(path)
        || path
            .to_str()
            .is_some_and(VirtualPath::is_shell_parsing_name)
}

/// 引数の前後の空白を落とす。**落とした結果が「ローカルの物理パスではない」形になるときだけ**
/// （#1894）。
///
/// 引用の仕方によっては空白が引数の中へ残る（`app.exe " https://host/x"` を
/// `CommandLineToArgvW` に食わせると `" https://host/x"` がそのまま 1 引数になる——2026-08-29 に
/// 実測）。残ったままだと [`is_pseudo_root_path`] が `" https"` の先頭を英字でないと読んで偽を
/// 返し、URL が [`needs_full_qualification`] を通って `GetFullPathNameW` へ落ちる。結果は
/// `C:\<cwd>\ https:\host\x` という**実在しないローカルパス**で、利用者には「見つかりません」
/// として届く（`shell:Desktop` が同じ穴に落ちていた PR#1083 レビュー P2 と同型）。
///
/// **一律には落とさない。** [`repair_shell_quoted_paths`] が明文で置いている契約——先頭の空白は
/// ファイル名の一部であり、落とすと `" foo\"` が `foo\` になって別の場所が開く（PR#1642
/// レビュー）——を壊すため。落とすかどうかを [`is_non_physical_arg`] で決めると、物理パスは
/// 一切触らないまま URL とシェルパース名だけが救われ、判定の規則も 1 つのまま保てる。
///
/// アドレスバー / 移動先ダイアログ側（`trim_location_input`）が一律に落とすのとは意図的に違う。
/// あちらは人が打つ・貼る文字列を受ける入口で、ここはシェルが渡す引数を受ける入口。
fn trim_non_physical_arg(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    let trimmed = s.trim();
    if trimmed.len() != s.len() && is_non_physical_arg(Path::new(trimmed)) {
        PathBuf::from(trimmed)
    } else {
        path
    }
}

/// [`absolutize_arg`] が `GetFullPathNameW` へ渡すべきパスか。
///
/// [`Path::is_absolute`] は Windows では「プレフィックス + ルートを持つ（＝完全修飾）」の意味なので、
/// `X:foo` / `\foo` はここで `true`（要解決）になる。物理パスでないもの
/// （[`is_non_physical_arg`]）はカレントと連結すると壊れるので素通しする。
pub fn needs_full_qualification(path: &Path) -> bool {
    !path.is_absolute() && !is_non_physical_arg(path)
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

/// argv / IPC で受け取った 1 件のパスを [`VirtualPath`] へ変換する。
///
/// [`IpcCommand`] は搬送形式として [`PathBuf`] を使うが、中身はローカルの物理パスとは限らない。
/// `https://…`（SharePoint / OneDrive / Dropbox）・`gdrive://`・`sftp://`・`search://` などの
/// スキーム付き文字列も同じ口から入って来る。これらを無条件に [`VirtualPath::from_physical`] で
/// 包むと、`LocalFileSystem` の禁止文字チェックが `:` を見て「無効なファイル名です」で弾く
/// （#1078。アドレスバー経路が動くのは、そちらが [`VirtualPath::from_string`] を通るため）。
///
/// 物理パスでないもの（[`is_non_physical_arg`]）だけを `from_string` に解決させ、残りは
/// 物理パスとして包む。ローカルパスをあえて `from_string` に通さないのは、
/// [`Path::to_str`] が `None` になる非 UTF-8 パスを [`Path::to_string_lossy`] で潰さずに
/// [`PathBuf`] のまま運ぶため。Windows のファイル名は `:` を禁止しているので、物理パスが
/// この分岐に迷い込むことはない。
///
/// 物理パス側も `from_physical` で素通しにはできない。`C:\work\src.zip\Report.txt` のような
/// **アーカイブ内部のパス**は `Physical` のままだと `LocalFileSystem` へ落ち、アーカイブ
/// ファイルをディレクトリとして列挙して失敗するため、
/// [`VirtualPath::from_physical_resolving_archives`] でアーカイブ成分を解決する（#1199）。
///
/// 「その成分が実体としてアーカイブファイルか」の判定（`is_archive_file`）は**呼び出し側から
/// 渡す**。物理パスの実在確認とアーカイブ内エントリの種別引きが要り、どちらもここでは持って
/// いない FS 側の知識だから（本番は `Navigator::is_archive_file`）。拡張子だけで決めると、
/// `foo.zip` という名前のディレクトリや ZIP 内の `assets.zip/` ディレクトリを誤認して、
/// **一覧では開ける場所が argv からだけ開けなくなる**。
pub fn virtual_path_from_arg<F>(path: &Path, is_archive_file: F) -> VirtualPath
where
    F: Fn(&VirtualPath) -> bool,
{
    match path.to_str() {
        Some(s) if is_non_physical_arg(path) => VirtualPath::from_string(s),
        _ => VirtualPath::from_physical_resolving_archives(path.to_path_buf(), is_archive_file),
    }
}

/// [`IpcCommand::ShowItems`] 1 件分の「開く場所」と「開いた後に選択する項目名」を決める。
///
/// 親があれば親を開いて対象を選択する。親が無ければ（ドライブ直下・疑似ルート・サービスの
/// ルートなど）パス自体を開く。
///
/// 階層の辿り方は [`virtual_path_from_arg`] の変換結果で分ける:
///
/// - [`VirtualPath::Physical`]（ローカル物理パスと疑似ルート）は [`Path`] ベースで親を取る。
///   [`Path::parent`] は `"drives://"` や `"foo"`（区切りを含まない相対名）に対して **`Some("")`**
///   を返す。これをそのままナビゲーションへ渡すと空パスのタブが開き、タブ名が空文字列になって
///   `DrawTextW` が空スライスで呼ばれ、プロセスごと落ちていた（#1073）。空の親は「親なし」として
///   扱い、パス自体を開く。実体のパスは [`absolutize_arg`] が入口で絶対化するため、ここへ空の親で
///   到達するのは疑似ルートとドライブ直下だけになる（相対ファイルはカレントディレクトリを親として
///   持って来る）。
/// - スキーム付きのバリアントは [`VirtualPath::parent`] / [`VirtualPath::file_name`] という
///   スキームごとの階層規則に委ねる（#1078）。`https://host` のようにパス部を持たない URL を
///   [`Path::parent`] に通すと `https:` へ壊れるため、こちらを `Path` で扱ってはいけない。
///   疑似ルートを同じ経路に流せないのも同じ理由で、`sharepoint-root://` が親 `cloud://` +
///   選択名 `sharepoint-root:` に化ける（上の `Physical` 分岐が受け止める）。
/// - [`VirtualPath::Archive`]（#1199）も同じスキーム付きの枝に入る。アーカイブ内部のパスは
///   `virtual_path_from_arg` が `Archive` へ組み立てるので、`VirtualPath::parent()` が
///   アーカイブ内の親（`internal_path` が空ならアーカイブのルート）を返し、一覧から入って
///   その項目を選択したときと同じ場所・同じ選択状態になる。`Path::parent()` で扱うと
///   アーカイブファイル自身を物理ディレクトリとして開いてしまう（本 Issue の症状）。
/// - [`VirtualPath::Search`] だけは例外で、常にそのまま開く。検索結果は「場所」であって
///   選択対象の項目ではなく、`file_name()` が返すのは検索条件の文字列だから。
pub fn show_items_target<F>(path: &Path, is_archive_file: F) -> (VirtualPath, Option<String>)
where
    F: Fn(&VirtualPath) -> bool,
{
    match virtual_path_from_arg(path, is_archive_file) {
        VirtualPath::Physical(physical) => {
            // `parent()` の借用をここで畳んでおく（親なしの枝で physical を move するため）。
            let parent = physical
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf);
            match parent {
                Some(parent) => {
                    let file_name = physical
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (VirtualPath::from_physical(parent), Some(file_name))
                }
                None => (VirtualPath::from_physical(physical), None),
            }
        }
        // 検索結果は「項目」ではなく「場所」。`parent()` は検索元フォルダー、`file_name()` は
        // 検索条件の文字列（`SearchQuery::to_omnibar_text`）なので、下の枝へ流すと検索元を
        // 開いて検索語という名前の項目を選択しようとしてしまう。
        search @ VirtualPath::Search { .. } => (search, None),
        // スキーム付き。親と名前の両方が取れたときだけ「親を開いて選択」する。
        other => match (other.parent(), other.file_name()) {
            (Some(parent), Some(name)) => (parent, Some(name)),
            _ => (other, None),
        },
    }
}

/// 第 1 インスタンス自身の起動引数から `--new-window` を**最初の 1 枚へ消費する**（#798）。
///
/// `--new-window` は「既存インスタンスに窓を足す」指定で、未起動なら足す先が無い。そのまま
/// 起動時の既定の窓を建ててから [`IpcCommand::NewWindow`] を投函すると、1 回の起動で 2 枚
/// 開く。戻り値は `(最初の窓が開くパス群, 残りのコマンド)`——パス群があれば最初の窓の
/// タブ列に使い、コマンドは `Activate`（何もしない）へ落とす。パス無しの `--new-window` は
/// 既定の窓 1 枚と同じ。他のコマンドはそのまま。
pub fn consume_new_window_for_first_instance(
    command: IpcCommand,
) -> (Option<Vec<PathBuf>>, IpcCommand) {
    match command {
        IpcCommand::NewWindow(paths) if paths.is_empty() => (None, IpcCommand::Activate),
        IpcCommand::NewWindow(paths) => (Some(paths), IpcCommand::Activate),
        other => (None, other),
    }
}

/// 第 2 インスタンスが既存インスタンスへ転送するコマンド。`None` なら何も送らずに終える。
///
/// [`TRAY_SWITCH`] だけ（パス無し）の起動は転送しない（#2191）——サインイン時の自動起動が、
/// 既に動いている（あるいは同時に立ち上がった）インスタンスの窓を前面へ引き出さない。
/// パスを添えた起動は `--tray` が付いていても通常どおり転送する（開けと言われた場所は開く）。
pub fn command_to_forward(command: IpcCommand, switches: LaunchSwitches) -> Option<IpcCommand> {
    match command {
        IpcCommand::Activate if switches.tray => None,
        other => Some(other),
    }
}

/// 第 1 インスタンスの最初の窓を隠したまま建てるか（#2191）。
///
/// `--tray` が付いていても、**トレイアイコンが実際に出ていなければ隠さない**——config の
/// `tray = true` で決めると、サインイン直後に `Shell_NotifyIconW(NIM_ADD)` が失敗したとき
/// 戻す手段の無い窓を作る（#1441 の「格納の可否はアイコンの実在に結ぶ」と同じ規則）。
/// そのときは通常起動へ倒れる。
///
/// `first_window_has_paths` は [`consume_new_window_for_first_instance`] が最初の窓のタブ列へ
/// 消費したパス群の有無。`--tray -n C:\foo` はこの経路で `Activate` に落ちて IPC の前面化を
/// 通らないので、隠すと開けと言われた場所を持った窓が出てこない——開く場所があれば隠さない。
pub fn first_window_starts_hidden(
    switches: LaunchSwitches,
    tray_icon_shown: bool,
    first_window_has_paths: bool,
) -> bool {
    switches.tray && tray_icon_shown && !first_window_has_paths
}

/// 実行ファイル名を除いたコマンドライン引数を [`IpcCommand`] へ分類する（本番用）。
/// 剥がしたスイッチも返す——`--tray` は分類ではなく起動の形（隠すか・転送するか）を変える。
pub fn command_from_args() -> (IpcCommand, LaunchSwitches) {
    let (switches, args) = split_switches(std::env::args_os().skip(1));
    (
        classify_paths_with(
            normalize_args(args),
            |p| {
                arg_is_dir(
                    p,
                    crate::infrastructure::network_path::is_network_path(p),
                    crate::infrastructure::network_reachability::check_path,
                    Path::is_dir,
                )
            },
            switches,
        ),
        switches,
    )
}

/// argv のパスをフォルダーとして扱うか（#1376）。
///
/// 到達不能なネットワークパスには `is_dir()` を呼ばない（約 21 秒ブロックする）。**フォルダー
/// 扱い**にして、後段の非同期列挙が即座に `NetworkUnreachable` で失敗してトーストを出す。
/// 到達可・不明は従来どおり実体に問う。ローカルパスでは到達性を見ない。
fn arg_is_dir(
    path: &Path,
    is_network: bool,
    check: impl FnOnce(&Path) -> crate::infrastructure::network_reachability::Reachability,
    is_dir: impl FnOnce(&Path) -> bool,
) -> bool {
    use crate::infrastructure::network_reachability::Reachability;
    if is_network && check(path) == Reachability::Unreachable {
        return true;
    }
    is_dir(path)
}

/// argv（実行ファイル名を除く）を、[`IpcCommand`] へ載せられるパス列へ正規化する。
///
/// 順序が要件になっている:
///
/// 1. [`repair_shell_quoted_paths`] — 引用符に食われたパス区切りと引数の境界を戻す。
///    **1 引数が複数へ割れうる**ので、後段の 1 対 1 変換より前に置く。
/// 2. [`trim_non_physical_arg`] — URL / シェルパース名に付いた前後の空白を落とす。割り直しの
///    **後**（断片ごとに判定する）、絶対化の**前**（空白が残ったままだと URL が
///    `GetFullPathNameW` へ落ちる）。
/// 3. [`absolutize_arg`] — 完全修飾パスへ揃える（自プロセスで起動する場合も、第 1 インスタンスへ
///    転送する場合も、送り側のこの時点で解決しておく必要がある）。
///
/// argv の入口をこの 1 本に閉じてあるのは、**片方だけ通す経路を作らせない**ため。
pub fn normalize_args<I>(args: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    args.into_iter()
        .map(PathBuf::from)
        .flat_map(repair_shell_quoted_paths)
        .map(trim_non_physical_arg)
        .map(absolutize_arg)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// アーカイブと無関係なケース用の述語（何もアーカイブとみなさない）。#1199 以前の
    /// 挙動をそのまま検証するテストはこれを渡す。
    fn no_archives(_: &VirtualPath) -> bool {
        false
    }

    /// 到達不能なネットワーク引数は `is_dir` に触らずフォルダー扱い。
    #[test]
    fn unreachable_network_arg_is_treated_as_folder() {
        use crate::infrastructure::network_reachability::Reachability as R;
        let p = Path::new(r"\\srv\share\f.txt");
        assert!(arg_is_dir(
            p,
            true,
            |_| R::Unreachable,
            |_| panic!("到達不能なのに is_dir を呼んだ")
        ));
        assert!(!arg_is_dir(p, true, |_| R::Reachable, |_| false));
        assert!(arg_is_dir(p, true, |_| R::Unknown, |_| true));
        assert!(!arg_is_dir(p, true, |_| R::Unknown, |_| false));
        // ローカルでは到達性を見ない。
        assert!(arg_is_dir(
            Path::new(r"C:\x"),
            false,
            |_| panic!("check を呼んだ"),
            |_| true
        ));
    }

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

    /// `--new-window` はパスではない（#798）。`normalize_args` へ流すと `absolutize_arg` が
    /// カレント相対のパスへ変形するので、その前に剥がす。
    #[test]
    fn new_window_switch_is_not_a_path() {
        use std::ffi::OsString;
        let (switches, rest) = split_switches(vec![
            OsString::from("--new-window"),
            OsString::from(r"C:\a"),
        ]);
        assert!(switches.new_window);
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);
        // 短い綴りも同じ。位置はどこでもよい。
        let (switches, rest) = split_switches(vec![OsString::from(r"C:\a"), OsString::from("-n")]);
        assert!(switches.new_window);
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);
        // スイッチが無ければ何も剥がさない。
        let (switches, rest) = split_switches(vec![OsString::from(r"C:\a")]);
        assert_eq!(switches, LaunchSwitches::default());
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);

        // 分類: スイッチが立っていればファイル混在でも `NewWindow`（親を開いて選択しない）。
        let paths = vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\a\f.txt")];
        assert_eq!(
            classify_paths_with(paths.clone(), |_| false, switches_new_window()),
            IpcCommand::NewWindow(paths)
        );
    }

    fn switches_new_window() -> LaunchSwitches {
        LaunchSwitches {
            new_window: true,
            ..LaunchSwitches::default()
        }
    }

    fn switches_tray() -> LaunchSwitches {
        LaunchSwitches {
            tray: true,
            ..LaunchSwitches::default()
        }
    }

    /// `--tray` はパスではない（#2191）。`rest` に残ると `normalize_args` が
    /// `C:\cwd\--tray` へ変形して「開けない場所」のタブになる（`--new-window` と同じ型）。
    #[test]
    fn split_switches_strips_tray() {
        use std::ffi::OsString;
        let (switches, rest) =
            split_switches(vec![OsString::from("--tray"), OsString::from(r"C:")]);
        assert_eq!(switches, switches_tray());
        assert_eq!(rest, vec![OsString::from(r"C:")]);
        // 両方付いていれば両方立つ。
        let (switches, rest) = split_switches(vec![OsString::from("--tray"), OsString::from("-n")]);
        assert!(switches.tray && switches.new_window);
        assert!(rest.is_empty());
        // 定数と剥がす文字列がずれていない（`Run` 値の単一ソース）。
        assert_eq!(TRAY_SWITCH, "--tray");
    }

    /// `--tray` だけの起動は既存インスタンスへ何も送らない（前面化しない）。パスを添えた
    /// 起動とスイッチ無しの `Activate` は従来どおり転送する。
    #[test]
    fn tray_only_launch_is_not_forwarded_to_existing_instance() {
        assert_eq!(
            command_to_forward(IpcCommand::Activate, switches_tray()),
            None
        );
        assert_eq!(
            command_to_forward(IpcCommand::Activate, LaunchSwitches::default()),
            Some(IpcCommand::Activate)
        );
        let show = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\b")]);
        assert_eq!(
            command_to_forward(show.clone(), switches_tray()),
            Some(show)
        );
    }

    /// 隠すのは `--tray` かつ**アイコンが実際に出ている**かつ**開く場所が無い**ときだけ。
    /// 出ていないのに隠すと戻す手段の無い窓になり、スイッチ無しで隠れれば通常起動が見えなくなり、
    /// `--tray -n C:\foo` で隠すと開けと言われた場所を持った窓が出てこない。
    #[test]
    fn first_window_hides_only_when_the_tray_icon_is_shown_and_nothing_to_open() {
        assert!(first_window_starts_hidden(switches_tray(), true, false));
        assert!(!first_window_starts_hidden(switches_tray(), false, false));
        assert!(!first_window_starts_hidden(switches_tray(), true, true));
        assert!(!first_window_starts_hidden(
            LaunchSwitches::default(),
            true,
            false
        ));
        assert!(!first_window_starts_hidden(
            LaunchSwitches::default(),
            false,
            false
        ));
    }

    /// 未起動で `--new-window <paths>` を実行したら、既定の窓＋パスの窓の 2 枚ではなく
    /// **パスの窓 1 枚**で始まる。落ちるのは最初の窓を建てた後で `NewWindow` を投函する
    /// 経路に戻ったとき。
    #[test]
    fn first_instance_consumes_new_window_into_the_first_window() {
        let paths = vec![PathBuf::from(r"C:\a")];
        assert_eq!(
            consume_new_window_for_first_instance(IpcCommand::NewWindow(paths.clone())),
            (Some(paths), IpcCommand::Activate)
        );
        // パス無しは既定の窓 1 枚と同じ（Activate は初回起動では何もしない）。
        assert_eq!(
            consume_new_window_for_first_instance(IpcCommand::NewWindow(vec![])),
            (None, IpcCommand::Activate)
        );
        // 他のコマンドはそのまま通す（既定の窓を建ててからタブとして開く）。
        let show = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\b")]);
        assert_eq!(
            consume_new_window_for_first_instance(show.clone()),
            (None, show)
        );
    }

    /// パス無しの `--new-window` は `Activate`（前面化）ではなく空の `NewWindow`
    /// ——「新しい窓を開け」と言われて前面化だけで済ませない。
    #[test]
    fn new_window_without_paths_is_new_window_empty() {
        assert_eq!(
            classify_paths_with(vec![], |_| false, switches_new_window()),
            IpcCommand::NewWindow(vec![])
        );
        // スイッチ無しの空は従来どおり Activate。
        assert_eq!(
            classify_paths_with(vec![], |_| false, LaunchSwitches::default()),
            IpcCommand::Activate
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
        let (open, name) = show_items_target(Path::new(r"C:\dir\f.txt"), no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\dir")));
        assert_eq!(name.as_deref(), Some("f.txt"));
    }

    /// `Path::parent()` が `Some("")` を返す形。空パスへ遷移せず、パス自体を開く（#1073）。
    #[test]
    fn show_items_target_treats_empty_parent_as_none() {
        for p in ["drives://", "wsl://", "foo"] {
            let (open, name) = show_items_target(Path::new(p), no_archives);
            assert_eq!(
                open,
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should open itself"
            );
            assert_eq!(name, None, "{p} should not select anything");
        }
    }

    /// 疑似ルートのうち `VirtualPath::parent()` が親を返すもの（`sharepoint-root://` →
    /// `cloud://`）も、argv 経路では「開ける場所」として自分自身を開く（#1078）。スキーム付き
    /// バリアントと同じ枝へ流すと、親 `cloud://` を開いて `sharepoint-root:` という壊れた名前を
    /// 選択しようとしてしまう。
    #[test]
    fn show_items_target_pseudo_root_with_section_parent_opens_itself() {
        for p in ["sharepoint-root://", "onedrive-root://", "cloud://"] {
            let (open, name) = show_items_target(Path::new(p), no_archives);
            assert_eq!(
                open,
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should open itself"
            );
            assert_eq!(name, None, "{p} should not select anything");
        }
    }

    /// ドライブ直下は `Path::parent()` が `None`。従来どおりそのまま開く。
    #[test]
    fn show_items_target_drive_root_opens_itself() {
        let (open, name) = show_items_target(Path::new(r"C:\"), no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\")));
        assert_eq!(name, None);
    }

    /// スキーム付きは `VirtualPath` 自身の階層で親を決める（#1078）。SharePoint のアイテムは
    /// ライブラリ配下の親 URL を開き、末尾セグメントをデコードした名前で選択する。
    #[test]
    fn show_items_target_sharepoint_item_opens_parent_and_selects() {
        let (open, name) = show_items_target(
            Path::new(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx",
            ),
            no_archives,
        );
        assert_eq!(
            open,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
                    .to_string(),
            }
        );
        assert_eq!(name.as_deref(), Some("Q1.xlsx"));
    }

    /// SharePoint のライブラリルートは `parent()` が `None`。そのまま開く（選択なし）。
    #[test]
    fn show_items_target_sharepoint_library_root_opens_itself() {
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let (open, name) = show_items_target(Path::new(url), no_archives);
        assert_eq!(
            open,
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
        assert_eq!(name, None);
    }

    /// `search://` は「場所」なので、親（検索元フォルダー）へ降ろさずそのまま開く。`file_name()`
    /// が返すのは検索条件の文字列なので、選択名として使うと検索語という名前の項目を探しに行く。
    #[test]
    fn show_items_target_search_opens_itself() {
        let (open, name) =
            show_items_target(Path::new("search://file:///C:/dir?q=foo"), no_archives);
        assert!(
            matches!(open, VirtualPath::Search { .. }),
            "検索結果は自分自身を開く: {open:?}"
        );
        assert_eq!(name, None);
    }

    /// SFTP も同様に POSIX 階層で親を取る。`Path::parent()` に通すと区切りが `\` へ化けて
    /// 別物になるため、スキーム付きを `Path` で扱ってはいけないことの回帰テスト。
    #[test]
    fn show_items_target_sftp_opens_parent_and_selects() {
        let (open, name) =
            show_items_target(Path::new("sftp://user@host:22/srv/data/f.txt"), no_archives);
        assert_eq!(
            open,
            VirtualPath::Sftp {
                host: "host".to_string(),
                port: 22,
                user: "user".to_string(),
                path: "/srv/data".to_string(),
            }
        );
        assert_eq!(name.as_deref(), Some("f.txt"));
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
            // シェルパース名は `://` を含まないので `is_pseudo_root_path` では拾えない
            // （PR#1083 レビュー P2）。
            "shell:Desktop",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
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

        let (open, name) = show_items_target(&abs, no_archives);
        assert_eq!(open, VirtualPath::from_physical(cwd));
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

    /// argv のシェルパース名（`shell:` / `::{GUID}`）は絶対化してはいけない（PR#1083 レビュー P2）。
    /// `GetFullPathNameW` に渡すとカレントディレクトリ基準の物理パスへ変形され、
    /// [`virtual_path_from_arg`] に届く頃には [`VirtualPath::is_shell_parsing_name`] が false に
    /// なって `Shell` へ解決されなくなる（`absolutize_arg` を通らない IPC 直接指定でしか
    /// シェル分岐が効かない、という不整合になる）。
    #[test]
    fn shell_parsing_name_arg_survives_absolutize() {
        for p in [
            "shell:Desktop",
            "shell:MyComputerFolder",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            let abs = absolutize_arg(PathBuf::from(p));
            assert_eq!(abs, PathBuf::from(p), "{p} は絶対化してはいけない");
            assert!(
                matches!(
                    virtual_path_from_arg(&abs, no_archives),
                    VirtualPath::Shell(_)
                ),
                "{p} は Shell へ解決されるべき: {:?}",
                virtual_path_from_arg(&abs, no_archives)
            );
        }
    }

    /// 生のコマンドラインを**本物の `CommandLineToArgvW`**（`std::env::args_os` の下回り）で
    /// 分割する（実行ファイル名は除く）。
    ///
    /// 分割規則を自分で書き写すと、**壊れ方の理解が間違っていても緑になる**。実際の壊れ方は
    /// 「末尾の `"` が残る」だけではなく「引用が閉じず次の引数を巻き込む」で、後者は写経では
    /// 出てこなかった（PR#1642 のレビュー指摘）。OS に分割させれば、その取り違えごと落ちる。
    fn tokenize_command_line(command_line: &str) -> Vec<std::ffi::OsString> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::UI::Shell::CommandLineToArgvW;

        let wide: Vec<u16> = command_line
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut count = 0i32;
        // SAFETY: `wide` は NUL 終端済み。返る配列は `count` 個の有効な NUL 終端文字列。
        unsafe {
            let argv = CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count);
            assert!(!argv.is_null(), "CommandLineToArgvW が失敗した");
            (1..count as usize)
                .map(|i| {
                    let arg = *argv.add(i);
                    let mut len = 0usize;
                    while *arg.0.add(len) != 0 {
                        len += 1;
                    }
                    OsString::from_wide(std::slice::from_raw_parts(arg.0, len))
                })
                .collect()
        }
    }

    /// [`tokenize_command_line`] の結果を [`normalize_args`]（復元 + 完全修飾）へ通す。
    fn paths_from_command_line(command_line: &str) -> Vec<PathBuf> {
        normalize_args(tokenize_command_line(command_line))
    }

    /// **引用符に食われたパス区切りと引数の境界を戻す**（#1641）。
    ///
    /// 送り手（シェルの verb 登録など）は `%1` を置換するときにエスケープしないので、
    /// 末尾が区切りのパスを引用符で囲むと `\"` が「引用符そのもの」と読まれる。戻さないと
    /// `C:"` は「ドライブ相対」に見え、`GetFullPathNameW` がカレントディレクトリ基準で解決して
    /// **まったく別の場所**を開く（実機で踏んだ症状そのもの）。
    #[test]
    fn quoted_trailing_separators_survive_tokenization() {
        // 1 引数。末尾の区切りだけが食われる。
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\""#),
            vec![PathBuf::from(r"C:\")]
        );
        // **2 引数が 1 つへ融合する**（引用が閉じないまま次を巻き込む）。境界ごと戻す。
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\" "D:\data""#),
            vec![PathBuf::from(r"C:\"), PathBuf::from(r"D:\data")]
        );
        // 融合が連鎖する形。
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\" "D:\" "E:\x""#),
            vec![
                PathBuf::from(r"C:\"),
                PathBuf::from(r"D:\"),
                PathBuf::from(r"E:\x")
            ]
        );
        // 空白を含むパスでも境界を取り違えない（区切りは食われた `"` の直後にある）。
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\My Dir\" "D:\x""#),
            vec![PathBuf::from(r"C:\My Dir\"), PathBuf::from(r"D:\x")]
        );
        // UNC の共有ルート。
        assert_eq!(
            paths_from_command_line(r#"app.exe "\\server\share\""#),
            vec![PathBuf::from(r"\\server\share\")]
        );
    }

    /// 生のコマンドラインを本物の `CommandLineToArgvW` で分割し、**復元だけ**を通した結果を返す。
    ///
    /// [`paths_from_command_line`] と違い [`absolutize_arg`] を通さないので、カレントディレクトリに
    /// 依存せず相対パスのまま照合できる。
    fn repaired_from_command_line(command_line: &str) -> Vec<PathBuf> {
        tokenize_command_line(command_line)
            .into_iter()
            .map(PathBuf::from)
            .flat_map(repair_shell_quoted_paths)
            .collect()
    }

    /// **先頭の断片の空白は落とさない**（PR#1642 レビュー指摘）。
    ///
    /// 区切りの空白が残るのは食われた `"` の**後ろ**の断片だけで、先頭の断片は最初の `"` より前
    /// ——つまり元のパスそのもの。Windows は先頭に空白を持つ名前を作れるので、ここを trim すると
    /// ` foo` が `foo` になり、**別の場所**を開く。
    #[test]
    fn a_leading_space_in_the_first_piece_is_part_of_the_name() {
        assert_eq!(
            repaired_from_command_line("app.exe \" foo\\\""),
            vec![PathBuf::from(" foo\\")]
        );
        // 融合したときも、先頭の断片だけは保たれる（2 つ目以降は区切りを落とす）。
        assert_eq!(
            repaired_from_command_line("app.exe \" foo\\\" \"C:\\x\""),
            vec![PathBuf::from(" foo\\"), PathBuf::from(r"C:\x")]
        );
    }

    /// 壊れていない引数は素通し。**`"` を含まない引数には一切触らない**という契約。
    #[test]
    fn well_formed_arguments_are_untouched() {
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\a" "C:\b""#),
            vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")]
        );
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\My Documents\report.txt""#),
            vec![PathBuf::from(r"C:\My Documents\report.txt")]
        );
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "gdrive://root",
            "shell:Desktop",
        ] {
            assert_eq!(
                repair_shell_quoted_paths(PathBuf::from(p)),
                vec![PathBuf::from(p)],
                "{p}"
            );
        }
    }

    /// 戻したドライブルートが「開ける場所」として扱われること。ここまで繋がって初めて
    /// `nextfiler.exe "C:\"` がドライブルートを開く（戻すだけでは分類の先で落ちうる）。
    #[test]
    fn repaired_drive_root_opens_itself() {
        let repaired = paths_from_command_line(r#"app.exe "C:\""#);
        assert_eq!(
            classify_paths(repaired.clone(), |p| p.as_path() == Path::new(r"C:\")),
            IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\")])
        );
        let (open, name) = show_items_target(&repaired[0], no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\")));
        assert_eq!(name, None);
    }

    /// 完全修飾済みの絶対パス・UNC はそのまま。
    #[test]
    fn absolute_and_unc_are_unchanged() {
        for p in [r"C:\Windows\notepad.exe", r"\\server\share\f.txt"] {
            assert_eq!(absolutize_arg(PathBuf::from(p)), PathBuf::from(p));
        }
    }

    /// **前後に空白の付いた URL / シェルパース名が argv から開ける**こと（#1894）。
    ///
    /// 空白が残ったままだと [`is_pseudo_root_path`] が偽を返し、URL が
    /// [`needs_full_qualification`] を通って `GetFullPathNameW` へ落ちて
    /// `C:\<cwd>\ https:\host\x` という実在しないローカルパスに化ける。**空白が argv に載ること
    /// 自体**を本物の `CommandLineToArgvW` で先に確かめてから測る（引数の整形で落ちる送り手が
    /// あるため、送り手側の実測を argv 側の実測の代用にはしない）。
    #[test]
    fn a_url_padded_with_whitespace_survives_argv() {
        // 到達性。引用符で囲めば先頭の空白は分割を生き残り、1 引数の一部として届く。
        assert_eq!(
            tokenize_command_line("app.exe \" https://www.dropbox.com/login\""),
            vec![std::ffi::OsString::from(" https://www.dropbox.com/login")],
            "先頭の空白が argv に載らないなら、この経路の穴は到達不能ということになる"
        );

        // 落とした結果が URL / 疑似ルート / シェルパース名になるものは落とす。絶対化は通らず、
        // 綴りがそのまま `VirtualPath::from_string` へ届く。
        for (command_line, expected) in [
            (
                "app.exe \" https://www.dropbox.com/login\"",
                "https://www.dropbox.com/login",
            ),
            (
                "app.exe \"https://example.com/docs \"",
                "https://example.com/docs",
            ),
            ("app.exe \" home://\"", "home://"),
            ("app.exe \"\tcloud://\t\"", "cloud://"),
            ("app.exe \" gdrive://root\"", "gdrive://root"),
            ("app.exe \" shell:Desktop\"", "shell:Desktop"),
        ] {
            assert_eq!(
                paths_from_command_line(command_line),
                vec![PathBuf::from(expected)],
                "空白を落として綴りごと届けること: {command_line}"
            );
        }

        // **物理パスには触らない。** 先頭の空白はファイル名の一部という
        // [`repair_shell_quoted_paths`] の契約（PR#1642 レビュー）をここで壊さない。
        for p in [" foo\\", " report.txt", r"C:\dir\ foo", " C:\\dir"] {
            assert_eq!(
                trim_non_physical_arg(PathBuf::from(p)),
                PathBuf::from(p),
                "物理パスの空白は落とさないこと: {p:?}"
            );
        }
    }

    /// スキーム付きの引数が期待どおりのバリアントへ解決されること（#1078）。ここが
    /// `from_physical` 固定だったため、`LocalFileSystem` の禁止文字チェックが `:` を見て
    /// 「無効なファイル名です」で弾いていた。
    #[test]
    fn virtual_path_from_arg_resolves_schemes() {
        /// バリアント名だけを取り出す（フィールドの中身は各スキームの parser 側でテスト済み）。
        fn variant(v: &VirtualPath) -> &'static str {
            match v {
                VirtualPath::Physical(_) => "Physical",
                VirtualPath::Archive { .. } => "Archive",
                VirtualPath::Shell(_) => "Shell",
                VirtualPath::GoogleDrive { .. } => "GoogleDrive",
                VirtualPath::Box { .. } => "Box",
                VirtualPath::PCloud { .. } => "PCloud",
                VirtualPath::SharePoint { .. } => "SharePoint",
                VirtualPath::OneDrive { .. } => "OneDrive",
                VirtualPath::Dropbox { .. } => "Dropbox",
                VirtualPath::Sftp { .. } => "Sftp",
                VirtualPath::Ftp { .. } => "Ftp",
                VirtualPath::WebDav { .. } => "WebDav",
                VirtualPath::S3 { .. } => "S3",
                VirtualPath::Seafile { .. } => "Seafile",
                VirtualPath::Mega { .. } => "Mega",
                VirtualPath::Wpd { .. } => "Wpd",
                VirtualPath::Search { .. } => "Search",
                VirtualPath::TagQuery { .. } => "TagQuery",
            }
        }

        let cases = [
            (
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
                "SharePoint",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/user/Documents",
                "OneDrive",
            ),
            ("https://www.dropbox.com/home/Docs", "Dropbox"),
            ("gdrive://root", "GoogleDrive"),
            ("box://0", "Box"),
            ("pcloud://d0", "PCloud"),
            ("sftp://user@host:22/srv", "Sftp"),
            ("ftp://host/pub", "Ftp"),
            ("ftps://host/pub", "Ftp"),
            ("webdav://host/dav", "WebDav"),
            ("davs://host/dav", "WebDav"),
            ("search://file:///C:/dir?q=foo", "Search"),
            // タグ集約（#1318）。id 付きだけがこのバリアントで、見出し `tag://` は Physical
            // （`virtual_path_from_arg_keeps_physical_paths` が対で押さえている）。
            ("tag://t1", "TagQuery"),
            ("archive://C:/a.zip!/dir", "Archive"),
            ("shell://Desktop", "Shell"),
            ("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "Shell"),
        ];
        for (input, expected) in cases {
            let vpath = virtual_path_from_arg(Path::new(input), no_archives);
            assert_eq!(variant(&vpath), expected, "{input} の解決先: {vpath:?}");
        }
    }

    /// スキームを持たない引数は従来どおり `Physical` のまま。疑似ルートも `from_string` が
    /// `Physical` へ落とすので、ここでの見た目は変わらない（`\` 混じりのローカルパスを
    /// URL として解釈し直したりしないことの確認）。
    #[test]
    fn virtual_path_from_arg_keeps_physical_paths() {
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "C://Windows",
            "drives://",
            "wsl://",
            // タグの**見出し**。id が無いので `TagQuery` にならず、`pinned://` 等と同じ疑似ルート。
            "tag://",
            r"\\wsl.localhost\Ubuntu\home",
        ] {
            assert_eq!(
                virtual_path_from_arg(Path::new(p), no_archives),
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should stay Physical"
            );
        }
    }

    /// リモートパスは `is_dir` が必ず false になるが「開ける場所」として `ShowFolders` へ入る
    /// （#1078。ここが `ShowItems` に落ちると親を開いて選択しようとしてしまう）。
    #[test]
    fn remote_scheme_paths_are_show_folders() {
        for p in [
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            "gdrive://root",
            "sftp://user@host:22/srv",
            "davs://host/dav",
        ] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );
        }
    }

    /// シェルパース名も「開ける場所」（PR#1083 レビュー P2）。実ディレクトリと混ぜたときに
    /// 実ディレクトリまで `ShowItems` へ落とさないことまで確認する。
    #[test]
    fn shell_parsing_name_args_are_show_folders() {
        for p in ["shell:Desktop", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );

            let dir = PathBuf::from(r"C:\dir");
            let mixed = vec![dir.clone(), PathBuf::from(p)];
            assert_eq!(
                classify_paths(mixed.clone(), move |q| *q == dir),
                IpcCommand::ShowFolders(mixed),
                "{p} と実ディレクトリの混在で ShowItems に落ちてはいけない"
            );
        }
    }

    // ─── アーカイブ内部のパス（#1199） ──────────────────────────────────────────
    // 分割規則そのものは `VirtualPath::from_physical_resolving_archives` のテスト（domain、
    // 述語注入で純粋）で、実体判定は `FileSystemRouter::is_archive_file` のテスト（application）
    // で見る。ここで確かめるのは**この層の配線**——変換が述語をそのまま流し、`show_items_target`
    // が一覧から入ったときと同じ場所・同じ選択状態を返すこと。

    /// 本番の述語（ルーター経由）の代わりに、物理パスだけを実体で判定する述語。
    /// この層のテストは 1 段のアーカイブしか作らないので、これで本番と同じ分岐を通る。
    fn physical_archive_probe(vpath: &VirtualPath) -> bool {
        matches!(vpath, VirtualPath::Physical(p) if p.is_file())
    }

    /// アーカイブ内部のパスは `Archive` へ解決される。ここが `Physical` のままだと
    /// `LocalFileSystem` がアーカイブをディレクトリとして列挙し `ERROR_DIRECTORY_INVALID`。
    #[test]
    fn virtual_path_from_arg_resolves_archive_internal_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("src.zip");
        std::fs::write(&archive, b"").expect("create archive file");

        assert_eq!(
            virtual_path_from_arg(&archive.join("Report.txt"), physical_archive_probe),
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::from_physical(archive)),
                internal_path: PathBuf::from("Report.txt"),
            }
        );
    }

    /// `ShowItems` の解決先が、一覧から Enter で入った場合（`VirtualPath::enter_archive`）と
    /// **同じ場所**になること。選択名はアーカイブ内のエントリ名。
    #[test]
    fn show_items_target_opens_archive_root_and_selects_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("src.zip");
        std::fs::write(&archive, b"").expect("create archive file");

        let (open, name) = show_items_target(&archive.join("Report.txt"), physical_archive_probe);
        assert_eq!(
            open,
            VirtualPath::enter_archive(
                &VirtualPath::from_physical(dir.path().to_path_buf()),
                archive,
            ),
            "一覧から入ったときと同じアーカイブルートを開くべき"
        );
        assert_eq!(name.as_deref(), Some("Report.txt"));
    }

    /// **アーカイブと同じ拡張子を持つディレクトリは従来どおり物理ディレクトリ**。拡張子だけで
    /// 判定すると、今まで開けていた `foo.zip\bar.txt` が開けなくなる。
    #[test]
    fn archive_like_directory_stays_physical() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bundle = dir.path().join("bundle.zip");
        std::fs::create_dir(&bundle).expect("create directory named like an archive");
        let file = bundle.join("Report.txt");

        assert_eq!(
            virtual_path_from_arg(&file, physical_archive_probe),
            VirtualPath::from_physical(file.clone())
        );
        let (open, name) = show_items_target(&file, physical_archive_probe);
        assert_eq!(open, VirtualPath::from_physical(bundle));
        assert_eq!(name.as_deref(), Some("Report.txt"));
    }

    /// 分類は従来どおり。アーカイブ内部のパスはローカルに実体が無く `is_dir()` が false に
    /// なるので `ShowItems`（親を開いて選択）へ入る——これはアーカイブ内のファイルでも
    /// ディレクトリでも正しい振る舞いなので、[`is_non_physical_arg`] 側へ寄せる必要はない。
    #[test]
    fn archive_internal_path_is_show_items() {
        let paths = vec![PathBuf::from(r"C:\work\src.zip\Report.txt")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }
}
