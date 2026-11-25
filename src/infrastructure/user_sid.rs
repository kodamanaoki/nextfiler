//! Getting the user SID and the session of the current process.
//!
//! A neutral home shared by the Recycle Bin, synced-folder detection, the single-instance pipe and
//! tests (putting it in a specific feature module would make unrelated users depend on that
//! feature).

use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenSessionId, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{Owned, PWSTR};

/// The user SID of this process (in the `S-1-5-21-…` form). `None` if it cannot be looked up.
///
/// It never changes for the lifetime of the process, so it is looked up only once. It is used to
/// identify one's own share of the Recycle Bin (`$Recycle.Bin\<SID>`), by the test that builds an
/// ACE aimed at oneself (`create_links_tests`; #2359), and to pick out one's own share of the
/// synced-folder registrations (the value names of `UserSyncRoots` are SIDs; #1508), and to name and
/// own the single-instance pipe (#3221).
pub fn current_user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(query_user_sid).as_deref()
}

/// The id of the sign-in session this process runs in. `None` if it cannot be looked up.
pub fn current_session_id() -> Option<u32> {
    let token = process_token()?;
    let mut session = 0u32;
    let mut len = 0u32;
    // SAFETY: `token` has `TOKEN_QUERY`, and `TokenSessionId` writes one `u32` into `session`.
    unsafe {
        GetTokenInformation(
            *token,
            TokenSessionId,
            Some((&raw mut session).cast()),
            std::mem::size_of::<u32>() as u32,
            &mut len,
        )
    }
    .ok()?;
    Some(session)
}

/// Opens the token of this process with `TOKEN_QUERY`.
fn process_token() -> Option<Owned<HANDLE>> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` only returns a pseudo handle and does not fail. `token` is a
    //         valid destination, filled in only on success, and is owned by the returned value.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        Some(Owned::new(token))
    }
}

/// Looks up the user SID from the process token.
fn query_user_sid() -> Option<String> {
    let token = process_token()?;
    // SAFETY: `token` is a valid handle with `TOKEN_QUERY`.
    unsafe { token_user_sid(*token) }
}

/// Turns a SID into its `S-1-5-…` string.
///
/// # Safety
/// `sid` must point at a valid SID.
pub(crate) unsafe fn sid_to_string(sid: PSID) -> Option<String> {
    let mut raw = PWSTR::null();
    // SAFETY: by the caller's contract `sid` is valid. `raw` is allocated only on success and is
    //         freed on the spot.
    unsafe {
        ConvertSidToStringSidW(sid, &mut raw).ok()?;
        let text = raw.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut std::ffi::c_void)));
        text
    }
}

/// Reads `TokenUser` and turns the SID into a string.
///
/// # Safety
/// `token` must be a valid token handle that has `TOKEN_QUERY`.
unsafe fn token_user_sid(token: HANDLE) -> Option<String> {
    // SAFETY: By the caller's contract `token` is valid. The first call only asks for the length
    //         (it returns `Err` because the buffer is too small, so we swallow it), and the second
    //         makes it write into an area allocated for that length, where the SID also lives.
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
        sid_to_string(user.User.Sid)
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
