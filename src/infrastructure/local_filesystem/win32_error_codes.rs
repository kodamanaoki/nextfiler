/// SEVERITY_ERROR | FACILITY_ITF — シェル操作キャンセル
pub const HRESULT_SHELL_CANCELLED: u32 = 0x80270000;
/// ERROR_CANCELLED をHRESULTでラップした値
pub const HRESULT_USER_CANCELLED: u32 = 0x800704C7;

/// HRESULTがユーザーによるキャンセル操作を示すか判定する
pub fn is_cancelled(code: u32) -> bool {
    code == HRESULT_SHELL_CANCELLED || code == HRESULT_USER_CANCELLED
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
