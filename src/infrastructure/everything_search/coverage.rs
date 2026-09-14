//! Everything の索引が基底**全体**を覆っているかの判定（#651, PR#2096 のレビュー指摘）。
//!
//! `covers` の「基底配下に 1 件でもあるか」だけでは、基底の**一部**が Everything の除外設定
//! （除外フォルダー・ファイルパターン・隠し/システムの除外・ボリュームの include-only）に
//! 当たっているケースを「索引済み」と誤判定する。索引はその部分を返さず、後段の再照合は
//! **無いものを回収できない**ので、走査と結果が食い違う。IPC 1.4 には「このパスは索引に
//! あるか」を聞く手段が無いため、Everything 自身の設定（`Everything.ini`）を読んで判定する。
//!
//! 倒し方は**保守的**——除外が基底に掛かりうると証明できないときは「覆っていない」とみなし、
//! 走査へ落とす。走査は遅いが基底の外も内も取りこぼさない（Google Drive のサーバーサイド
//! 検索を引き受けなかったのと同じ選び方。`docs/dev/development/search_backends.md`）。
//!
//! # 設定ファイルの場所
//!
//! Everything は実行ファイルの隣の `Everything.ini` に `app_data=1` があれば
//! `%APPDATA%\Everything\Everything.ini` を、無ければ（ポータブル運用）その隣のファイル自身を
//! 設定として使う。IPC 窓のプロセスから実行ファイルの場所を引き、同じ規則で辿る。
//! **設定ファイルが読めなければ「覆っていない」**（既定を仮定して索引を引き受けると、
//! 除外を持つポータブル運用でだけ静かに欠落する）。
//!
//! # 読む鍵（Everything 1.4.1 で実測した綴り）
//!
//! | 鍵 | 意味 | 判定 |
//! | --- | --- | --- |
//! | `exclude_hidden_files_and_folders=1` | 隠し項目を索引しない | 覆っていない（走査は隠し項目も列挙する） |
//! | `exclude_system_files_and_folders=1` | システム項目を索引しない | 同上 |
//! | `exclude_list_enabled=1` かつ `exclude_files` / `include_only_files` が非空 | ファイル名のパターンで除外 | 覆っていない（どの基底にも掛かる） |
//! | `exclude_list_enabled=1` かつ `exclude_folders` の項目が基底と重なる | フォルダーの除外 | 重なる（基底の内側・基底の祖先・ワイルドカード入り）なら覆っていない |
//! | `ntfs_volume_include_onlys` / `refs_volume_include_onlys` に非空の項目 | ボリュームの一部だけ索引 | 覆っていない（どのボリュームの設定かを突き合わせない） |
//!
//! 値の区切りは 2 種類ある（`ntfs_volume_paths="C:","Q:"` の引用カンマ形と、`;` 区切りの
//! 素の形）。どちらも受ける。

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::PWSTR;

/// `Everything.ini` の除外設定のうち、被覆の判定に関わるもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExclusionRules {
    pub list_enabled: bool,
    pub hidden: bool,
    pub system: bool,
    pub files: Vec<String>,
    pub include_only_files: Vec<String>,
    pub folders: Vec<String>,
    /// ボリュームの include-only 一覧に非空の項目があるか。
    pub volume_include_only: bool,
}

impl ExclusionRules {
    /// `Everything.ini` の本文から読む。無い鍵は Everything の既定（除外なし）。
    pub fn parse(ini: &str) -> Self {
        let mut rules = Self::default();
        for line in ini.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim_end_matches('\r');
            match key.trim() {
                "exclude_list_enabled" => rules.list_enabled = value == "1",
                "exclude_hidden_files_and_folders" => rules.hidden = value == "1",
                "exclude_system_files_and_folders" => rules.system = value == "1",
                "exclude_files" => rules.files = split_list(value),
                "include_only_files" => rules.include_only_files = split_list(value),
                "exclude_folders" => rules.folders = split_list(value),
                "ntfs_volume_include_onlys" | "refs_volume_include_onlys" => {
                    rules.volume_include_only |= !split_list(value).is_empty();
                }
                _ => {}
            }
        }
        rules
    }

    /// 基底 `base_prefix`（`C:\base\` の形。[`super::syntax::base_prefix`]）の配下が**すべて**
    /// 索引にあると言えるか。言えなければ理由（ログ用の英文）を返す。
    pub fn covers_fully(&self, base_prefix: &str) -> Result<(), String> {
        if self.hidden {
            return Err("hidden items are excluded from the index".into());
        }
        if self.system {
            return Err("system items are excluded from the index".into());
        }
        if self.volume_include_only {
            return Err("a volume is indexed with an include-only list".into());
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
}

/// `"a","b"` の引用カンマ形と `a;b` の `;` 区切りの両方を項目の列にする。空の項目は捨てる。
fn split_list(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    // 引用カンマ形は `\` が `\\` にエスケープされている（`"\\\\?\\Volume{…}"` を実測）。
    // `;` 区切りの素の形はそのまま（UNC の先頭 `\\` を潰さない）。
    let items: Vec<String> = if value.starts_with('"') {
        value
            .split(',')
            .map(|s| s.trim().trim_matches('"').replace("\\\\", "\\"))
            .collect()
    } else {
        value.split(';').map(str::to_string).collect()
    };
    items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 除外フォルダー `folder` が基底 `base_prefix` と重なるか（基底の内側・基底そのもの・
/// 基底の祖先）。比較は末尾 `\` を揃えて大文字小文字を無視する。
fn overlaps(folder: &str, base_prefix: &str) -> bool {
    let mut folder = folder.replace('/', "\\");
    if !folder.ends_with('\\') {
        folder.push('\\');
    }
    let folder = folder.to_lowercase();
    let base = base_prefix.to_lowercase();
    folder.starts_with(&base) || base.starts_with(&folder)
}

/// IPC 窓 `everything` のプロセスの設定ファイルを読み、基底全体が索引にあるか判定する。
///
/// 設定ファイルの場所を決められない・読めないときも `Err`（モジュールの説明を参照）。
pub fn base_fully_indexed(everything: HWND, base_prefix: &str) -> Result<(), String> {
    let exe = everything_exe_path(everything).ok_or("could not locate Everything.exe")?;
    let ini = settings_file_for(&exe).ok_or("could not locate Everything.ini")?;
    let text = std::fs::read(&ini)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("could not read {}: {e}", ini.display()))?;
    ExclusionRules::parse(&text)
        .covers_fully(base_prefix)
        .map_err(|why| format!("{why} ({})", ini.display()))
}

/// 実行ファイルの隣の `Everything.ini` を見て、設定の実体がどこにあるかを決める。
///
/// `app_data=1` なら `%APPDATA%\Everything\Everything.ini`、それ以外（`app_data=0` か鍵が
/// 無い＝ポータブル）なら隣のファイル自身。隣のファイルが無ければ `%APPDATA%` 側だけを試す。
pub(crate) fn settings_file_for(exe: &Path) -> Option<PathBuf> {
    let beside = exe.parent()?.join("Everything.ini");
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"));
    match std::fs::read_to_string(&beside) {
        Ok(text) => {
            let uses_appdata = ExclusionRules::app_data_flag(&text);
            if uses_appdata {
                appdata.filter(|p| p.is_file())
            } else {
                Some(beside)
            }
        }
        Err(_) => appdata.filter(|p| p.is_file()),
    }
}

impl ExclusionRules {
    /// 実行ファイルの隣の ini にある `app_data=1`（設定は `%APPDATA%` 側）か。
    pub(crate) fn app_data_flag(beside_ini: &str) -> bool {
        beside_ini
            .lines()
            .any(|l| l.trim_end_matches('\r').trim() == "app_data=1")
    }
}

/// IPC 窓を持つプロセスの実行ファイルのパス。
fn everything_exe_path(everything: HWND) -> Option<PathBuf> {
    let mut pid = 0u32;
    // SAFETY: `everything` は直前に見つけた窓。`pid` は有効な書き込み先。
    unsafe { GetWindowThreadProcessId(everything, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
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
    // SAFETY: 直前まで使っていた有効なハンドル。
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}
