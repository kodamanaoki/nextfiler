/// SEVERITY_ERROR | FACILITY_ITF — シェル操作キャンセル
pub const HRESULT_SHELL_CANCELLED: u32 = 0x80270000;
/// ERROR_CANCELLED をHRESULTでラップした値
pub const HRESULT_USER_CANCELLED: u32 = 0x800704C7;

/// HRESULTがユーザーによるキャンセル操作を示すか判定する
pub fn is_cancelled(code: u32) -> bool {
    code == HRESULT_SHELL_CANCELLED || code == HRESULT_USER_CANCELLED
}

/// [`windows::core::Error`] から Win32 のエラーコード（`GetLastError` 相当）を取り出す。
/// `HRESULT_FROM_WIN32` の形（`0x8007xxxx`）でなければ [`None`]。
///
/// **`Error::code()` が返すのは HRESULT であって Win32 のエラーコードではない。** windows-rs の
/// API 失敗は `Error::from_win32` ＝ `HRESULT_FROM_WIN32(GetLastError())` を通るので、
/// [`ERROR_PATH_NOT_FOUND`](windows::Win32::Foundation::ERROR_PATH_NOT_FOUND) は `3` ではなく
/// `0x80070003` として届く。`code().0 as u32` を `3` と比べる書き方は**永久に偽**になり、
/// 分岐が丸ごと死んだまま検査も通ってしまう（#1673。生 HRESULT が
/// `os error -2147024893` として利用者のモーダルに出た）。
///
/// 取り出しをこの 1 本に集約しているのは、同じ判定を複数箇所に割ると**片方だけ直しても
/// 検査が緑になる**ため。[`windows::core::Error`] を受け取る形にしてあるので、呼び出し側が
/// HRESULT を素のまま比較する余地が残らない。
pub fn win32_code(error: &windows::core::Error) -> Option<u32> {
    let hresult = error.code().0 as u32;
    if hresult & 0xFFFF_0000 == 0x8007_0000 {
        Some(hresult & 0xFFFF)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    };
    use windows::core::HRESULT;

    /// `u32` の HRESULT からエラーを組む。`HRESULT` は `i32` なのでテスト側の見た目を
    /// 実際の値（`0x80070003`）に寄せるためのもの。
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    #[test]
    fn test_is_cancelled_shell_cancelled() {
        assert!(is_cancelled(HRESULT_SHELL_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_user_cancelled() {
        assert!(is_cancelled(HRESULT_USER_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_returns_false_for_other_codes() {
        assert!(!is_cancelled(0x00000000)); // S_OK
        assert!(!is_cancelled(0x80004005)); // E_FAIL
        assert!(!is_cancelled(0x80070005)); // E_ACCESSDENIED
    }

    /// HRESULT でラップされた Win32 エラーから下位コードが取れること。
    #[test]
    fn win32_code_unwraps_hresult_from_win32() {
        assert_eq!(
            win32_code(&error_from(0x80070003)),
            Some(ERROR_PATH_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070002)),
            Some(ERROR_FILE_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070005)),
            Some(ERROR_ACCESS_DENIED.0)
        );
    }

    /// **生の Win32 エラーコードを HRESULT として渡しても当たらない。** この非該当こそが
    /// #1673 の穴で、`err_code == 3` と書いていた側は逆に「`0x80070003` が当たらない」形で
    /// 死んでいた。両方向を測っておかないと、どちらかの向きに戻す変異が緑で通る。
    #[test]
    fn win32_code_rejects_bare_win32_codes() {
        assert_eq!(win32_code(&error_from(ERROR_PATH_NOT_FOUND.0)), None);
        assert_eq!(win32_code(&error_from(ERROR_FILE_NOT_FOUND.0)), None);
    }

    /// FACILITY_WIN32 以外の HRESULT は Win32 コードを持たない。`0x80270000`
    /// （FACILITY_ITF のシェルキャンセル）を `0x0000` として扱うと、キャンセルが
    /// `ERROR_SUCCESS` に化ける。
    #[test]
    fn win32_code_is_none_for_other_facilities() {
        assert_eq!(win32_code(&error_from(0x80004005)), None); // E_FAIL
        assert_eq!(win32_code(&error_from(HRESULT_SHELL_CANCELLED)), None);
    }
}
