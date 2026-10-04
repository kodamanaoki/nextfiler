//! 現在のプロセスのユーザー SID の取得。
//!
//! ごみ箱・同期フォルダー検出・テストが共有する中立な置き場（特定の機能モジュールに
//! 置くと、無関係な利用者がその機能へ依存してしまう）。

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

/// このプロセスのユーザー SID（`S-1-5-21-…` 形式）。引けなければ `None`。
///
/// プロセスの間ずっと変わらないので 1 回だけ引く。ごみ箱の自分のぶんの特定
/// （`$Recycle.Bin\<SID>`）、ACE を自分に向けて組むテスト（`create_links_tests`。#2359）、
/// 同期フォルダー登録の自分のぶんの選別（`UserSyncRoots` の値名が SID。#1508）が使う。
pub fn current_user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(query_user_sid).as_deref()
}

/// プロセストークンからユーザー SID を引く。
fn query_user_sid() -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` は疑似ハンドルを返すだけで失敗しない。`token` は有効な
    //         書き込み先で、成功したときだけ中身が入る。
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    // SAFETY: `token` は直上の `OpenProcessToken` が返した `TOKEN_QUERY` 付きの有効なハンドル。
    let sid = unsafe { token_user_sid(token) };
    // SAFETY: 同上。閉じるのはここだけ。
    let _ = unsafe { CloseHandle(token) };
    sid
}

/// `TokenUser` を読み、SID を文字列にする。
///
/// # Safety
/// `token` は `TOKEN_QUERY` を持つ有効なトークンハンドルであること。
unsafe fn token_user_sid(token: HANDLE) -> Option<String> {
    // SAFETY: 呼び出し側の契約により `token` は有効。1 回目は長さを聞くだけ（バッファ不足で
    //         `Err` が返るので握る）、2 回目はその長さぶん確保した領域へ書かせる。`raw` は
    //         成功したときだけ確保され、その場で `LocalFree` する。
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // `TOKEN_USER` はポインターを含むので `Vec<u8>` では整列が足りない。`u64` で確保して
        // 整列を型に持たせる（`len` が 0 でも 1 要素は取り、空スライスを参照しない）。
        let mut buf = vec![0u64; (len as usize).div_ceil(std::mem::size_of::<u64>()).max(1)];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
        .ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut raw = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut raw).ok()?;
        let text = raw.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut std::ffi::c_void)));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_sid_is_well_formed() {
        let sid = current_user_sid().expect("SID が引ける");
        assert!(sid.starts_with("S-1-5-"), "SID の形でない: {sid}");
    }
}
