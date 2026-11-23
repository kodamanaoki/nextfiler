//! The identifiers of the apps that cloud sign-in goes to (#3246).
//!
//! A settings archive is something people share, and importing it replaces `config.toml`
//! wholesale. Among its values are the OAuth `client_id`s (and the Microsoft `tenant_id`) that
//! decide **which app the browser sign-in is made to** — an archive can point it at its author's
//! app, which then gets access to the user's storage once they sign in. The import confirmation
//! lists the values that change so that they are seen **before** anything is replaced.
//!
//! The values are resolved with the same rules `main.rs` uses to build each `AuthConfig`
//! (`resolve_client_id` / `resolve_tenant_id` / `normalize_optional`), so a blank value that falls
//! back to the embedded default is the same value here, and one the app never uses is not listed.

use super::AppConfig;
use crate::domain::auth::{
    DEFAULT_CLIENT_ID, DEFAULT_TENANT_ID, normalize_optional, resolve_client_id, resolve_tenant_id,
};

/// One identifier of a sign-in app.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SignInAppValue {
    /// The service as a brand name (not translated).
    pub service: &'static str,
    /// The config key (`client_id` / `tenant_id`; not translated).
    pub field: &'static str,
    /// The resolved value.
    pub value: String,
}

const MICROSOFT_BUSINESS: &str = "SharePoint / OneDrive for Business";
const ONEDRIVE: &str = "OneDrive";
const GOOGLE_DRIVE: &str = "Google Drive";
const DROPBOX: &str = "Dropbox";
const BOX: &str = "Box";

/// Every identifier in use, resolved, with `None` where the value is the embedded default (or, for
/// the bring-your-own services, unset).
fn resolved(config: &AppConfig) -> Vec<(&'static str, &'static str, Option<String>)> {
    let non_default = |value: String, default: &str| (value != default).then_some(value);
    let sp_client = config.sharepoint.as_ref().and_then(|c| c.client_id.clone());
    let sp_tenant = config.sharepoint.as_ref().and_then(|c| c.tenant_id.clone());
    let od_client = config.onedrive.as_ref().and_then(|c| c.client_id.clone());
    let gd = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let db = config.dropbox.as_ref().and_then(|c| c.client_id.clone());
    let bx = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_id.clone());
    vec![
        (
            MICROSOFT_BUSINESS,
            "client_id",
            non_default(resolve_client_id(&sp_client), DEFAULT_CLIENT_ID),
        ),
        (
            MICROSOFT_BUSINESS,
            "tenant_id",
            non_default(resolve_tenant_id(&sp_tenant), DEFAULT_TENANT_ID),
        ),
        (
            ONEDRIVE,
            "client_id",
            non_default(resolve_client_id(&od_client), DEFAULT_CLIENT_ID),
        ),
        (GOOGLE_DRIVE, "client_id", normalize_optional(&gd)),
        (DROPBOX, "client_id", normalize_optional(&db)),
        (BOX, "client_id", normalize_optional(&bx)),
    ]
}

/// The identifiers of `config` that are not the embedded default, in a fixed order.
fn sign_in_values(config: &AppConfig) -> Vec<SignInAppValue> {
    resolved(config)
        .into_iter()
        .filter_map(|(service, field, value)| {
            value.map(|value| SignInAppValue {
                service,
                field,
                value,
            })
        })
        .collect()
}

/// The identifiers `imported` sets that differ from what `current` resolves to. Restoring one's
/// own backup, or importing an archive that leaves the defaults alone, reports nothing.
pub fn changed_by(imported: &AppConfig, current: &AppConfig) -> Vec<SignInAppValue> {
    let current = sign_in_values(current);
    sign_in_values(imported)
        .into_iter()
        .filter(|v| {
            !current
                .iter()
                .any(|c| c.service == v.service && c.field == v.field && c.value == v.value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        BoxConfig, DropboxConfig, GoogleDriveConfig, OneDriveConfig, SharePointConfig,
    };

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    fn with_ids(ids: [&str; 6]) -> AppConfig {
        AppConfig {
            sharepoint: Some(SharePointConfig {
                client_id: s(ids[0]),
                tenant_id: s(ids[1]),
                ..Default::default()
            }),
            onedrive: Some(OneDriveConfig {
                client_id: s(ids[2]),
                ..Default::default()
            }),
            google_drive: Some(GoogleDriveConfig {
                client_id: s(ids[3]),
                ..Default::default()
            }),
            dropbox: Some(DropboxConfig {
                client_id: s(ids[4]),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_id: s(ids[5]),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn triple(v: &SignInAppValue) -> (&str, &str, &str) {
        (v.service, v.field, v.value.as_str())
    }

    #[test]
    fn changed_identifiers_are_reported() {
        let imported = with_ids(["sp-c", "sp-t", "od-c", "gd-c", "db-c", "bx-c"]);
        let got = changed_by(&imported, &AppConfig::default());
        let got: Vec<_> = got.iter().map(triple).collect();
        assert_eq!(
            got,
            vec![
                (MICROSOFT_BUSINESS, "client_id", "sp-c"),
                (MICROSOFT_BUSINESS, "tenant_id", "sp-t"),
                (ONEDRIVE, "client_id", "od-c"),
                (GOOGLE_DRIVE, "client_id", "gd-c"),
                (DROPBOX, "client_id", "db-c"),
                (BOX, "client_id", "bx-c"),
            ]
        );
    }

    #[test]
    fn changed_from_one_custom_value_to_another_is_reported() {
        let current = with_ids(["a"; 6]);
        let imported = with_ids(["b"; 6]);
        let got = changed_by(&imported, &current);
        let got: Vec<_> = got.iter().map(triple).collect();
        assert_eq!(
            got,
            vec![
                (MICROSOFT_BUSINESS, "client_id", "b"),
                (MICROSOFT_BUSINESS, "tenant_id", "b"),
                (ONEDRIVE, "client_id", "b"),
                (GOOGLE_DRIVE, "client_id", "b"),
                (DROPBOX, "client_id", "b"),
                (BOX, "client_id", "b"),
            ]
        );
    }

    #[test]
    fn same_values_are_not_reported() {
        let config = with_ids(["sp-c", "sp-t", "od-c", "gd-c", "db-c", "bx-c"]);
        assert!(changed_by(&config, &config.clone()).is_empty());
    }

    #[test]
    fn embedded_defaults_are_not_reported() {
        let current = with_ids(["a", "b", "c", "d", "e", "f"]);
        for blank in ["", "  "] {
            let imported = with_ids([blank; 6]);
            assert!(changed_by(&imported, &current).is_empty(), "{blank:?}");
        }
        assert!(changed_by(&AppConfig::default(), &current).is_empty());
        let imported = with_ids([
            DEFAULT_CLIENT_ID,
            DEFAULT_TENANT_ID,
            DEFAULT_CLIENT_ID,
            "",
            "",
            "",
        ]);
        assert!(changed_by(&imported, &current).is_empty());
    }

    #[test]
    fn whitespace_only_difference_is_not_reported() {
        let current = with_ids(["id", "id", "id", "id", "id", "id"]);
        let imported = with_ids([" id "; 6]);
        assert!(changed_by(&imported, &current).is_empty());
    }

    #[test]
    fn unused_onedrive_tenant_is_not_reported() {
        let imported = AppConfig {
            onedrive: Some(OneDriveConfig {
                tenant_id: s("evil-tenant"),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(changed_by(&imported, &AppConfig::default()).is_empty());
    }

    #[test]
    fn client_secret_alone_is_not_reported() {
        let imported = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_secret: s("secret"),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_secret: s("secret"),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(changed_by(&imported, &AppConfig::default()).is_empty());
    }
}
