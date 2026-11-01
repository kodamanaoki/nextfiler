//! General-purpose persistence of credentials and connection profiles (DPAPI encryption + JSON).
//!
//! A shared implementation that unifies the ad hoc storage of OAuth ([`super::auth`]) and SMB
//! ([`super::smb_connection_repository`]). A new protocol file system can use this module's
//! [`DpapiCredentialStore`] and [`JsonConnectionProfileStore`] as they are.

pub mod dpapi_credential_store;
pub mod json_connection_profile_store;

pub use dpapi_credential_store::DpapiCredentialStore;
pub use json_connection_profile_store::JsonConnectionProfileStore;
