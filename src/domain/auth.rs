use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The default Client ID (the official NextFiler one)
///
/// Because this is a public client (native) + PKCE configuration, `client_id` is a public
/// identifier, and embedding it in the source poses no confidentiality problem (`client_secret` is
/// not used). For multi-tenant operation, the corresponding Azure app registration is registered as
/// "accounts in any organizational directory", and `tenant_id` defaults to `DEFAULT_TENANT_ID` =
/// `"common"`.
pub const DEFAULT_CLIENT_ID: &str = "40d7f742-05cf-4c06-897a-c0f6009a1716";
pub const DEFAULT_TENANT_ID: &str = "common";

/// Scopes for SharePoint
pub const SHAREPOINT_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// Scopes for OneDrive for Business
pub const ONEDRIVE_BUSINESS_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Files.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// Combined scopes for Microsoft Business (SharePoint + OneDrive for Business)
/// Scopes for using both services with a single sign-in in the same Azure AD tenant
pub const MICROSOFT_BUSINESS_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Files.ReadWrite.All",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// Scopes for OneDrive Personal (MSA)
/// Microsoft Graph scopes are specified because the Graph API is used via the consumers endpoint
pub const ONEDRIVE_PERSONAL_SCOPES: &[&str] = &["Files.ReadWrite", "User.Read", "offline_access"];

/// Scopes for Google Drive
pub const GOOGLE_DRIVE_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

/// Scopes for Dropbox
///
/// `sharing.read` is needed to resolve shared links (#1806) — `sharing/get_shared_link_metadata`
/// can be called only with this scope, and with `files.metadata.read` it returns 401. **Existing
/// tokens do not have it** (a Dropbox refresh token is bound to the scopes at issuance and does not
/// gain more on refresh), so after an update, opening a shared link shows `error-unauthorized`
/// ("Please sign in again") once, and signing in again resolves it. Enable this permission on the
/// App Console side as well.
pub const DROPBOX_SCOPES: &[&str] = &[
    "files.content.read",
    "files.content.write",
    "files.metadata.read",
    "sharing.read",
];

/// Scopes for Box
///
/// `root_readwrite` is read/write access to the authenticated user (upload / download / folder
/// creation / deletion, etc.). If omitted in the authorize request, the setting made when the app
/// was created is used, but it is specified explicitly.
pub const BOX_SCOPES: &[&str] = &["root_readwrite"];

/// The pCloud Client ID (the official NextFiler app, #2534).
///
/// pCloud's OAuth requires `client_secret` for exchanging the authorization code (`oauth2_token`)
/// and has no PKCE either. The secret cannot be embedded, so the **token (implicit) flow** is used
/// — this one completes with `client_id` alone (measured on 2026-10-20). `client_id` is a public
/// identifier, so it may be embedded. This presumes that "Allow implicit grant" and the Redirect
/// URI `http://localhost:48486` are enabled in pCloud's My Apps.
pub const PCLOUD_CLIENT_ID: &str = "YsSiHAq9JM4";

/// The pCloud API hosts (US and EU). They are fixed per data location of the account, and **a token
/// thrown at the other host is rejected with `result: 2094`, the same as an invalid token**
/// (measured on 2026-10-20). The caller tries them in this order and uses the one that returned
/// something other than `2094`.
pub const PCLOUD_API_HOSTS: [&str; 2] = ["api.pcloud.com", "eapi.pcloud.com"];

/// The expiry used when saving a pCloud token.
///
/// The token-flow response has neither `expires_in` nor a refresh token, and for an OAuth token
/// even `listtokens`, which queries the expiry, is rejected with `1000 Log in required` (measured).
/// The default of the sign-in token in the documentation (`authexpire` = 1 year) is used as a
/// placeholder. If it is revoked on the server side before then, the API returns `2094`, and the FS
/// prompts for signing in again as `Unauthorized`.
pub const PCLOUD_TOKEN_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A backward-compatibility alias
pub const DEFAULT_SCOPES: &[&str] = MICROSOFT_BUSINESS_SCOPES;

/// The kind of authentication service
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ServiceType {
    #[default]
    SharePoint,
    OneDriveBusiness,
    OneDrivePersonal,
    GoogleDrive,
    Dropbox,
    Box,
    PCloud,
}

impl ServiceType {
    /// A stable brand identifier for logs and for starting authentication (`&'static str`).
    ///
    /// Whereas the i18n display labels (`tree-*`, `service_display_label` of the unified scheme
    /// registry) return a locale-dependent `String`, this one is locale-independent and `'static`.
    /// It is used for the `log_name` of `AuthenticationOrchestrator::run_login` (which requires
    /// `&'static str`) and for log output (#780, consolidating the string literals that callers used
    /// to write directly).
    pub fn brand_name(&self) -> &'static str {
        match self {
            ServiceType::SharePoint => "SharePoint",
            ServiceType::OneDriveBusiness => "OneDrive Business",
            ServiceType::OneDrivePersonal => "OneDrive Personal",
            ServiceType::GoogleDrive => "Google Drive",
            ServiceType::Dropbox => "Dropbox",
            ServiceType::Box => "Box",
            ServiceType::PCloud => "pCloud",
        }
    }
}

/// Authentication settings (independent of the method)
///
/// `Debug` is implemented by hand so that `client_secret` is redacted (#2891).
#[derive(Clone)]
pub struct AuthConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub tenant_id: String,
    pub scopes: Vec<String>,
    pub service_type: ServiceType,
}

/// Normalizes a setting value that is an empty string or only whitespace so that it is treated as
/// "unset" (`None`).
///
/// If `tenant_id = ""` is left behind, for example after a past tenant GUID was erased, it becomes
/// `Some("")`, the `Option`-based fallback does not take effect, and the endpoint breaks. If it is
/// empty after trimming, it falls to `None`, so that it reliably falls back to the default value
/// (`"common"` for `tenant_id`).
pub(crate) fn normalize_optional(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Resolves `client_id` (unset, an empty string, or whitespace becomes `DEFAULT_CLIENT_ID`).
pub(crate) fn resolve_client_id(value: &Option<String>) -> String {
    normalize_optional(value).unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

/// Resolves `tenant_id` (unset, an empty string, or whitespace becomes `DEFAULT_TENANT_ID` =
/// `"common"`).
///
/// This makes it work with the distribution default `common` without depending on a specific
/// tenant GUID.
pub(crate) fn resolve_tenant_id(value: &Option<String>) -> String {
    normalize_optional(value).unwrap_or_else(|| DEFAULT_TENANT_ID.to_string())
}

/// Whether `value` can stand as the tenant segment of a Microsoft Identity Platform URL
/// (`https://login.microsoftonline.com/{tenant}/...`, #3298).
///
/// Real tenant ids are GUIDs, domain names, or `common` / `organizations` / `consumers`: ASCII
/// letters, digits, `-` and `.`. Anything else would change the meaning of the URL — `/` adds a
/// segment, `?` and `#` move the rest of the URL into a query or a fragment — and a segment of
/// dots alone (`.`, `..`) is removed by URL parsing, so those are refused too. Encoding does not
/// help with the dots, which is why the value is checked rather than escaped.
pub(crate) fn is_valid_tenant_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && !value.bytes().all(|b| b == b'.')
}

/// Tenant ids that [`is_valid_tenant_id`] must refuse: each one changes the sign-in URL (#3298).
#[cfg(test)]
pub(crate) const INVALID_TENANT_IDS: &[&str] = &[
    "a/b",
    "a?x=1",
    "a#f",
    "a b",
    "..",
    ".",
    "../common",
    "x@host",
    "",
];

/// Tenant ids that [`is_valid_tenant_id`] must accept: the forms real tenant ids take.
#[cfg(test)]
pub(crate) const VALID_TENANT_IDS: &[&str] = &[
    "11111111-2222-3333-4444-555555555555",
    "contoso.onmicrosoft.com",
    "common",
    "organizations",
    "consumers",
];

impl AuthConfig {
    /// Returns the tenant segment used for the Microsoft Identity Platform endpoint.
    /// "consumers" for OneDrivePersonal (MSA), tenant_id otherwise
    ///
    /// A `tenant_id` that [`is_valid_tenant_id`] refuses is an error naming the config key it
    /// came from (#3298). It does not fall back to `common`: that would sign in under a different
    /// tenant scope than the one configured.
    pub fn tenant_segment(&self) -> Result<&str, AppError> {
        let key = match self.service_type {
            ServiceType::OneDrivePersonal => return Ok("consumers"),
            ServiceType::GoogleDrive
            | ServiceType::Dropbox
            | ServiceType::Box
            | ServiceType::PCloud => return Ok(""),
            ServiceType::SharePoint => "[sharepoint] tenant_id",
            ServiceType::OneDriveBusiness => "[onedrive] tenant_id",
        };
        if is_valid_tenant_id(&self.tenant_id) {
            Ok(&self.tenant_id)
        } else {
            Err(AppError::AuthenticationError(
                crate::domain::error::ErrorDetail::key_with(
                    "error-detail-tenant-id-invalid",
                    vec![("key", key.to_string())],
                ),
            ))
        }
    }

    /// Creates an AuthConfig for SharePoint
    pub fn from_sharepoint_config(sp: &Option<super::config::SharePointConfig>) -> Self {
        match sp {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: SHAREPOINT_SCOPES.iter().map(|s| s.to_string()).collect(),
                service_type: ServiceType::SharePoint,
            },
            None => Self::default(),
        }
    }

    /// Creates an AuthConfig for OneDrive for Business
    pub fn from_onedrive_business_config(od: &Option<super::config::OneDriveConfig>) -> Self {
        match od {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: ONEDRIVE_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDriveBusiness,
            },
            None => Self {
                scopes: ONEDRIVE_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDriveBusiness,
                ..Self::default()
            },
        }
    }

    /// Creates the combined AuthConfig for Microsoft Business (SharePoint + OneDrive for Business).
    /// It uses the client_id / tenant_id of SharePoint and requests the scopes of both services
    /// together
    pub fn from_microsoft_business_config(sp: &Option<super::config::SharePointConfig>) -> Self {
        match sp {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: MICROSOFT_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::SharePoint,
            },
            None => Self {
                scopes: MICROSOFT_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                ..Self::default()
            },
        }
    }

    /// Creates an AuthConfig for OneDrive Personal (MSA)
    /// MSA uses the "consumers" endpoint regardless of tenant_id
    pub fn from_onedrive_personal_config(od: &Option<super::config::OneDriveConfig>) -> Self {
        match od {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                // MSA ignores the tenant_id of OneDriveConfig and is fixed to "consumers"
                tenant_id: DEFAULT_TENANT_ID.to_string(),
                scopes: ONEDRIVE_PERSONAL_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDrivePersonal,
            },
            None => Self {
                scopes: ONEDRIVE_PERSONAL_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDrivePersonal,
                ..Self::default()
            },
        }
    }

    /// Creates an AuthConfig for Google Drive (Bring-your-own credentials).
    ///
    /// Google's "desktop app" type of OAuth requires `client_secret` for the token exchange even
    /// when PKCE is used, and by specification the secret cannot be dropped. Therefore NextFiler
    /// does not bundle an official secret, and takes the approach in which the user registers the
    /// `client_id` / `client_secret` issued in their own GCP project.
    ///
    /// Even when unset, it does not fall back to `DEFAULT_CLIENT_ID` (a Microsoft GUID) as other
    /// services do (because it is meaningless for Google). When unset, it is in an "unconfigured"
    /// state with an empty `client_id` and a `None` secret, and [`AuthConfig::is_ready`] returns
    /// `false`.
    pub fn for_google_drive(client_id: Option<String>, client_secret: Option<String>) -> Self {
        Self {
            client_id: normalize_optional(&client_id).unwrap_or_default(),
            client_secret: normalize_optional(&client_secret),
            tenant_id: String::new(),
            scopes: GOOGLE_DRIVE_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::GoogleDrive,
        }
    }

    /// Creates an AuthConfig for Box (Bring-your-own credentials).
    ///
    /// Box's OAuth 2.0 is a confidential client (`client_secret` is required for the token
    /// exchange) and does not support PKCE, so, as with Google Drive, the secret cannot be dropped.
    /// NextFiler does not bundle an official secret, and takes the approach in which the user
    /// registers the `client_id` / `client_secret` of their own Box app. When unset, it is in an
    /// "unconfigured" state with an empty `client_id` and a `None` secret, and
    /// [`AuthConfig::is_ready`] returns `false`.
    pub fn for_box(client_id: Option<String>, client_secret: Option<String>) -> Self {
        Self {
            client_id: normalize_optional(&client_id).unwrap_or_default(),
            client_secret: normalize_optional(&client_secret),
            tenant_id: String::new(),
            scopes: BOX_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::Box,
        }
    }

    /// Creates an AuthConfig for pCloud (#2534).
    ///
    /// It works with the embedded [`PCLOUD_CLIENT_ID`] alone (a token flow without a secret).
    /// pCloud's permissions are decided at app registration, and authorize has no scope argument, so
    /// `scopes` is empty.
    pub fn for_pcloud() -> Self {
        Self {
            client_id: PCLOUD_CLIENT_ID.to_string(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: Vec::new(),
            service_type: ServiceType::PCloud,
        }
    }

    /// Whether the credentials needed for interactive sign-in are in place.
    ///
    /// Google Drive / Box use the BYO approach, so both `client_id` and `client_secret` are
    /// required. Dropbox is also BYO but uses PKCE and has no secret, so only `client_id` is
    /// required (#2821). Other services work with the embedded `client_id` + PKCE, so this is
    /// always `true`.
    pub fn is_ready(&self) -> bool {
        match self.service_type {
            ServiceType::GoogleDrive | ServiceType::Box => {
                !self.client_id.is_empty() && self.client_secret.is_some()
            }
            ServiceType::Dropbox => !self.client_id.is_empty(),
            _ => true,
        }
    }

    /// Creates an AuthConfig for Dropbox (Bring-your-own app key).
    ///
    /// Dropbox is a public client + PKCE flow, so `client_secret` is not sent (when `client_secret`
    /// is `None`, `OAuthTokenProvider` takes the PKCE route that does not send a secret).
    ///
    /// NextFiler does not bundle an app key for Dropbox. If `client_id` is unset, an empty string,
    /// or only whitespace, it is left empty as "unconfigured", and [`AuthConfig::is_ready`] returns
    /// `false` (#2821). It used to fall to `DEFAULT_CLIENT_ID`, but that is the Microsoft app
    /// registration GUID, and Dropbox rejects it with `unknown_client_id` (measured on 2026-10-27).
    pub fn from_dropbox_config(db: &Option<super::config::DropboxConfig>) -> Self {
        Self {
            client_id: normalize_optional(&db.as_ref().and_then(|c| c.client_id.clone()))
                .unwrap_or_default(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: DROPBOX_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::Dropbox,
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            client_id: DEFAULT_CLIENT_ID.to_string(),
            client_secret: None,
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            scopes: MICROSOFT_BUSINESS_SCOPES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            service_type: ServiceType::SharePoint,
        }
    }
}

/// What `Debug` prints in place of a secret value (#2888).
pub(crate) const REDACTED: &str = "<redacted>";

/// An access token (independent of the method)
///
/// `Debug` is implemented by hand so that the tokens are redacted (#2888).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    #[serde(with = "system_time_serde")]
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    #[serde(default)]
    pub organization_name: Option<String>,
}

impl AuthToken {
    pub fn is_expired(&self) -> bool {
        match self.expires_at {
            Some(exp) => SystemTime::now() >= exp,
            None => true,
        }
    }

    /// True if it is within 10 minutes of the expiry (refresh recommended)
    pub fn needs_refresh(&self) -> bool {
        match self.expires_at {
            Some(exp) => {
                let margin = Duration::from_secs(600); // 10-minute margin (for the 60-minute SP token lifetime)
                SystemTime::now() + margin >= exp
            }
            None => true,
        }
    }
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let AuthToken {
            access_token: _,
            refresh_token,
            expires_at,
            user_display_name,
            user_email,
            organization_name,
        } = self;
        f.debug_struct("AuthToken")
            .field("access_token", &REDACTED)
            .field("refresh_token", &refresh_token.as_ref().map(|_| REDACTED))
            .field("expires_at", expires_at)
            .field("user_display_name", user_display_name)
            .field("user_email", user_email)
            .field("organization_name", organization_name)
            .finish()
    }
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let AuthConfig {
            client_id,
            client_secret,
            tenant_id,
            scopes,
            service_type,
        } = self;
        f.debug_struct("AuthConfig")
            .field("client_id", client_id)
            .field("client_secret", &client_secret.as_ref().map(|_| REDACTED))
            .field("tenant_id", tenant_id)
            .field("scopes", scopes)
            .field("service_type", service_type)
            .finish()
    }
}

/// Token provider trait (independent of the method)
pub trait AuthTokenProvider: Send + Sync {
    /// Interactive sign-in (launching a browser, etc.)
    fn login(
        &self,
        config: &AuthConfig,
        parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError>;
    /// Renewal by a refresh token
    fn refresh(&self, config: &AuthConfig, refresh_token: &str) -> Result<AuthToken, RefreshError>;
}

/// Why a refresh failed: whether the stored token is known to be dead (#3167), and whether the
/// token endpoint was reached at all (#3173).
///
/// Only [`Rejected`](Self::Rejected) justifies deleting the stored token: anything else may leave
/// the refresh token valid, and deleting it would force a new sign-in. Only
/// [`Unavailable`](Self::Unavailable) justifies keeping a running session: the endpoint was not
/// reached, or said it is temporarily unable to answer, so trying again later may succeed. A
/// [`Declined`](Self::Declined) refresh is between the two: the endpoint answered with another
/// refusal (`interaction_required`, `invalid_scope`, ...) that retrying will not cure, so a running
/// session ends and the user signs in again, while the stored token is kept.
#[derive(Debug)]
pub enum RefreshError {
    /// The token endpoint definitively refused the refresh token itself (OAuth `invalid_grant`).
    /// A refusal of the client (`invalid_client` / `unauthorized_client`) is
    /// [`Declined`](Self::Declined): the refresh token may work once the client is put right.
    Rejected(AppError),
    /// The token endpoint answered with an error that is neither a definitive refusal nor a
    /// temporary one; retrying the same request will not succeed (#3173).
    Declined(AppError),
    /// The refresh could not reach the token endpoint, or the endpoint is temporarily unable to
    /// answer (a send failure, a timeout, a 5xx or 429, `temporarily_unavailable`, a body that is
    /// not the endpoint's JSON); the same request may succeed later.
    Unavailable(AppError),
}

impl RefreshError {
    /// Whether the server definitively refused the refresh (the stored token is dead).
    pub fn is_rejected(&self) -> bool {
        matches!(self, Self::Rejected(_))
    }

    /// Whether the same refresh may succeed later (a running session is kept, #3173).
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    /// The error itself, for the callers that do not depend on the classification.
    pub fn into_app_error(self) -> AppError {
        match self {
            Self::Rejected(e) | Self::Declined(e) | Self::Unavailable(e) => e,
        }
    }
}

impl fmt::Display for RefreshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(e) => write!(f, "rejected: {e}"),
            Self::Declined(e) => write!(f, "declined: {e}"),
            Self::Unavailable(e) => write!(f, "unavailable: {e}"),
        }
    }
}

/// Token persistence trait (independent of the method)
pub trait TokenStorage: Send + Sync {
    fn save(&self, token: &AuthToken) -> Result<(), AppError>;
    fn load(&self) -> Result<Option<AuthToken>, AppError>;
    fn clear(&self) -> Result<(), AppError>;

    /// Clears the storage **only while the stored token satisfies `still`**, and says whether it
    /// did (#3174, #3187). For a token the server refused — a refresh token the endpoint refused,
    /// or an access token that cannot be renewed: the storage may be shared with other instances,
    /// and one of them may have stored a working token meanwhile.
    ///
    /// The default checks and clears without excluding a concurrent [`save`](Self::save); a
    /// storage shared across processes overrides it to run both under one lock with `save`.
    fn clear_if(&self, still: &dyn Fn(&AuthToken) -> bool) -> Result<bool, AppError> {
        let holds = self.load()?.is_some_and(|t| still(&t));
        if holds {
            self.clear()?;
        }
        Ok(holds)
    }

    /// Clears the storage while the stored token still satisfies `still`, **without waiting** for
    /// another instance that holds the storage, and says whether it did (#3174 review). For the
    /// restore at startup, which runs before the first window: a dead token left there is cleared
    /// at a later startup instead of holding this one up.
    ///
    /// The default never waits (it has nothing to wait for); a storage shared across processes
    /// overrides it to give up when its lock is taken.
    fn clear_if_unlocked(&self, still: &dyn Fn(&AuthToken) -> bool) -> Result<bool, AppError> {
        let holds = self.load()?.is_some_and(|t| still(&t));
        if holds {
            self.clear()?;
        }
        Ok(holds)
    }

    /// Clears the storage and runs `then` **before anything else can write it** (#3181 review):
    /// a storage shared across processes runs `then` under the lock every save takes, so no
    /// other instance's save lands between the clear and `then`. For the sign-out's clear, which
    /// marks itself done in `then`: the exit reads the storage and then asks whether the clear
    /// is done, and a token another instance stored after the clear must find it done.
    ///
    /// `then` runs only when the clear succeeded. The default clears and then runs it: a storage
    /// that lives only in this process has no other writer.
    fn clear_and_then(&self, then: &dyn Fn()) -> Result<(), AppError> {
        self.clear()?;
        then();
        Ok(())
    }

    /// Records, **without waiting** for another instance that holds the storage, that the tokens
    /// whose access tokens are `access_tokens` were signed out but not yet cleared (#3181
    /// review), replacing any earlier record. For the exit, when sign-out clears are still
    /// waiting for the storage: the restore at the next startup then leaves those tokens out
    /// ([`is_signed_out`](Self::is_signed_out)).
    ///
    /// The default keeps nothing: a storage that only lives in this process goes with it.
    fn mark_signed_out(&self, _access_tokens: &[String]) -> Result<(), AppError> {
        Ok(())
    }

    /// Whether `token` is one [`mark_signed_out`](Self::mark_signed_out) recorded. Every
    /// sign-in and refresh issues a new access token, so a token another instance stored since
    /// — its refresh, or a new sign-in — is not.
    fn is_signed_out(&self, _token: &AuthToken) -> bool {
        false
    }

    /// Drops the record of [`mark_signed_out`](Self::mark_signed_out), once the token it names is
    /// cleared or has been replaced.
    fn forget_sign_out(&self) {}
}

mod system_time_serde {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S>(time: &Option<SystemTime>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match time {
            Some(t) => {
                let duration = t.duration_since(UNIX_EPOCH).unwrap_or_default();
                serializer.serialize_some(&duration.as_secs())
            }
            None => serializer.serialize_none(),
        }
    }

    /// An expiry that a `SystemTime` cannot hold (past the year 30828 on Windows) is read as no
    /// expiry, which counts as expired: the next use refreshes the token, and one without a
    /// refresh token needs a new sign-in. The plain addition panics there (#3448).
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<SystemTime>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt: Option<u64> = Option::deserialize(deserializer)?;
        Ok(opt.and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{OneDriveConfig, SharePointConfig};

    #[test]
    fn test_auth_token_debug_redacts_tokens() {
        let token = AuthToken {
            access_token: "access-secret-value".to_string(),
            refresh_token: Some("refresh-secret-value".to_string()),
            expires_at: None,
            user_display_name: Some("Alice".to_string()),
            user_email: Some("alice@example.com".to_string()),
            organization_name: None,
        };
        for out in [format!("{token:?}"), format!("{token:#?}")] {
            assert!(!out.contains("access-secret-value"), "{out}");
            assert!(!out.contains("refresh-secret-value"), "{out}");
            assert!(out.contains(REDACTED), "{out}");
            assert!(out.contains("alice@example.com"), "{out}");
        }
    }

    /// A stored expiry that a `SystemTime` cannot hold counts as expired, so the next use
    /// refreshes the token; the rest of the token is still read (#3448). It used to panic.
    #[test]
    fn a_stored_expiry_past_the_system_time_limit_counts_as_expired() {
        let load = |secs: u64| -> AuthToken {
            serde_json::from_str(&format!(
                r#"{{"access_token":"a","refresh_token":"r","expires_at":{secs},
                     "user_display_name":null,"user_email":null}}"#
            ))
            .expect("the token is readable")
        };
        // The last whole second a `SystemTime` holds on Windows (30828-09-14).
        const LAST_SECS: u64 = 910_692_730_085;
        let last = load(LAST_SECS);
        assert_eq!(
            last.expires_at,
            UNIX_EPOCH.checked_add(Duration::from_secs(LAST_SECS))
        );
        assert!(!last.is_expired());
        assert!(!last.needs_refresh());
        for secs in [LAST_SECS + 1, u64::MAX] {
            let token = load(secs);
            assert_eq!(token.expires_at, None, "{secs}");
            assert!(token.is_expired() && token.needs_refresh(), "{secs}");
            assert_eq!(token.refresh_token.as_deref(), Some("r"), "{secs}");
        }
    }

    #[test]
    fn test_auth_config_debug_redacts_client_secret() {
        let config = AuthConfig::for_box(
            Some("box-client-id".to_string()),
            Some("box-secret-value".to_string()),
        );
        for out in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(!out.contains("box-secret-value"), "{out}");
            assert!(out.contains(REDACTED), "{out}");
            assert!(out.contains("box-client-id"), "{out}");
        }

        let unset = AuthConfig::for_box(Some("box-client-id".to_string()), None);
        let out = format!("{unset:?}");
        assert!(out.contains("client_secret: None"), "{out}");
        assert!(!out.contains(REDACTED), "{out}");
    }

    #[test]
    fn test_service_type_default_is_sharepoint() {
        assert_eq!(ServiceType::default(), ServiceType::SharePoint);
    }

    #[test]
    fn test_auth_config_default_is_sharepoint() {
        let config = AuthConfig::default();
        assert_eq!(config.service_type, ServiceType::SharePoint);
        // The default is MICROSOFT_BUSINESS_SCOPES (SharePoint + OneDrive Business combined)
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_microsoft_business_config_none() {
        let config = AuthConfig::from_microsoft_business_config(&None);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
        // Includes the scopes of both services
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_microsoft_business_config_some() {
        let sp = Some(SharePointConfig {
            client_id: Some("mb-client".to_string()),
            tenant_id: Some("mb-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_microsoft_business_config(&sp);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, "mb-client");
        assert_eq!(config.tenant_id, "mb-tenant");
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "offline_access"));
    }

    #[test]
    fn test_from_sharepoint_config_none() {
        let config = AuthConfig::from_sharepoint_config(&None);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }

    #[test]
    fn test_from_sharepoint_config_some() {
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("sp-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, "sp-client");
        assert_eq!(config.tenant_id, "sp-tenant");
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_business_config_none() {
        let config = AuthConfig::from_onedrive_business_config(&None);
        assert_eq!(config.service_type, ServiceType::OneDriveBusiness);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert_ne!(config.tenant_id, "consumers");
    }

    #[test]
    fn test_from_onedrive_business_config_some() {
        let od = Some(OneDriveConfig {
            client_id: Some("od-client".to_string()),
            tenant_id: Some("od-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_business_config(&od);
        assert_eq!(config.service_type, ServiceType::OneDriveBusiness);
        assert_eq!(config.client_id, "od-client");
        assert_eq!(config.tenant_id, "od-tenant");
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_personal_config_none() {
        let config = AuthConfig::from_onedrive_personal_config(&None);
        assert_eq!(config.service_type, ServiceType::OneDrivePersonal);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite"));
        assert!(config.scopes.iter().any(|s| s == "User.Read"));
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
    }

    #[test]
    fn test_onedrive_personal_scopes_are_graph_scopes() {
        let config = AuthConfig::from_onedrive_personal_config(&None);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite"));
        assert!(config.scopes.iter().any(|s| s == "User.Read"));
        assert!(config.scopes.iter().any(|s| s == "offline_access"));
        // Business-only scopes are not included
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_personal_config_ignores_tenant_id() {
        // MSA ignores the tenant_id of OneDriveConfig and uses "consumers"
        let od = Some(OneDriveConfig {
            client_id: Some("msa-client".to_string()),
            tenant_id: Some("should-be-ignored".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_personal_config(&od);
        assert_eq!(config.service_type, ServiceType::OneDrivePersonal);
        assert_eq!(config.client_id, "msa-client");
        assert_ne!(config.tenant_id, "should-be-ignored");
    }

    /// The Dropbox scopes are requested **including the resolution of shared links** (#1806).
    ///
    /// If `sharing.read` is dropped, `sharing/get_shared_link_metadata` returns 401, and shared
    /// links stay stopped at "the authentication has expired" however many times the user signs in
    /// again — only the scopes requested in the authorization request are granted, so the cause
    /// cannot be traced from the symptom.
    #[test]
    fn dropbox_scopes_cover_reading_writing_and_shared_links() {
        let config = AuthConfig::from_dropbox_config(&None);
        for scope in [
            "files.content.read",
            "files.content.write",
            "files.metadata.read",
            "sharing.read",
        ] {
            assert!(
                config.scopes.iter().any(|s| s == scope),
                "the Dropbox scopes need {scope}"
            );
        }
    }

    /// A Dropbox without an app key written becomes "unconfigured" (#2821). `DEFAULT_CLIENT_ID` is
    /// the Microsoft app registration GUID, and Dropbox rejects it with `unknown_client_id`, so
    /// falling to it only shows a Dropbox error in the browser and no unconfigured guidance.
    #[test]
    fn test_from_dropbox_config_without_client_id_is_not_ready() {
        let section_without_key = Some(crate::domain::config::DropboxConfig {
            client_id: None,
            enabled: Some(true),
        });
        for (name, db) in [("no section", None), ("no key", section_without_key)] {
            let config = AuthConfig::from_dropbox_config(&db);
            assert_eq!(config.service_type, ServiceType::Dropbox, "{name}");
            assert!(config.client_id.is_empty(), "{name}");
            assert_ne!(config.client_id, DEFAULT_CLIENT_ID, "{name}");
            assert!(!config.is_ready(), "{name}");
            // client_secret is never sent because this is a PKCE flow
            assert_eq!(config.client_secret, None, "{name}");
        }
    }

    #[test]
    fn test_from_dropbox_config_uses_configured_client_id_without_secret() {
        let db = Some(crate::domain::config::DropboxConfig {
            client_id: Some("db-app-key".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_dropbox_config(&db);
        assert_eq!(config.client_id, "db-app-key");
        // Even if an app key is specified in config, no secret is held (PKCE)
        assert_eq!(config.client_secret, None);
        // Sign-in can start with the app key alone, without a secret
        assert!(config.is_ready());
        assert!(config.scopes.iter().any(|s| s == "files.content.read"));
    }

    #[test]
    fn test_from_dropbox_config_trims_configured_client_id() {
        let db = Some(crate::domain::config::DropboxConfig {
            client_id: Some("  db-app-key  ".to_string()),
            enabled: None,
        });
        assert_eq!(AuthConfig::from_dropbox_config(&db).client_id, "db-app-key");
    }

    /// Pins the resolution result of an empty string or whitespace only, on every route that reads
    /// `client_id` from config (#2819). Services that work with the default client_id fall to
    /// `DEFAULT_CLIENT_ID`, and the BYO ones (GD / Box / Dropbox) fall to unconfigured (Dropbox was
    /// moved to the BYO side in #2821).
    #[test]
    fn test_blank_client_id_resolves_per_provider() {
        for blank in ["", "   "] {
            let id = || Some(blank.to_string());
            let sp = Some(SharePointConfig {
                client_id: id(),
                tenant_id: None,
                enabled: None,
            });
            let od = Some(OneDriveConfig {
                client_id: id(),
                tenant_id: None,
                enabled: None,
            });
            let db = Some(crate::domain::config::DropboxConfig {
                client_id: id(),
                enabled: None,
            });
            for (name, config) in [
                ("sharepoint", AuthConfig::from_sharepoint_config(&sp)),
                (
                    "microsoft_business",
                    AuthConfig::from_microsoft_business_config(&sp),
                ),
                (
                    "onedrive_business",
                    AuthConfig::from_onedrive_business_config(&od),
                ),
                (
                    "onedrive_personal",
                    AuthConfig::from_onedrive_personal_config(&od),
                ),
            ] {
                assert_eq!(config.client_id, DEFAULT_CLIENT_ID, "{name} / {blank:?}");
            }
            for (name, config) in [
                (
                    "google_drive",
                    AuthConfig::for_google_drive(id(), Some("s".to_string())),
                ),
                ("box", AuthConfig::for_box(id(), Some("s".to_string()))),
                ("dropbox", AuthConfig::from_dropbox_config(&db)),
            ] {
                assert!(config.client_id.is_empty(), "{name} / {blank:?}");
                assert!(!config.is_ready(), "{name} / {blank:?}");
            }
        }
    }

    #[test]
    fn test_for_google_drive_with_credentials_is_ready() {
        let config = AuthConfig::for_google_drive(
            Some("gd-client".to_string()),
            Some("gd-secret".to_string()),
        );
        assert_eq!(config.service_type, ServiceType::GoogleDrive);
        assert_eq!(config.client_id, "gd-client");
        assert_eq!(config.client_secret, Some("gd-secret".to_string()));
        assert!(config.is_ready());
        // Google requires a secret for the token exchange, and scopes include drive
        assert!(
            config
                .scopes
                .iter()
                .any(|s| s == "https://www.googleapis.com/auth/drive")
        );
    }

    #[test]
    fn test_for_google_drive_missing_secret_is_not_ready() {
        let config = AuthConfig::for_google_drive(Some("gd-client".to_string()), None);
        assert_eq!(config.client_id, "gd-client");
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_google_drive_missing_client_id_is_not_ready() {
        let config = AuthConfig::for_google_drive(None, Some("gd-secret".to_string()));
        // Does not fall back to the MS DEFAULT_CLIENT_ID
        assert!(config.client_id.is_empty());
        assert_ne!(config.client_id, DEFAULT_CLIENT_ID);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_google_drive_blank_values_are_unconfigured() {
        let config = AuthConfig::for_google_drive(Some("   ".to_string()), Some("".to_string()));
        assert!(config.client_id.is_empty());
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_with_credentials_is_ready() {
        let config = AuthConfig::for_box(
            Some("box-client".to_string()),
            Some("box-secret".to_string()),
        );
        assert_eq!(config.service_type, ServiceType::Box);
        assert_eq!(config.client_id, "box-client");
        assert_eq!(config.client_secret, Some("box-secret".to_string()));
        assert!(config.is_ready());
        assert!(config.scopes.iter().any(|s| s == "root_readwrite"));
    }

    #[test]
    fn test_for_box_missing_secret_is_not_ready() {
        let config = AuthConfig::for_box(Some("box-client".to_string()), None);
        assert_eq!(config.client_id, "box-client");
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_missing_client_id_is_not_ready() {
        let config = AuthConfig::for_box(None, Some("box-secret".to_string()));
        // Does not fall back to the MS DEFAULT_CLIENT_ID
        assert!(config.client_id.is_empty());
        assert_ne!(config.client_id, DEFAULT_CLIENT_ID);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_blank_values_are_unconfigured() {
        let config = AuthConfig::for_box(Some("   ".to_string()), Some("".to_string()));
        assert!(config.client_id.is_empty());
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_box_tenant_segment_is_empty() {
        let config = AuthConfig::for_box(Some("c".to_string()), Some("s".to_string()));
        assert_eq!(config.tenant_segment().unwrap(), "");
    }

    #[test]
    fn test_non_google_service_is_always_ready() {
        // SharePoint and the like work with DEFAULT_CLIENT_ID + PKCE, so they are always ready
        let config = AuthConfig::from_sharepoint_config(&None);
        assert!(config.is_ready());
    }

    #[test]
    fn test_tenant_segment_sharepoint_uses_tenant_id() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "contoso".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        assert_eq!(config.tenant_segment().unwrap(), "contoso");
    }

    #[test]
    fn test_tenant_segment_onedrive_business_uses_tenant_id() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "mybiz".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };
        assert_eq!(config.tenant_segment().unwrap(), "mybiz");
    }

    #[test]
    fn test_tenant_segment_onedrive_personal_uses_consumers() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(config.tenant_segment().unwrap(), "consumers");
    }

    #[test]
    fn test_normalize_optional_blank_is_none() {
        assert_eq!(normalize_optional(&None), None);
        assert_eq!(normalize_optional(&Some("".to_string())), None);
        assert_eq!(normalize_optional(&Some("   ".to_string())), None);
        assert_eq!(
            normalize_optional(&Some("  contoso  ".to_string())),
            Some("contoso".to_string())
        );
    }

    #[test]
    fn test_sharepoint_blank_tenant_falls_back_to_common() {
        // Even if tenant_id = "" is left after a past GUID was erased, it falls to common
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.tenant_segment().unwrap(), "common");
    }

    #[test]
    fn test_sharepoint_whitespace_tenant_falls_back_to_common() {
        let sp = Some(SharePointConfig {
            client_id: None,
            tenant_id: Some("   ".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }

    #[test]
    fn test_sharepoint_specific_tenant_passes_through() {
        // When a specific tenant GUID is set, it is used as is as multi-tenant
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("11111111-2222-3333-4444-555555555555".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(
            config.tenant_segment().unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );
    }

    #[test]
    fn test_onedrive_business_blank_tenant_falls_back_to_common() {
        let od = Some(OneDriveConfig {
            client_id: Some("od-client".to_string()),
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_business_config(&od);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
    }

    #[test]
    fn test_microsoft_business_blank_tenant_falls_back_to_common() {
        let sp = Some(SharePointConfig {
            client_id: None,
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_microsoft_business_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }

    fn with_tenant(service_type: ServiceType, tenant_id: &str) -> AuthConfig {
        AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: tenant_id.to_string(),
            scopes: vec![],
            service_type,
        }
    }

    fn tenant_error_naming(key: &str) -> AppError {
        AppError::AuthenticationError(crate::domain::error::ErrorDetail::key_with(
            "error-detail-tenant-id-invalid",
            vec![("key", key.to_string())],
        ))
    }

    /// A tenant id that would change the meaning of the sign-in URL is refused with an error
    /// naming its config key, instead of being put into the path (#3298).
    #[test]
    fn a_tenant_id_that_would_change_the_url_is_refused() {
        for tenant in INVALID_TENANT_IDS {
            let error = with_tenant(ServiceType::SharePoint, tenant)
                .tenant_segment()
                .expect_err(tenant);
            assert_eq!(
                format!("{error:?}"),
                format!("{:?}", tenant_error_naming("[sharepoint] tenant_id")),
                "{tenant:?}"
            );
        }
    }

    #[test]
    fn the_tenant_id_of_onedrive_business_is_named_by_its_own_key() {
        let error = with_tenant(ServiceType::OneDriveBusiness, "a/b")
            .tenant_segment()
            .unwrap_err();
        assert_eq!(
            format!("{error:?}"),
            format!("{:?}", tenant_error_naming("[onedrive] tenant_id"))
        );
    }

    #[test]
    fn well_formed_tenant_ids_are_accepted_unchanged() {
        for service_type in [ServiceType::SharePoint, ServiceType::OneDriveBusiness] {
            for tenant in VALID_TENANT_IDS {
                assert_eq!(
                    with_tenant(service_type, tenant).tenant_segment().unwrap(),
                    *tenant
                );
            }
        }
    }
}
