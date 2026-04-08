/// SEVERITY_ERROR | FACILITY_ITF — シェル操作キャンセル
pub const HRESULT_SHELL_CANCELLED: u32 = 0x80270000;
/// ERROR_CANCELLED をHRESULTでラップした値
pub const HRESULT_USER_CANCELLED: u32 = 0x800704C7;

/// HRESULTがユーザーによるキャンセル操作を示すか判定する
pub fn is_cancelled(code: u32) -> bool {
    code == HRESULT_SHELL_CANCELLED || code == HRESULT_USER_CANCELLED
}
