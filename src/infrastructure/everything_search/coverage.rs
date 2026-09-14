//! Everything の索引が基底**全体**を覆っているかの判定（#651, PR#2096 のレビュー指摘）。
//!
//! `covers` の「基底配下に 1 件でもあるか」だけでは、基底の**一部**しか索引に無いケースを
//! 「索引済み」と誤判定する。索引はその部分を返さず、後段の再照合は**無いものを回収できない**
//! ので、走査と結果が食い違う。欠落は 2 方向から起きる:
//!
//! - **索引の範囲**（何を索引に入れるか）: NTFS/ReFS ボリュームの一覧（ボリュームごとに
//!   「含める」「ルート」「include-only」）と、フォルダー索引（`folders`）。基底を丸ごと含む
//!   ルートが 1 つも無ければ、基底の一部（例: `D:\share\public` だけが索引にあるときの
//!   `D:\share`）は覆われていない。
//! - **除外**（範囲の中から何を落とすか）: 除外フォルダー・ファイルパターン・隠し/システム。
//!
//! IPC 1.4 には「このパスは索引にあるか」を聞く手段が無いため、Everything 自身の設定
//! （`Everything.ini`）を読んで両方を確かめる。倒し方は**保守的**——証明できないときは
//! 「覆っていない」とみなして走査へ落とす。走査は遅いが取りこぼさない（Google Drive の
//! サーバーサイド検索を引き受けなかったのと同じ選び方。`docs/dev/development/search_backends.md`）。
//!
//! # 設定ファイルの場所
//!
//! 1. コマンドラインに `-config <ini>` があればそれ（公式仕様。実行ファイル相対も受ける）。
//!    コマンドラインは IPC 窓のプロセスの PEB から読む。**読めなければ「覆っていない」**——
//!    既定の場所を仮定すると、`-config` で除外を持つ設定を渡している運用でだけ静かに欠落する。
//! 2. 実行ファイルの隣の `Everything.ini` に `app_data=1` があれば
//!    `%APPDATA%\Everything\Everything.ini`、無ければ（ポータブル運用）その隣のファイル自身。
//!
//! # 読む鍵（Everything 1.4.1 で実測した綴り）
//!
//! | 鍵 | 意味 | 判定 |
//! | --- | --- | --- |
//! | `ntfs_volume_paths` / `_roots` / `_includes` / `_include_onlys`（`refs_` も同じ） | ボリュームごとの索引範囲（並列の一覧） | `includes=1` かつ include-only が空で、`path\root\` が基底の先頭に一致するものがあれば範囲内 |
//! | `folders` | フォルダー索引の一覧 | 項目が基底の先頭に一致すれば範囲内 |
//! | `exclude_hidden_files_and_folders=1` / `exclude_system_files_and_folders=1` | 隠し/システムを索引しない | 覆っていない（走査は隠し項目も列挙する） |
//! | `exclude_list_enabled=1` かつ `exclude_files` / `include_only_files` が非空 | ファイル名のパターン | 覆っていない（どの基底にも掛かる） |
//! | `exclude_list_enabled=1` かつ `exclude_folders` の項目が基底と重なる | フォルダーの除外 | 重なる（基底の内側・祖先・ワイルドカード入り）なら覆っていない |
//!
//! 一覧の書き方は 2 種類ある（`ntfs_volume_paths="C:","Q:"` の引用カンマ形と、
//! `ntfs_volume_includes=1,1` の素のカンマ形。`exclude_folders` は `;` 区切り）。

use std::path::{Path, PathBuf};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::{
    OpenProcess, PEB, PROCESS_BASIC_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, QueryFullProcessImageNameW,
    RTL_USER_PROCESS_PARAMETERS,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::PWSTR;

/// `Everything.ini` のうち、被覆の判定に関わる設定。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSettings {
    /// 索引に入れるルート（`X:\` / `X:\root\` / フォルダー索引の項目。いずれも末尾 `\`）。
    /// 「含めない」ボリュームと include-only を持つボリュームは載せない（後者は一部しか
    /// 索引に無いので、保守的に範囲外とみなす）。
    pub roots: Vec<String>,
    pub list_enabled: bool,
    pub hidden: bool,
    pub system: bool,
    pub files: Vec<String>,
    pub include_only_files: Vec<String>,
    pub folders: Vec<String>,
}

impl IndexSettings {
    /// `Everything.ini` の本文から読む。無い鍵は Everything の既定。
    pub fn parse(ini: &str) -> Self {
        let mut s = Self::default();
        let mut volumes: Vec<VolumeLists> = vec![VolumeLists::default(), VolumeLists::default()];
        for line in ini.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim_end_matches('\r');
            let key = key.trim();
            // `ntfs_volume_*` / `refs_volume_*` はファイルシステムごとに同じ形の並列の一覧。
            let volume = match key.split_once('_') {
                Some(("ntfs", rest)) => Some((0usize, rest)),
                Some(("refs", rest)) => Some((1usize, rest)),
                _ => None,
            };
            if let Some((kind, suffix)) = volume {
                match suffix {
                    "volume_paths" => volumes[kind].paths = split_list(value),
                    "volume_roots" => volumes[kind].roots = split_list(value),
                    "volume_includes" => volumes[kind].includes = split_list(value),
                    "volume_include_onlys" => volumes[kind].include_onlys = split_list(value),
                    _ => {}
                }
                continue;
            }
            match key {
                "exclude_list_enabled" => s.list_enabled = value == "1",
                "exclude_hidden_files_and_folders" => s.hidden = value == "1",
                "exclude_system_files_and_folders" => s.system = value == "1",
                "exclude_files" => s.files = non_empty(split_list(value)),
                "include_only_files" => s.include_only_files = non_empty(split_list(value)),
                "exclude_folders" => s.folders = non_empty(split_list(value)),
                "folders" => s.roots.extend(
                    non_empty(split_list(value))
                        .iter()
                        .map(|f| with_trailing_sep(f)),
                ),
                _ => {}
            }
        }
        for lists in volumes {
            s.roots.extend(lists.indexed_roots());
        }
        s
    }

    /// 基底 `base_prefix`（`C:\base\` の形。[`super::syntax::base_prefix`]）の配下が**すべて**
    /// 索引にあると言えるか。言えなければ理由（ログ用の英文）を返す。
    pub fn covers_fully(&self, base_prefix: &str) -> Result<(), String> {
        let base = base_prefix.to_lowercase();
        if !self
            .roots
            .iter()
            .any(|root| base.starts_with(&root.to_lowercase()))
        {
            return Err("no indexed volume or folder contains the whole base".into());
        }
        if self.hidden {
            return Err("hidden items are excluded from the index".into());
        }
        if self.system {
            return Err("system items are excluded from the index".into());
        }
        if !self.list_enabled {
            return Ok(());
        }
        if !self.files.is_empty() {
            return Err("file name patterns are excluded".into());
        }
        if !self.include_only_files.is_empty() {
            return Err("only some file name patterns are indexed".into());
        }
        for folder in &self.folders {
            if folder.contains(['*', '?']) {
                return Err(format!(
                    "an excluded folder pattern may match below the base: {folder}"
                ));
            }
            if overlaps(folder, base_prefix) {
                return Err(format!("an excluded folder overlaps the base: {folder}"));
            }
        }
        Ok(())
    }

    /// 実行ファイルの隣の ini にある `app_data=1`（設定は `%APPDATA%` 側）か。
    pub(crate) fn app_data_flag(beside_ini: &str) -> bool {
        beside_ini
            .lines()
            .any(|l| l.trim_end_matches('\r').trim() == "app_data=1")
    }
}

/// ボリュームごとの並列の一覧（`ntfs_volume_*` / `refs_volume_*`）。
#[derive(Debug, Default)]
struct VolumeLists {
    paths: Vec<String>,
    roots: Vec<String>,
    includes: Vec<String>,
    include_onlys: Vec<String>,
}

impl VolumeLists {
    /// 索引に含めているボリュームのルート（`C:\` / `Q:\home\x\`）。`includes` が `1` でない、
    /// または include-only を持つボリュームは範囲外として落とす。
    fn indexed_roots(&self) -> Vec<String> {
        self.paths
            .iter()
            .enumerate()
            .filter(|(i, _)| self.includes.get(*i).is_some_and(|v| v == "1"))
            .filter(|(i, _)| self.include_onlys.get(*i).is_none_or(|v| v.is_empty()))
            .map(|(i, path)| {
                let root = self.roots.get(i).map(String::as_str).unwrap_or("");
                let mut full = with_trailing_sep(path);
                if !root.is_empty() {
                    full.push_str(&with_trailing_sep(root));
                }
                full
            })
            .collect()
    }
}

/// 位置に意味の無い一覧から空の項目を落とす（引用カンマ形は空を位置として残すため）。
fn non_empty(items: Vec<String>) -> Vec<String> {
    items.into_iter().filter(|s| !s.is_empty()).collect()
}

fn with_trailing_sep(path: &str) -> String {
    let mut p = path.replace('/', "\\");
    if !p.ends_with('\\') {
        p.push('\\');
    }
    p
}

/// `"a","b"` の引用カンマ形・`1,1` の素のカンマ形・`a;b` の `;` 区切りを項目の列にする。
/// 空の項目は**位置を保って**残す（並列の一覧で index がずれないため）。`;` 区切りは
/// 空を捨てる（除外フォルダーの一覧に位置の意味は無い）。
fn split_list(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    if value.starts_with('"') {
        split_quoted_list(value)
    } else if value.contains(',') && !value.contains(';') {
        value.split(',').map(|s| s.trim().to_string()).collect()
    } else {
        // `;` 区切り。名前に `;` を含むフォルダーは表せないが、それは Everything 自身の
        // 読み方と同じ（同じ切り方をすれば、Everything が除外している範囲と一致する）。
        value
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// 引用カンマ形（`"a","b"`）。**引用の中の `,` は区切りではない**（Windows のフォルダー名には
/// `,` を置けるので、`"C:\foo,bar"` を `C:\foo` と `bar` に割ると除外の重なりを見落とす。
/// PR#2096 のレビュー指摘）。引用の中では `\` が次の 1 文字をエスケープする
/// （`"\\?\Volume{…}"` を実測。`\"` も同じ規則で読む）。引用されていない断片は
/// そのまま 1 項目にする。
fn split_quoted_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut chars = value.chars().peekable();
    loop {
        // 区切りと空白を読み飛ばす。
        while matches!(chars.peek(), Some(c) if *c == ',' || c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else {
            break;
        };
        let mut item = String::new();
        if first == '"' {
            chars.next();
            loop {
                match chars.next() {
                    None | Some('"') => break,
                    Some('\\') => {
                        if let Some(escaped) = chars.next() {
                            item.push(escaped);
                        }
                    }
                    Some(c) => item.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                item.push(c);
                chars.next();
            }
            item = item.trim().to_string();
        }
        items.push(item);
    }
    items
}

/// 除外フォルダー `folder` が基底 `base_prefix` と重なるか（基底の内側・基底そのもの・
/// 基底の祖先）。比較は末尾 `\` を揃えて大文字小文字を無視する。
fn overlaps(folder: &str, base_prefix: &str) -> bool {
    let folder = with_trailing_sep(folder).to_lowercase();
    let base = base_prefix.to_lowercase();
    folder.starts_with(&base) || base.starts_with(&folder)
}

/// IPC 窓 `everything` のプロセスの設定ファイルを読み、基底全体が索引にあるか判定する。
///
/// 設定ファイルの場所を決められない・読めないときも `Err`（モジュールの説明を参照）。
pub fn base_fully_indexed(everything: HWND, base_prefix: &str) -> Result<(), String> {
    let mut pid = 0u32;
    // SAFETY: `everything` は直前に見つけた窓。`pid` は有効な書き込み先。
    unsafe { GetWindowThreadProcessId(everything, Some(&mut pid)) };
    if pid == 0 {
        return Err("could not identify the Everything process".into());
    }
    let exe = process_image_path(pid).ok_or("could not locate Everything.exe")?;
    let command_line =
        process_command_line(pid).ok_or("could not read the Everything command line")?;
    let ini = settings_file_for(&exe, &command_line).ok_or("could not locate Everything.ini")?;
    let text = std::fs::read(&ini)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("could not read {}: {e}", ini.display()))?;
    IndexSettings::parse(&text)
        .covers_fully(base_prefix)
        .map_err(|why| format!("{why} ({})", ini.display()))
}

/// 設定の実体がどこにあるかを決める。
///
/// コマンドラインの `-config <ini>` が最優先（相対なら実行ファイルのフォルダー基準）。無ければ
/// 実行ファイルの隣の `Everything.ini` を見て、`app_data=1` なら `%APPDATA%\Everything\Everything.ini`、
/// それ以外（`app_data=0` か鍵が無い＝ポータブル）なら隣のファイル自身。隣のファイルが無ければ
/// `%APPDATA%` 側だけを試す。
pub(crate) fn settings_file_for(exe: &Path, command_line: &str) -> Option<PathBuf> {
    let exe_dir = exe.parent()?;
    if let Some(custom) = config_override(command_line) {
        let custom = if custom.is_absolute() {
            custom
        } else {
            exe_dir.join(custom)
        };
        return Some(custom);
    }
    let beside = exe_dir.join("Everything.ini");
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"));
    match std::fs::read_to_string(&beside) {
        Ok(text) if IndexSettings::app_data_flag(&text) => appdata.filter(|p| p.is_file()),
        Ok(_) => Some(beside),
        Err(_) => appdata.filter(|p| p.is_file()),
    }
}

/// コマンドラインの `-config <ini>` / `/config <ini>`（大文字小文字を区別しない。値は引用符付きでもよい）。
pub(crate) fn config_override(command_line: &str) -> Option<PathBuf> {
    let args = split_command_line(command_line);
    // スイッチは `-` でも `/` でも始められる（公式のコマンドライン仕様）。
    let is_config = |a: &String| {
        a.strip_prefix(['-', '/'])
            .is_some_and(|name| name.eq_ignore_ascii_case("config"))
    };
    let at = args.iter().position(is_config)?;
    args.get(at + 1)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Windows のコマンドライン分割（`"…"` で空白を含む引数を囲む形）。エスケープ（`\"`）は
/// パスに現れないので扱わない。
fn split_command_line(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_token = false;
    for c in command_line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has_token = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// プロセスの実行ファイルのパス。
fn process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: 失敗は `Result`。成功したハンドルはこの関数の中で閉じる。
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` は有効。`buf` は `len` 文字ぶんの書き込み先で、`len` は実長で更新される。
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    close(handle);
    result.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

/// プロセスのコマンドライン。PEB → `RTL_USER_PROCESS_PARAMETERS.CommandLine` を読む。
///
/// 同じビット幅（x64 同士）を前提にしている。読めない（権限・保護プロセス・別ビット幅）ときは
/// `None` で、呼び出し元は「覆っていない」へ倒す。
pub(crate) fn process_command_line(pid: u32) -> Option<String> {
    // SAFETY: 失敗は `Result`。成功したハンドルはこの関数の中で閉じる。
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
    }
    .ok()?;
    let result = read_command_line(handle);
    close(handle);
    result
}

fn read_command_line(handle: HANDLE) -> Option<String> {
    let mut info = PROCESS_BASIC_INFORMATION::default();
    let mut returned = 0u32;
    // SAFETY: `info` は `PROCESS_BASIC_INFORMATION` ぶんの有効な書き込み先。
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut returned,
        )
    };
    if status.is_err() || info.PebBaseAddress.is_null() {
        return None;
    }
    let mut peb = PEB::default();
    // SAFETY: `peb` は `PEB` ぶんの有効な書き込み先。読み取り元は相手プロセスの PEB。
    unsafe {
        ReadProcessMemory(
            handle,
            info.PebBaseAddress as *const _,
            &mut peb as *mut _ as *mut _,
            std::mem::size_of::<PEB>(),
            None,
        )
    }
    .ok()?;
    if peb.ProcessParameters.is_null() {
        return None;
    }
    let mut params = RTL_USER_PROCESS_PARAMETERS::default();
    // SAFETY: `params` は構造体ぶんの有効な書き込み先。
    unsafe {
        ReadProcessMemory(
            handle,
            peb.ProcessParameters as *const _,
            &mut params as *mut _ as *mut _,
            std::mem::size_of::<RTL_USER_PROCESS_PARAMETERS>(),
            None,
        )
    }
    .ok()?;
    let len = params.CommandLine.Length as usize / 2;
    if params.CommandLine.Buffer.is_null() {
        return None;
    }
    let mut units = vec![0u16; len];
    // SAFETY: `units` は `len` 文字ぶんの有効な書き込み先。読み取り元は相手の文字列バッファ。
    unsafe {
        ReadProcessMemory(
            handle,
            params.CommandLine.Buffer.0 as *const _,
            units.as_mut_ptr() as *mut _,
            len * 2,
            None,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&units))
}

fn close(handle: HANDLE) {
    // SAFETY: 自分が開いた有効なハンドル。
    unsafe {
        let _ = CloseHandle(handle);
    }
}
