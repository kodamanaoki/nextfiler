//! 資格情報・接続プロファイルの汎用永続化（DPAPI 暗号化 + JSON）。
//!
//! OAuth（[`super::auth`]）と SMB（[`super::smb_connection_repository`]）のアドホックな保存を
//! 統合する共通実装。新しいプロトコル FS はこのモジュールの [`DpapiCredentialStore`] と
//! [`JsonConnectionProfileStore`] をそのまま利用できる。

pub mod dpapi_credential_store;
pub mod json_connection_profile_store;

pub use dpapi_credential_store::DpapiCredentialStore;
pub use json_connection_profile_store::JsonConnectionProfileStore;
