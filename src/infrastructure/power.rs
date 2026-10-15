//! 電源操作（スリープ / 休止 / シャットダウン）の実行（#1460）。
//!
//! - スリープと休止は `SetSuspendState`（powrprof）。`bForce` は偽——応答しないアプリがあれば
//!   OS の既定どおり待つ。
//! - シャットダウンは `ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF)`。呼び出し元のトークンで
//!   `SeShutdownPrivilege` を有効にしてからでないと `ERROR_PRIVILEGE_NOT_HELD` で失敗する
//!   （特権は標準ユーザーのトークンにも**無効の状態で**載っているので、有効化に昇格は要らない）。
//!   `ExitWindowsEx` は要求を受け付けた時点で戻り、各窓には `WM_QUERYENDSESSION` /
//!   `WM_ENDSESSION` が届く（NextFiler は後者で設定を保存する、#2194）。
//!
//! # debug ビルドは既定で空実行
//!
//! debug ビルドは、環境変数 `NEXTFILER_FINISH_ACTION_LIVE` が設定されていない限り、実行の
//! 代わりに `finish action: would execute <X>` をログへ書いて `Ok` を返す。release ビルドは
//! 読まずに常に実行する。
//!
//! **既定を空実行の側に置く**のは、開発機では複数のセッションが同時に debug ビルドを起動して
//! 検証するから。空実行を環境変数で**頼む**形にすると、付け忘れた 1 回で開発機ごと落ち、
//! 他のセッションの作業まで巻き込む。実機で本当に眠らせる検証だけが明示的に頼む。

use crate::domain::finish_action::FinishAction;

/// debug ビルドで本当に実行させる環境変数（release ビルドでは読まない）。
pub const LIVE_ENV: &str = "NEXTFILER_FINISH_ACTION_LIVE";

/// この呼び出しを空実行にするか。
fn dry_run() -> bool {
    cfg!(debug_assertions) && std::env::var_os(LIVE_ENV).is_none()
}

/// この機で選べる電源操作か。`None` は常に選べる。
///
/// 判定は `GetPwrCapabilities`。スリープは S1〜S3 のいずれかかモダンスタンバイ（`AoAc`）、
/// 休止は S4 と休止ファイルの両方（`powercfg /h off` の機では S4 が立っていてもファイルが無い）。
/// 問い合わせ自体が失敗したときは選べる側へ倒す——実行時の失敗はトーストで知らせる。
pub fn is_available(action: FinishAction) -> bool {
    use windows::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};

    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: `caps` は呼び出しの間だけ有効な書き込み先。
    if !unsafe { GetPwrCapabilities(&mut caps) } {
        return true;
    }
    match action {
        FinishAction::None | FinishAction::Shutdown => true,
        FinishAction::Sleep => caps.SystemS1 || caps.SystemS2 || caps.SystemS3 || caps.AoAc,
        FinishAction::Hibernate => caps.SystemS4 && caps.HiberFilePresent,
    }
}

/// 電源操作を実行する。`None` は何もしない。
pub fn execute(action: FinishAction) -> windows::core::Result<()> {
    if action == FinishAction::None {
        return Ok(());
    }
    if dry_run() {
        log::info!("finish action: would execute {action:?}");
        return Ok(());
    }
    log::info!("finish action: executing {action:?}");
    match action {
        FinishAction::None => Ok(()),
        FinishAction::Sleep => suspend(false),
        FinishAction::Hibernate => suspend(true),
        FinishAction::Shutdown => shutdown(),
    }
}

fn suspend(hibernate: bool) -> windows::core::Result<()> {
    use windows::Win32::System::Power::SetSuspendState;

    // SAFETY: 引数は値のみ。
    if unsafe { SetSuspendState(hibernate, false, false) } {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread())
    }
}

fn shutdown() -> windows::core::Result<()> {
    use windows::Win32::System::Shutdown::{
        EWX_POWEROFF, EWX_SHUTDOWN, ExitWindowsEx, SHTDN_REASON_FLAG_PLANNED,
        SHTDN_REASON_MAJOR_APPLICATION,
    };

    enable_shutdown_privilege()?;
    // SAFETY: 引数は値のみ。
    unsafe {
        ExitWindowsEx(
            EWX_SHUTDOWN | EWX_POWEROFF,
            SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_FLAG_PLANNED,
        )
    }
}

/// 自プロセスのトークンで `SeShutdownPrivilege` を有効にする。
fn enable_shutdown_privilege() -> windows::core::Result<()> {
    use windows::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::Owned;

    let mut raw = HANDLE::default();
    // SAFETY: `raw` は書き込み先。成功したハンドルは直後に `Owned` が閉じる。
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut raw,
        )?
    };
    // SAFETY: 成功した `OpenProcessToken` が返した、閉じる責任を持つハンドル。
    let token = unsafe { Owned::new(raw) };

    let mut luid = LUID::default();
    // SAFETY: `luid` は書き込み先。
    unsafe { LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid)? };
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `privileges` は呼び出しの間だけ有効。
    unsafe { AdjustTokenPrivileges(*token, false, Some(&privileges), 0, None, None)? };
    // `AdjustTokenPrivileges` は特権がトークンに無くても成功で返し、`GetLastError` だけが
    // `ERROR_NOT_ALL_ASSIGNED` になる。
    // SAFETY: 直前の API 呼び出しの結果を読むだけ。
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err(windows::core::Error::from_hresult(
            ERROR_NOT_ALL_ASSIGNED.to_hresult(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_and_shutdown_are_always_available() {
        assert!(is_available(FinishAction::None));
        assert!(is_available(FinishAction::Shutdown));
    }

    #[test]
    fn executing_none_does_nothing() {
        assert!(execute(FinishAction::None).is_ok());
    }
}
