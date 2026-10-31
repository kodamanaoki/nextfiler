//! Getting the user SID of the current process.
//!
//! A neutral home shared by the Recycle Bin, synced-folder detection and tests (putting it in a
//! specific feature module would make unrelated users depend on that feature).

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

/// The user SID of this process (in the `S-1-5-21-…` form). `None` if it cannot be looked up.
///
/// It never changes for the lifetime of the process, so it is looked up only once. It is used to
/// identify one's own share of the Recycle Bin (`$Recycle.Bin\<SID>`), by the test that builds an
/// ACE aimed at oneself (`create_links_tests`; #2359), and to pick out one's own share of the
/// synced-folder registrations (the value names of `UserSyncRoots` are SIDs; #1508).
pub fn current_user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(query_user_sid).as_deref()
}

/// Looks up the user SID from the process token.
fn query_user_sid() -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` only returns a pseudo handle and does not fail. `token` is a
    //         valid destination, and its contents are filled in only on success.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    // SAFETY: `token` is a valid handle with `TOKEN_QUERY` returned by the `OpenProcessToken`
    //         just above.
    let sid = unsafe { token_user_sid(token) };
    // SAFETY: Same as above. This is the only place that closes it.
    let _ = unsafe { CloseHandle(token) };
    sid
}

/// Reads `TokenUser` and turns the SID into a string.
///
/// # Safety
/// `token` must be a valid token handle that has `TOKEN_QUERY`.
unsafe fn token_user_sid(token: HANDLE) -> Option<String> {
    // SAFETY: By the caller's contract `token` is valid. The first call only asks for the length
    //         (it returns `Err` because the buffer is too small, so we swallow it), and the second
    //         makes it write into an area allocated for that length. `raw` is allocated only on
    //         success and is freed with `LocalFree` on the spot.
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // `TOKEN_USER` contains pointers, so a `Vec<u8>` does not give enough alignment. Allocate
        // with `u64` so that the type carries the alignment (even when `len` is 0 one element is
        // taken, so an empty slice is never referenced).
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
        let sid = current_user_sid().expect("the SID can be looked up");
        assert!(sid.starts_with("S-1-5-"), "not shaped like a SID: {sid}");
    }
}
