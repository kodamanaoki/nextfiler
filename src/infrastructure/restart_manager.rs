//! 削除・上書き失敗時に「誰がファイルを掴んでいるか」を Restart Manager へ問い合わせる（#1348）。
//!
//! Restart Manager はファイル**単位**でしか答えない。フォルダーを渡しても「このフォルダーを
//! カレントディレクトリにしているプロセス」までは取れない（RM 自身がそれを持たないため）。
//! ここで扱うのは常に個々のファイルパスで、呼び出し側（ジョブ層）がどのパスを照会するかを
//! 選ぶ。問い合わせに失敗しても常に空の一覧を返す——利用者への文言はこの一覧が空なら
//! 「使用中の可能性があります」のような従来どおりの一般的な文言へ戻るだけで、機能が壊れる
//! わけではないため、ここでエラーを外へ伝播させる必要がない。

use crate::domain::file_system::LockHolder;
use crate::infrastructure::network_path::is_network_path;
use crate::infrastructure::win32_path;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION,
};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};
use windows::core::PCWSTR;

/// 1 回の `RmGetList` 呼び出しで、必要サイズが変わり続けた場合に諦めるまでの再試行回数。
///
/// 通常は「0 件で問い合わせて必要数を取得 → その数だけ確保して取得」の 2 回で終わる。
/// 3 回目以降も `ERROR_MORE_DATA` が続くのは、他プロセスがその瞬間に RM セッションへ
/// 登録し続けているような異常系でしかなく、ここで無限に粘る理由がない。
const MAX_RM_GET_LIST_ATTEMPTS: usize = 3;

/// `path` を掴んでいるプロセスの一覧。問い合わせられない・失敗した場合は空。
///
/// # なぜネットワークパスを照会しないか
///
/// Restart Manager はローカルの実行中プロセスを列挙する仕組みで、ネットワーク共有側で
/// 誰がファイルを開いているかまでは答えない（サーバー側の話であってこのマシンの RM の
/// 管轄外）。それにも関わらず `RmRegisterResources` へ渡すと、共有への到達性次第では
/// 応答待ちでブロックし得る——`Path::exists()` が SMB で数十秒止まるのと同じ地雷
/// （`project_ui_thread_stall.md`）を Restart Manager 経由で踏み直すことになる。
/// [`is_lookup_target`] で先に弾き、**存在確認 I/O は一切行わない**。
pub fn locking_processes(path: &Path) -> Vec<LockHolder> {
    if !is_lookup_target(path) {
        return Vec::new();
    }
    match locking_processes_uncached(path) {
        Ok(holders) => holders,
        Err(reason) => {
            log::debug!("Restart Manager への問い合わせに失敗（{path:?}）: {reason}");
            Vec::new()
        }
    }
}

fn locking_processes_uncached(path: &Path) -> Result<Vec<LockHolder>, String> {
    let session = RmSession::start()?;
    session.register(path)?;
    let infos = session.get_list()?;

    let mut seen = std::collections::HashSet::new();
    let mut holders = Vec::new();
    for info in infos {
        let pid = info.Process.dwProcessId;
        if !seen.insert(pid) {
            continue;
        }
        let name = app_name_of(&info);
        holders.push(LockHolder { pid, name });
    }
    Ok(holders)
}

/// `RM_PROCESS_INFO.strAppName` を NUL 終端までの `String` にする。
fn app_name_of(info: &RM_PROCESS_INFO) -> String {
    let nul_at = info
        .strAppName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.strAppName.len());
    String::from_utf16_lossy(&info.strAppName[..nul_at])
}

/// `RmStartSession` 〜 `RmEndSession` を必ず対で呼ぶための RAII ガード。
///
/// セッションを開いたまま早期リターンすると RM 側にセッションが残り続ける。呼び出しの
/// 経路がどこで失敗して戻っても `Drop` が `RmEndSession` を呼ぶ形にして、後始末を
/// 呼び出し側の分岐と無関係にしておく。
struct RmSession {
    handle: u32,
}

impl RmSession {
    fn start() -> Result<Self, String> {
        let mut handle: u32 = 0;
        // セッションキーの受け皿。`CCH_RM_SESSION_KEY` は終端 NUL を含まない文字数なので
        // `+1` する（`RmStartSession` のドキュメント上の規約）。
        let mut session_key = vec![0u16; (CCH_RM_SESSION_KEY + 1) as usize];
        // SAFETY: `session_key` は `RmStartSession` が書き込む先で、要求どおりの長さを
        //         確保している。
        let result = unsafe {
            RmStartSession(
                &mut handle,
                None,
                windows::core::PWSTR(session_key.as_mut_ptr()),
            )
        };
        if result.is_err() {
            return Err(format!("RmStartSession: {result:?}"));
        }
        Ok(Self { handle })
    }

    fn register(&self, path: &Path) -> Result<(), String> {
        // 異常名（末尾ピリオド / スペース）は通常形式のまま渡すと RM 内部の名前解決で
        // 隣の `dot` へ丸められ、保持者ゼロで返る（M3 の実測）。項目そのものを指す入口を通す。
        let wide = win32_path::existing_item_wide(path);
        let filenames = [PCWSTR(wide.as_ptr())];
        // SAFETY: `filenames` は 1 件、要素は NUL 終端の生存中バッファを指す。
        let result = unsafe { RmRegisterResources(self.handle, Some(&filenames), None, None) };
        if result.is_err() {
            return Err(format!("RmRegisterResources: {result:?}"));
        }
        Ok(())
    }

    fn get_list(&self) -> Result<Vec<RM_PROCESS_INFO>, String> {
        // まず 0 件で呼び、必要件数（`needed`）を取得する。
        let mut needed: u32 = 0;
        let mut fetched: u32 = 0;
        let mut reboot_reasons: u32 = 0;
        // SAFETY: `rgaffectedapps` は渡さない（`None`）ので `pnprocinfo` は 0 のまま渡す。
        let mut result = unsafe {
            RmGetList(
                self.handle,
                &mut needed,
                &mut fetched,
                None,
                &mut reboot_reasons,
            )
        };

        let mut attempts = 1;
        let mut buf: Vec<RM_PROCESS_INFO> = Vec::new();
        while result == ERROR_MORE_DATA && attempts < MAX_RM_GET_LIST_ATTEMPTS {
            buf = vec![RM_PROCESS_INFO::default(); needed as usize];
            fetched = needed;
            // SAFETY: `buf` はちょうど `fetched`（= 直前に得た `needed`）件ぶん確保済み。
            result = unsafe {
                RmGetList(
                    self.handle,
                    &mut needed,
                    &mut fetched,
                    Some(buf.as_mut_ptr()),
                    &mut reboot_reasons,
                )
            };
            attempts += 1;
        }

        if result.is_err() {
            return Err(format!("RmGetList: {result:?}"));
        }
        buf.truncate(fetched as usize);
        Ok(buf)
    }
}

impl Drop for RmSession {
    fn drop(&mut self) {
        // SAFETY: `self.handle` は `RmStartSession` が返したハンドルで、二重に閉じない
        //         （このガードは 1 セッションにつき 1 個しか作らない）。
        unsafe {
            let _ = RmEndSession(self.handle);
        }
    }
}

/// `path` を Restart Manager へ照会してよいか。
///
/// UNC（`\\server\share\...` や拡張表記 `\\?\UNC\...`）とマップ済みネットワークドライブは
/// 除外する。理由は [`locking_processes`] のドキュメントを参照。判定はネットワークパス
/// 判定（[`is_network_path`]）にそのまま委譲する——UNC は文字列の形だけ、ドライブレターは
/// `GetDriveTypeW`（マウント情報のみ、実測 0.02ms）で決まり、どちらも `path` の**存在は
/// 確認しない**。
pub fn is_lookup_target(path: &Path) -> bool {
    !is_network_path(path)
}

/// 削除・上書きが失敗した `(パス, Win32/HRESULT コード)` の一覧から、「使用中」を意味する
/// コードのものだけ Restart Manager へ照会し、`(パス, ロック保持者一覧)` を返す。
///
/// 空の結果（照会したが誰も掴んでいなかった）は落とす——利用者に伝えられる情報が無い
/// パスをそのまま一覧へ載せても、原因欄が空白のまま行だけ増えるため。
pub fn holders_for_failures(failures: &[(PathBuf, u32)]) -> Vec<(PathBuf, Vec<LockHolder>)> {
    /// 一括削除・上書きは数千件に及び得るが、Restart Manager への照会はプロセス列挙を
    /// 伴う相応に重い呼び出し。利用者へ見せられるのは一言に収まる数件（表示側は
    /// さらに [`crate::domain::file_system::format_lock_holders`] で畳む）なので、
    /// 先頭からこの件数だけ照会すれば十分。
    const MAX_QUERIES: usize = 10;

    let mut seen_paths = std::collections::HashSet::new();
    let mut results = Vec::new();
    for (path, code) in failures {
        if seen_paths.len() >= MAX_QUERIES {
            break;
        }
        if !is_in_use_code(*code) {
            continue;
        }
        if !seen_paths.insert(path.clone()) {
            continue;
        }
        let holders = locking_processes(path);
        if holders.is_empty() {
            continue;
        }
        results.push((path.clone(), holders));
    }
    results
}

/// 削除・上書き失敗のコードが「他プロセスが使用中」を意味するか。
///
/// Win32 の生コード（32 / 33 / 5）と、それを `HRESULT_FROM_WIN32` で包んだ形
/// （`0x8007_0020` / `0x8007_0021` / `0x8007_0005`）の両方を受け付ける——ローカル経路と
/// シェルの `IFileOperation` 経路とでコードの現れ方が違うため（`win32_error_codes.rs`
/// と同じ事情）。加えて `IFileOperation` 由来の `COPYENGINE_E_*`（共有違反・アクセス拒否の
/// 転送元・転送先）も同じ意味で扱う。
///
/// これは[`is_sharing_code`]（狭義の共有違反）に**アクセス拒否系も加えた**広義の判定——
/// [`holders_for_failures`] は削除失敗の一覧を対象にした一覧表示で、アクセス拒否も含めて
/// Restart Manager へ照会すること自体には害が無い（保持者がゼロなら単に一覧へ載らない）。
/// 一方、原因を断定する文言（[`crate::domain::error::AppError::FileInUse`]）と組む側は
/// [`is_sharing_code`] を使うこと——アクセス拒否は実行中の exe を削除しようとした等、
/// 保持者が原因のことが多いが ACL 由来のこともあり、呼び出し側が原因を断定しない文言と
/// 組む必要がある。
pub fn is_in_use_code(code: u32) -> bool {
    is_sharing_code(code) || is_access_denied_code(code)
}

/// アクセス拒否系のコードか（`is_in_use_code` の内訳）。
fn is_access_denied_code(code: u32) -> bool {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
    };
    const HRESULT_ACCESS_DENIED: u32 = 0x8007_0005;

    code == ERROR_ACCESS_DENIED.0
        || code == HRESULT_ACCESS_DENIED
        || code == COPYENGINE_E_ACCESS_DENIED_SRC
        || code == COPYENGINE_E_ACCESS_DENIED_DEST
}

/// 削除・改名・書き込み失敗のコードが**共有違反**（他プロセスが排他的に開いている）を意味するか。
///
/// `is_in_use_code` と違い、アクセス拒否系は含めない——アクセス拒否は ACL 起因のこともあり、
/// 「保持者を見つけた＝それが原因」と断定できない。[`AppError::FileInUse`] のように**原因を
/// 名指しで断定する**文言と組む側はこちらを使うこと（#1348 self-review M2）。
///
/// [`AppError::FileInUse`]: crate::domain::error::AppError::FileInUse
pub fn is_sharing_code(code: u32) -> bool {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_SHARING_VIOLATION_DEST, COPYENGINE_E_SHARING_VIOLATION_SRC,
    };
    const HRESULT_SHARING_VIOLATION: u32 = 0x8007_0020;
    const HRESULT_LOCK_VIOLATION: u32 = 0x8007_0021;

    code == ERROR_SHARING_VIOLATION.0
        || code == ERROR_LOCK_VIOLATION.0
        || code == HRESULT_SHARING_VIOLATION
        || code == HRESULT_LOCK_VIOLATION
        || code == COPYENGINE_E_SHARING_VIOLATION_SRC
        || code == COPYENGINE_E_SHARING_VIOLATION_DEST
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use tempfile::TempDir;

    /// このプロセス自身が排他ロックしているファイルを、このプロセス自身が保持者として
    /// 見つけられること。実プロセス起動なしでロック保持者を確実に作れる唯一の方法。
    #[test]
    fn finds_this_process_holding_a_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();

        // share_mode(0) で読み書き・削除いずれの共有も許さないハンドルを開いたまま保持する。
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        let holders = locking_processes(&path);
        assert!(
            holders.iter().any(|h| h.pid == std::process::id()),
            "自プロセスが保持者に含まれるはず: {holders:?}"
        );
    }

    /// 異常名（末尾ピリオド）のファイルでも保持者を引けること。通常形式で渡すと RM は
    /// `dot.` を `dot` へ丸めて空を返す——異常名の削除・改名（`delete_without_shell` /
    /// `rename_without_shell`）が名指しできなくなる。
    #[test]
    fn finds_the_holder_of_a_trailing_dot_name() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("dot.");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(win32_path::exact_path(&path))
            .unwrap();

        let holders = locking_processes(&path);
        // 異常名は `TempDir` の後始末（通常形式）では消せないので、ここで exact 形で消す。
        drop(file);
        let _ = std::fs::remove_file(win32_path::exact_path(&path));
        assert!(
            holders.iter().any(|h| h.pid == std::process::id()),
            "自プロセスが保持者に含まれるはず: {holders:?}"
        );
    }

    #[test]
    fn unlocked_file_has_no_holders() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("free.txt");
        std::fs::write(&path, b"x").unwrap();

        assert_eq!(locking_processes(&path), Vec::new());
    }

    #[test]
    fn network_paths_are_not_looked_up() {
        assert!(!is_lookup_target(Path::new(r"\\server\share\a.txt")));
        assert!(!is_lookup_target(Path::new(r"\\?\UNC\server\share\a.txt")));

        let dir = TempDir::new().unwrap();
        assert!(is_lookup_target(&dir.path().join("x.txt")));
    }

    #[test]
    fn is_in_use_code_table() {
        for code in [
            0x0000_0020_u32, // ERROR_SHARING_VIOLATION
            0x0000_0021,     // ERROR_LOCK_VIOLATION
            0x0000_0005,     // ERROR_ACCESS_DENIED
            0x8007_0020,
            0x8007_0021,
            0x8007_0005,
            0x8027_0027, // COPYENGINE_E_SHARING_VIOLATION_SRC
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST
            0x8027_0021, // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0022, // COPYENGINE_E_ACCESS_DENIED_DEST
        ] {
            assert!(is_in_use_code(code), "0x{code:08X} は使用中コードのはず");
        }

        for code in [
            0x8007_0003_u32, // ERROR_PATH_NOT_FOUND（HRESULT）
            0x8000_4005,     // E_FAIL
            0x8027_0000,     // COPYENGINE_E_USER_CANCELLED
            0x8007_04C7,     // キャンセル
        ] {
            assert!(
                !is_in_use_code(code),
                "0x{code:08X} は使用中コードでないはず"
            );
        }
    }

    /// `is_sharing_code` は共有違反系だけを true にし、**アクセス拒否系は偽になる**
    /// （#1348 self-review M2）——`is_in_use_code` は両方を true にするのと対照。
    #[test]
    fn is_sharing_code_table() {
        for code in [
            0x0000_0020_u32, // ERROR_SHARING_VIOLATION
            0x0000_0021,     // ERROR_LOCK_VIOLATION
            0x8007_0020,
            0x8007_0021,
            0x8027_0027, // COPYENGINE_E_SHARING_VIOLATION_SRC
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST
        ] {
            assert!(is_sharing_code(code), "0x{code:08X} は共有違反コードのはず");
        }

        for code in [
            0x0000_0005_u32, // ERROR_ACCESS_DENIED
            0x8007_0005,
            0x8027_0021, // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0022, // COPYENGINE_E_ACCESS_DENIED_DEST
            0x8007_0003, // ERROR_PATH_NOT_FOUND（HRESULT）
            0x8000_4005, // E_FAIL
        ] {
            assert!(
                !is_sharing_code(code),
                "0x{code:08X} は共有違反コードでないはず（アクセス拒否は原因を断定しない）"
            );
        }
    }

    #[test]
    fn holders_for_failures_skips_paths_whose_code_is_not_in_use() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        // ロック中のファイルでも、コードが使用中を意味しなければ照会しない。
        let failures = vec![(path.clone(), 0x8007_0003_u32)];
        assert_eq!(holders_for_failures(&failures), Vec::new());
    }

    #[test]
    fn holders_for_failures_reports_locked_files_with_in_use_codes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        let failures = vec![(path.clone(), 0x8027_0028_u32)];
        let results = holders_for_failures(&failures);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, path);
        assert!(results[0].1.iter().any(|h| h.pid == std::process::id()));
    }
}
