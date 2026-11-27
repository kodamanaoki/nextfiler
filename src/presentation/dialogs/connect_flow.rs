//! The connection establishment flow of the connection file systems (SFTP / FTP / WebDAV / S3 /
//! Seafile / MEGA).
//!
//! It covers "show the connection dialog → confirm TOFU → pre-verify the credentials → persist
//! and create the FS", and **does not navigate**. The destination is returned as a
//! [`ConnectOutcome`], and where to open it (or whether to open it at all) is up to the caller.
//!
//! There are two callers (#1329):
//!
//! - A menu / command (`sftp-connect`, …) → moves to the returned [`VirtualPath`]
//! - "New" and "Edit" of the connection management dialog → they call it from inside a modal
//!   loop, so they cannot touch `WindowState`
//!
//! For that reason this module does not depend on `WindowState`; it takes only the connection
//! holders and an HWND / HFONT.

use std::sync::Arc;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cert_tofu::{CapturedCert, CertStatus, TrustRecord};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::json_file::StoreLoadProblem;
use crate::infrastructure::mega_filesystem::{LoginOutcome as MegaLoginOutcome, MegaConnections};
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::{LoginOutcome, SeafileConnections};
use crate::infrastructure::sftp_filesystem::{HostKeyStatus, SftpConnections};
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::ftp_connect_dialog::FtpConnectDialog;
use crate::presentation::dialogs::mega_connect_dialog::{MegaConnectDialog, MegaConnectResult};
use crate::presentation::dialogs::s3_connect_dialog::S3ConnectDialog;
use crate::presentation::dialogs::seafile_connect_dialog::{
    SeafileConnectDialog, SeafileConnectResult,
};
use crate::presentation::dialogs::sftp_connect_dialog::SftpConnectDialog;
use crate::presentation::dialogs::webdav_connect_dialog::WebDavConnectDialog;

/// The protocol handled by the connection establishment flow.
///
/// It is an enum rather than a scheme string because one connection dialog handles two schemes,
/// as with `ftp` / `ftps` (whether TLS is used is a check box in the dialog).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    Sftp,
    /// Both `ftp://` and `ftps://`.
    Ftp,
    /// Both `webdav://` and `davs://`.
    WebDav,
    /// Both `s3://` and `s3http://`.
    S3,
    /// Both `seafile://` and `seafilehttp://`.
    Seafile,
    /// `mega://`.
    Mega,
}

impl ConnectionKind {
    /// Decides from the scheme of a saved profile which connection dialog to open for editing.
    /// A scheme that is not a connection file system (such as `smb`) gives `None`.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        match scheme.to_ascii_lowercase().as_str() {
            "sftp" => Some(Self::Sftp),
            "ftp" | "ftps" => Some(Self::Ftp),
            "webdav" | "davs" => Some(Self::WebDav),
            "s3" | "s3http" => Some(Self::S3),
            "seafile" | "seafilehttp" => Some(Self::Seafile),
            "mega" => Some(Self::Mega),
            _ => None,
        }
    }
}

/// The result of establishing a connection.
pub struct ConnectOutcome {
    /// The root of the destination (the caller navigates here).
    pub vpath: VirtualPath,
    /// The endpoint profile that was actually persisted.
    ///
    /// Used to decide whether an edit changed the destination itself
    /// ([`ConnectionManagerService::forget_replaced`](crate::application::connection_manager_service::ConnectionManagerService::forget_replaced)).
    /// The rule for identity has a single source: the `endpoint_profile` of each holder.
    pub profile: ConnectionProfile,
}

/// Returns the endpoint profile of the connection that the displayed path points to. `None` for
/// anything but a connection file system.
///
/// Used to decide "is this pane on a connection that was deleted" (#1329). Building the identity
/// is left to the `endpoint_profile` of each holder, and the **rule is not copied here** (copying
/// it drifts for an identity that includes even the access key ID, as in S3).
pub fn endpoint_profile_of(vpath: &VirtualPath) -> Option<ConnectionProfile> {
    match vpath {
        VirtualPath::Sftp {
            host, port, user, ..
        } => Some(crate::infrastructure::sftp_filesystem::endpoint_profile(
            host, *port, user,
        )),
        VirtualPath::Ftp {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::ftp_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::WebDav {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::webdav_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::S3 {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::s3_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::Seafile {
            host,
            port,
            user,
            secure,
            ..
        } => Some(crate::infrastructure::seafile_filesystem::endpoint_profile(
            host, *port, user, *secure,
        )),
        VirtualPath::Mega { user, .. } => Some(
            crate::infrastructure::mega_filesystem::endpoint_profile(user),
        ),
        _ => None,
    }
}

/// The bundle of connection holders for all protocols. It holds `Arc`s so that the connection
/// management dialog can keep it as `Rc` state, and a `clone` costs only a reference count
/// increment.
#[derive(Clone)]
pub struct ConnectionHolders {
    pub sftp: Arc<SftpConnections>,
    pub ftp: Arc<FtpConnections>,
    pub webdav: Arc<WebDavConnections>,
    pub s3: Arc<S3Connections>,
    pub seafile: Arc<SeafileConnections>,
    pub mega: Arc<MegaConnections>,
}

/// Extracts the initial values of a connection dialog from a saved profile.
///
/// **Only the items stored in the profile can be filled in.** Values that are not part of the
/// connection identity (the start path of WebDAV, the start bucket of S3) are not stored in the
/// first place, so even when editing they stay empty and take the default of each dialog.
struct Prefill<'a> {
    host: Option<&'a str>,
    port: Option<u16>,
    user: Option<&'a str>,
    /// `Some(true)` for a scheme that uses TLS (`ftps` / `davs` / `s3`).
    secure: Option<bool>,
}

impl<'a> Prefill<'a> {
    fn none() -> Self {
        Self {
            host: None,
            port: None,
            user: None,
            secure: None,
        }
    }

    fn from_profile(profile: &'a ConnectionProfile) -> Self {
        let scheme = profile.scheme.to_ascii_lowercase();
        Self {
            host: Some(profile.host.as_str()),
            port: profile.port,
            user: profile.username.as_deref(),
            secure: Some(matches!(
                scheme.as_str(),
                "ftps" | "davs" | "s3" | "seafile"
            )),
        }
    }
}

pub struct ConnectFlow;

impl ConnectFlow {
    /// Runs the connection flow for the given protocol.
    ///
    /// Passing `previous` means editing (the saved values go in as initial values); `None` means a
    /// new connection. On cancel or failure it returns `None` (a failure is shown in a message box
    /// inside the flow).
    pub fn connect(
        parent: HWND,
        h_font: HFONT,
        holders: &ConnectionHolders,
        kind: ConnectionKind,
        previous: Option<&ConnectionProfile>,
    ) -> Option<ConnectOutcome> {
        let prefill = match previous {
            Some(profile) => Prefill::from_profile(profile),
            None => Prefill::none(),
        };
        match kind {
            ConnectionKind::Sftp => Self::connect_sftp(
                parent,
                h_font,
                &holders.sftp,
                prefill.host,
                prefill.port,
                prefill.user,
            ),
            ConnectionKind::Ftp => Self::connect_ftp(
                parent,
                h_font,
                &holders.ftp,
                prefill.host,
                prefill.port,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::WebDav => Self::connect_webdav(
                parent,
                h_font,
                &holders.webdav,
                prefill.host,
                prefill.port,
                None,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::S3 => Self::connect_s3(
                parent,
                h_font,
                &holders.s3,
                prefill.host,
                prefill.port,
                None,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::Seafile => Self::connect_seafile(
                parent,
                h_font,
                &holders.seafile,
                prefill.host,
                prefill.port,
                prefill.user,
                prefill.secure,
            ),
            ConnectionKind::Mega => Self::connect_mega(parent, h_font, &holders.mega, prefill.user),
        }
    }

    /// SFTP: connection dialog → host key TOFU → pre-verify the credentials → persist + create
    /// the FS.
    pub fn connect_sftp(
        parent: HWND,
        h_font: HFONT,
        connections: &SftpConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) -> Option<ConnectOutcome> {
        let result =
            SftpConnectDialog::show(parent, h_font, initial_host, initial_port, initial_user)?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("sftp-connect-error-title"),
                &crate::fl!(
                    "sftp-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // Host key TOFU: obtain the key before authentication and, if it is unknown or does not
        // match, ask whether to accept it.
        match connections.probe_host_key(&result.host, result.port) {
            Ok(captured) => {
                let accept = match &captured.status {
                    HostKeyStatus::Match => true,
                    HostKeyStatus::New => confirm_first_use(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        crate::fl!(
                            "sftp-tofu-unknown-host",
                            host = result.host.clone(),
                            fingerprint = captured.fingerprint.clone()
                        ),
                        connections.known_hosts().load_problem().as_ref(),
                        false,
                    ),
                    HostKeyStatus::Mismatch { stored } => DialogHelper::confirm_yes_no_default_no(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        &crate::fl!(
                            "sftp-tofu-mismatch",
                            host = result.host.clone(),
                            stored = stored.clone(),
                            fingerprint = captured.fingerprint.clone()
                        ),
                    ),
                };
                if !accept {
                    return None;
                }
                if !matches!(captured.status, HostKeyStatus::Match)
                    && let Err(e) =
                        connections.trust_host_key(&result.host, result.port, &captured.fingerprint)
                {
                    log::error!("Failed to record SFTP host key: {}", e);
                    // Even if it cannot be saved, trust it for this session only and continue
                    // connecting (#2876). Trust it before the notification's modal loop (so that
                    // a reconnect in the meantime is not dropped by Strict).
                    connections.known_hosts().trust_for_session(
                        &result.host,
                        result.port,
                        &captured.fingerprint,
                    );
                    notify_trust_not_saved(
                        parent,
                        &crate::fl!("sftp-tofu-title"),
                        TrustTarget::HostKey,
                        &e,
                        connections.known_hosts().load_problem().as_ref(),
                        true,
                    );
                }
            }
            Err(e) => {
                show_error(&e);
                return None;
            }
        }

        // Pre-verify the credentials (actually go through connection and authentication). If wrong
        // credentials were registered as they are, the lazily connecting FS would fail only in the
        // first background listing, by which time they may already be saved with DPAPI and cached.
        // Check first here and, on failure, show the error and avoid saving and caching.
        if let Err(e) =
            connections.probe_auth(&result.host, result.port, &result.user, &result.credential)
        {
            show_error(&e);
            return None;
        }

        // Persist the credentials, then create and cache the FS (the real connection is deferred
        // until the first listing).
        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::sftp_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
            ),
            vpath: VirtualPath::Sftp {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
            },
        })
    }

    /// FTP / FTPS: connection dialog → (for FTPS, certificate TOFU) → pre-verify the credentials
    /// → persist + create the FS.
    pub fn connect_ftp(
        parent: HWND,
        h_font: HFONT,
        connections: &FtpConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = FtpConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_user,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("ftp-connect-error-title"),
                &crate::fl!(
                    "ftp-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // Certificate TOFU for FTPS only: obtain the certificate before authentication and, if it
        // is unknown or does not match, ask whether to accept it.
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    // A certificate Windows verifies for this host name is accepted without a
                    // prompt. It is still recorded here, so a later switch to one Windows cannot
                    // verify is reported as a change (#3223).
                    let (subject, issuer) = cert_names(&captured);
                    let accept = captured.accepted_without_prompt()
                        || match &captured.status {
                            CertStatus::Match => true,
                            // A record Windows accepted earlier but no longer verifies is asked
                            // like a first use, with No as the default: the user never approved
                            // it.
                            CertStatus::New | CertStatus::AcceptedByWindows => confirm_first_use(
                                parent,
                                &crate::fl!("ftp-tofu-title"),
                                crate::fl!(
                                    "ftp-tofu-unknown-cert",
                                    host = result.host.clone(),
                                    subject = subject.clone(),
                                    issuer = issuer.clone(),
                                    fingerprint = captured.fingerprint.clone()
                                ),
                                connections.trusted_certs().load_problem().as_ref(),
                                matches!(captured.status, CertStatus::AcceptedByWindows),
                            ),
                            CertStatus::Mismatch { stored } => {
                                DialogHelper::confirm_yes_no_default_no(
                                    parent,
                                    &crate::fl!("ftp-tofu-title"),
                                    &crate::fl!(
                                        "ftp-tofu-mismatch",
                                        host = result.host.clone(),
                                        subject = subject.clone(),
                                        issuer = issuer.clone(),
                                        stored = stored.clone(),
                                        fingerprint = captured.fingerprint.clone()
                                    ),
                                )
                            }
                        };
                    if !accept {
                        return None;
                    }
                    match captured.record_after_accept(
                        !connections
                            .trusted_certs()
                            .is_session_only(&result.host, result.port),
                    ) {
                        TrustRecord::Keep => {}
                        TrustRecord::ApprovedByUser => {
                            if let Err(e) = connections.trust_cert(
                                &result.host,
                                result.port,
                                &captured.fingerprint,
                            ) {
                                log::error!("Failed to record FTPS certificate: {}", e);
                                // Even if it cannot be saved, trust it for this session only and
                                // continue connecting (#2876). Trust it before the notification's
                                // modal loop (so that a reconnect in the meantime is not dropped
                                // by Strict).
                                connections.trusted_certs().trust_for_session(
                                    &result.host,
                                    result.port,
                                    &captured.fingerprint,
                                );
                                notify_trust_not_saved(
                                    parent,
                                    &crate::fl!("ftp-tofu-title"),
                                    TrustTarget::Certificate,
                                    &e,
                                    connections.trusted_certs().load_problem().as_ref(),
                                    true,
                                );
                            }
                        }
                        TrustRecord::AcceptedByWindows => {
                            if let Err(e) = connections.trust_cert_accepted_by_windows(
                                &result.host,
                                result.port,
                                &captured.fingerprint,
                            ) {
                                log::error!("Failed to record FTPS certificate: {}", e);
                                // Same as above: trust it for this session only. No prompt was
                                // shown, so the notification is shown even for `NotWritable`.
                                connections
                                    .trusted_certs()
                                    .trust_for_session_accepted_by_windows(
                                        &result.host,
                                        result.port,
                                        &captured.fingerprint,
                                    );
                                notify_trust_not_saved(
                                    parent,
                                    &crate::fl!("ftp-tofu-title"),
                                    TrustTarget::CertificateAcceptedByWindows,
                                    &e,
                                    connections.trusted_certs().load_problem().as_ref(),
                                    false,
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        }

        // Pre-verify the credentials (the same decision as SFTP: avoid saving and caching wrong
        // credentials).
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            &result.credential,
        ) {
            show_error(&e);
            return None;
        }

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::ftp_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
                result.secure,
            ),
            vpath: VirtualPath::Ftp {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
                secure: result.secure,
            },
        })
    }

    /// WebDAV: connection dialog → (for HTTPS, certificate TOFU) → pre-verify the credentials and
    /// the start path → persist + create the FS.
    #[allow(clippy::too_many_arguments)]
    pub fn connect_webdav(
        parent: HWND,
        h_font: HFONT,
        connections: &WebDavConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = WebDavConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_user,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("webdav-connect-error-title"),
                &crate::fl!(
                    "webdav-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // Certificate TOFU for HTTPS only: obtain the certificate before authentication and, if it
        // is unknown or does not match, ask whether to accept it.
        if result.secure {
            match connections.probe_cert(&result.host, result.port) {
                Ok(captured) => {
                    // A certificate Windows verifies for this host name is accepted without a
                    // prompt. It is still recorded here, so a later switch to one Windows cannot
                    // verify is reported as a change (#3223).
                    let (subject, issuer) = cert_names(&captured);
                    let accept = captured.accepted_without_prompt()
                        || match &captured.status {
                            CertStatus::Match => true,
                            // A record Windows accepted earlier but no longer verifies is asked
                            // like a first use, with No as the default: the user never approved
                            // it.
                            CertStatus::New | CertStatus::AcceptedByWindows => confirm_first_use(
                                parent,
                                &crate::fl!("webdav-tofu-title"),
                                crate::fl!(
                                    "webdav-tofu-unknown-cert",
                                    host = result.host.clone(),
                                    subject = subject.clone(),
                                    issuer = issuer.clone(),
                                    fingerprint = captured.fingerprint.clone()
                                ),
                                connections.trusted_certs().load_problem().as_ref(),
                                matches!(captured.status, CertStatus::AcceptedByWindows),
                            ),
                            CertStatus::Mismatch { stored } => {
                                DialogHelper::confirm_yes_no_default_no(
                                    parent,
                                    &crate::fl!("webdav-tofu-title"),
                                    &crate::fl!(
                                        "webdav-tofu-mismatch",
                                        host = result.host.clone(),
                                        subject = subject.clone(),
                                        issuer = issuer.clone(),
                                        stored = stored.clone(),
                                        fingerprint = captured.fingerprint.clone()
                                    ),
                                )
                            }
                        };
                    if !accept {
                        return None;
                    }
                    match captured.record_after_accept(
                        !connections
                            .trusted_certs()
                            .is_session_only(&result.host, result.port),
                    ) {
                        TrustRecord::Keep => {}
                        TrustRecord::ApprovedByUser => {
                            if let Err(e) = connections.trust_cert(
                                &result.host,
                                result.port,
                                &captured.fingerprint,
                            ) {
                                log::error!("Failed to record WebDAV certificate: {}", e);
                                // Even if it cannot be saved, trust it for this session only and
                                // continue connecting (#2876). Trust it before the notification's
                                // modal loop (so that a reconnect in the meantime is not dropped
                                // by Strict).
                                connections.trusted_certs().trust_for_session(
                                    &result.host,
                                    result.port,
                                    &captured.fingerprint,
                                );
                                notify_trust_not_saved(
                                    parent,
                                    &crate::fl!("webdav-tofu-title"),
                                    TrustTarget::Certificate,
                                    &e,
                                    connections.trusted_certs().load_problem().as_ref(),
                                    true,
                                );
                            }
                        }
                        TrustRecord::AcceptedByWindows => {
                            if let Err(e) = connections.trust_cert_accepted_by_windows(
                                &result.host,
                                result.port,
                                &captured.fingerprint,
                            ) {
                                log::error!("Failed to record WebDAV certificate: {}", e);
                                // Same as above: trust it for this session only. No prompt was
                                // shown, so the notification is shown even for `NotWritable`.
                                connections
                                    .trusted_certs()
                                    .trust_for_session_accepted_by_windows(
                                        &result.host,
                                        result.port,
                                        &captured.fingerprint,
                                    );
                                notify_trust_not_saved(
                                    parent,
                                    &crate::fl!("webdav-tofu-title"),
                                    TrustTarget::CertificateAcceptedByWindows,
                                    &e,
                                    connections.trusted_certs().load_problem().as_ref(),
                                    false,
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        }

        // Pre-verify the credentials and the start path (actually go through to PROPFIND).
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            &result.path,
            result.credential.as_ref(),
        ) {
            show_error(&e);
            return None;
        }

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            &result.user,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::webdav_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &result.user,
                result.secure,
            ),
            vpath: VirtualPath::WebDav {
                host: result.host,
                port: result.port,
                user: result.user,
                path: result.path,
                secure: result.secure,
            },
        })
    }

    /// S3 / S3-compatible: connection dialog → pre-verify the credentials → persist + create the
    /// FS.
    ///
    /// There are two differences from WebDAV:
    ///
    /// - **There is no certificate TOFU.** The targets are services whose certificates come from
    ///   a public CA (AWS / Wasabi / R2), so verification is left to the normal check, and a
    ///   self-signed development server uses plain `s3http://`.
    /// - **The access key ID is carried in the [`VirtualPath`].** So that the same endpoint can
    ///   be used with several accounts (part of the connection identity).
    #[allow(clippy::too_many_arguments)]
    pub fn connect_s3(
        parent: HWND,
        h_font: HFONT,
        connections: &S3Connections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let result = S3ConnectDialog::show(
            parent,
            h_font,
            initial_host,
            initial_port,
            initial_path,
            initial_access_key_id,
            initial_secure,
        )?;

        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("s3-connect-error-title"),
                &crate::fl!(
                    "s3-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // If the start path contains a bucket, pass it. **Pinning to `ListBuckets` would make it
        // impossible even to register a least-privilege key without `s3:ListAllMyBuckets` (the
        // ordinary configuration that grants permissions only on a specific bucket)** — because
        // that is a different action.
        let probe_bucket = probe_bucket_from_path(&result.path);
        if let Err(e) = connections.probe_auth(
            &result.host,
            result.port,
            result.secure,
            probe_bucket.as_deref(),
            &result.credential,
        ) {
            show_error(&e);
            return None;
        }

        // The identity of S3 includes the access key ID. `register` takes it **from the
        // credentials**, so the returned profile is derived the same way (if it were built from
        // the dialog's `access_key_id` field, then when the two drift apart the cleanup after an
        // edit would go and delete a different connection).
        let access_key_id = result.credential.username().unwrap_or_default().to_string();

        if let Err(e) = connections.register(
            &result.host,
            result.port,
            result.secure,
            result.credential,
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile: crate::infrastructure::s3_filesystem::endpoint_profile(
                &result.host,
                result.port,
                &access_key_id,
                result.secure,
            ),
            vpath: VirtualPath::S3 {
                host: result.host,
                port: result.port,
                user: result.access_key_id,
                path: result.path,
                secure: result.secure,
            },
        })
    }

    /// Seafile: connection dialog → exchange the password for an API token → persist + create the
    /// FS.
    ///
    /// Differences from S3:
    ///
    /// - **Only the token is saved.** The password is merely passed to `login` and is not passed
    ///   to `register` or anywhere else (with two-factor authentication the password cannot be
    ///   reused, and the token is enough).
    /// - **A sign-in rejection or a request for a two-factor authentication code reopens the
    ///   dialog.** The input values (host, port, user, HTTPS) are kept. On a code request the
    ///   **password is also restored** so that the user can continue from the code field. On a
    ///   rejection the password is cleared. Cancel leaves the flow. Any other failure (such as
    ///   being unable to connect) shows a message and gives `None` (the same as S3).
    /// - When the sign-in succeeds the token is already known to be valid, so `probe_auth` is not
    ///   called.
    pub fn connect_seafile(
        parent: HWND,
        h_font: HFONT,
        connections: &SeafileConnections,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<ConnectOutcome> {
        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("seafile-connect-error-title"),
                &crate::fl!(
                    "seafile-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        // The input values, updated each time the dialog is reopened.
        let mut inputs = SeafileReopenInputs {
            host: initial_host.map(str::to_string),
            port: initial_port,
            user: initial_user.map(str::to_string),
            secure: initial_secure,
            password: None,
            save: true,
        };

        let (result, token) = loop {
            let result = SeafileConnectDialog::show(
                parent,
                h_font,
                inputs.host.as_deref(),
                inputs.port,
                inputs.user.as_deref(),
                inputs.secure,
                inputs.password.as_deref(),
                inputs.save,
            )?;
            inputs.carry_over(&result);

            match connections.login(
                &result.host,
                result.port,
                result.secure,
                &result.user,
                &result.password,
                result.otp.as_deref(),
            ) {
                Ok(LoginOutcome::Token(token)) => break (result, token),
                Ok(LoginOutcome::OtpRequired) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("seafile-connect-error-title"),
                        &crate::fl!("seafile-connect-error-otp-required"),
                    );
                    inputs.password = Some(result.password);
                }
                Err(e @ AppError::AuthenticationError(_)) => show_error(&e),
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        };

        // The identifier has a single source: `endpoint_profile`. The password is not carried
        // past this point.
        let profile = crate::infrastructure::seafile_filesystem::endpoint_profile(
            &result.host,
            result.port,
            &result.user,
            result.secure,
        );
        if let Err(e) = connections.register(
            &profile,
            Credential::ApiToken {
                username: result.user.clone(),
                token,
            },
            result.save_credentials,
        ) {
            show_error(&e);
            return None;
        }

        Some(ConnectOutcome {
            profile,
            vpath: VirtualPath::Seafile {
                host: result.host,
                port: result.port,
                user: result.user,
                path: "/".to_string(),
                secure: result.secure,
            },
        })
    }

    /// MEGA: connection dialog → exchange the password for a session → persist + create the FS.
    ///
    /// The same shape as Seafile (the password is merely passed to `login` and not saved; a
    /// rejection or a request for a two-factor authentication code reopens the dialog; any other
    /// failure shows a message and gives `None`). The destination is fixed to `mega.nz`, so there
    /// is no server input, and the place to open is always the root of the Cloud Drive (`/`).
    pub fn connect_mega(
        parent: HWND,
        h_font: HFONT,
        connections: &MegaConnections,
        initial_user: Option<&str>,
    ) -> Option<ConnectOutcome> {
        let show_error = |e: &AppError| {
            DialogHelper::show_error_message(
                parent,
                &crate::fl!("mega-connect-error-title"),
                &crate::fl!(
                    "mega-connect-error-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(e)
                ),
            );
        };

        let mut inputs = MegaReopenInputs {
            user: initial_user.map(str::to_string),
            password: None,
            save: true,
        };

        let (result, credential) = loop {
            let result = MegaConnectDialog::show(
                parent,
                h_font,
                inputs.user.as_deref(),
                inputs.password.as_deref(),
                inputs.save,
            )?;
            inputs.carry_over(&result);

            match connections.login(&result.user, &result.password, result.otp.as_deref()) {
                Ok(MegaLoginOutcome::LoggedIn(credential)) => break (result, credential),
                Ok(MegaLoginOutcome::MfaRequired) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("mega-connect-error-title"),
                        &crate::fl!("mega-connect-error-otp-required"),
                    );
                    inputs.password = Some(result.password);
                }
                // `MegaConnections::login` returns `AuthenticationError` only when the server
                // rejects the sign-in. Its content is a fixed English sentence, so the user is told
                // with the translated wording (in-app verification showed the English sentence as
                // it was on the Japanese screen).
                Err(AppError::AuthenticationError(_)) => {
                    DialogHelper::show_error_message(
                        parent,
                        &crate::fl!("mega-connect-error-title"),
                        &crate::fl!("mega-connect-error-rejected"),
                    );
                }
                Err(e) => {
                    show_error(&e);
                    return None;
                }
            }
        };

        // The identifier has a single source: `endpoint_profile`. The password is not carried
        // past this point.
        let profile = crate::infrastructure::mega_filesystem::endpoint_profile(&result.user);
        if let Err(e) = connections.register(&profile, credential, result.save_credentials) {
            show_error(&e);
            return None;
        }
        let user = profile.username.clone().unwrap_or_default();
        Some(ConnectOutcome {
            profile,
            vpath: VirtualPath::Mega {
                user,
                path: "/".to_string(),
            },
        })
    }
}

/// The input values carried over when the MEGA connection dialog is reopened (the same rule as
/// [`SeafileReopenInputs`]).
struct MegaReopenInputs {
    user: Option<String>,
    /// `Some` only after a request for a two-factor authentication code (the caller assigns it).
    password: Option<String>,
    /// "Save credentials". Keeps the previous choice.
    save: bool,
}

impl MegaReopenInputs {
    /// Carries the result of the dialog over to the next display. The password is cleared by
    /// default.
    fn carry_over(&mut self, result: &MegaConnectResult) {
        self.user = Some(result.user.clone());
        self.save = result.save_credentials;
        self.password = None;
    }
}

/// The input values carried over when the Seafile connection dialog is reopened.
struct SeafileReopenInputs {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    secure: Option<bool>,
    /// `Some` only after a request for a two-factor authentication code (the caller assigns it).
    password: Option<String>,
    /// "Save credentials". Keeps the previous choice (returning it to the default "on" would
    /// ignore the intent of a user who turned it off, every time the dialog is reopened).
    save: bool,
}

impl SeafileReopenInputs {
    /// Carries the result of the dialog over to the next display. The password is cleared by
    /// default.
    fn carry_over(&mut self, result: &SeafileConnectResult) {
        self.host = Some(result.host.clone());
        self.port = Some(result.port);
        self.user = Some(result.user.clone());
        self.secure = Some(result.secure);
        self.save = result.save_credentials;
        self.password = None;
    }
}

/// Extracts, from the start path of the S3 connection dialog (`/bucket/key`), the bucket name
/// used to verify the credentials (#407). `None` when the root (`/`) is specified.
///
/// If the bucket is known, verify by **listing that bucket** rather than `ListBuckets` (which
/// needs the separate action `s3:ListAllMyBuckets`). This is so that a least-privilege key that
/// grants permissions only on a specific bucket is not rejected as "the credentials are
/// invalid".
fn probe_bucket_from_path(path: &str) -> Option<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.split('/').next().unwrap_or(trimmed).to_string())
}

/// Appends to the confirmation text of an "unregistered host key / certificate" a notice that the
/// trust records could not be read (#2875).
///
/// If the records cannot be read, every server becomes `New`, and a key change (the `Mismatch`
/// warning) turns into a first-connection confirmation. If the user accepts it without knowing,
/// TOFU loses its meaning, so the user is told here, at the point of asking for acceptance. If
/// there is no problem, the original text is returned as it is.
fn with_trust_store_notice(message: String, problem: Option<&StoreLoadProblem>) -> String {
    let notice = match problem {
        None => return message,
        Some(StoreLoadProblem::Preserved(backup)) => crate::fl!(
            "tofu-trust-store-preserved",
            path = backup.display().to_string()
        ),
        Some(StoreLoadProblem::NotWritable) => crate::fl!("tofu-trust-store-not-writable"),
    };
    format!("{message}\n\n{notice}")
}

/// The subject and issuer of a captured certificate as shown in the confirmation (#3223): an
/// unreadable name becomes "(unknown)", and a certificate that is truly self-signed (not merely sharing the subject's display
/// name) shows "self-signed" as its issuer.
fn cert_names(captured: &CapturedCert) -> (String, String) {
    let unknown = || crate::fl!("tofu-cert-name-unknown");
    let subject = if captured.subject.is_empty() {
        unknown()
    } else {
        captured.subject.clone()
    };
    let issuer = if captured.issuer.is_empty() {
        unknown()
    } else if captured.self_signed {
        crate::fl!("tofu-cert-self-signed")
    } else {
        captured.issuer.clone()
    };
    (subject, issuer)
}

/// Asks whether to trust an unregistered host key or certificate (the first-use prompt).
///
/// While the trust records could not be read, a key that changed is indistinguishable from a new
/// one, so the prompt carries the notice of [`with_trust_store_notice`] and its default button is
/// No: one Enter must not accept a key that may have changed (#3277). Both kinds of problem count;
/// with `Preserved` an accepted key is even saved. The notice and the default come from the same
/// `problem`, so one cannot change without the other. Without a problem the default stays Yes.
fn confirm_first_use(
    parent: HWND,
    title: &str,
    message: String,
    problem: Option<&StoreLoadProblem>,
    force_default_no: bool,
) -> bool {
    let defaults_to_no = first_use_defaults_to_no(problem, force_default_no);
    let message = with_trust_store_notice(message, problem);
    if defaults_to_no {
        DialogHelper::confirm_yes_no_default_no(parent, title, &message)
    } else {
        DialogHelper::confirm_yes_no(parent, title, &message)
    }
}

/// Whether the first-use prompt defaults to No: whenever the trust records had a load problem,
/// the same condition under which [`with_trust_store_notice`] adds its notice, or when the caller
/// forces it (`force_default_no`: the record exists but Windows accepted it, not the user).
fn first_use_defaults_to_no(problem: Option<&StoreLoadProblem>, force_default_no: bool) -> bool {
    problem.is_some() || force_default_no
}

/// The kind of trust record that could not be saved (selects the wording of the notification).
enum TrustTarget {
    HostKey,
    Certificate,
    /// A certificate accepted without a prompt (Windows verifies it, #3223).
    CertificateAcceptedByWindows,
}

/// The text saying that the record after accepting TOFU could not be written and that the trust
/// holds for this session only (#2876).
fn trust_not_saved_message(target: TrustTarget, e: &AppError) -> String {
    let message = crate::presentation::error_notification::ErrorPresenter::localize(e);
    match target {
        TrustTarget::HostKey => crate::fl!("tofu-host-key-not-saved", message = message),
        TrustTarget::Certificate => crate::fl!("tofu-cert-not-saved", message = message),
        TrustTarget::CertificateAcceptedByWindows => {
            crate::fl!("tofu-cert-accepted-by-windows-not-saved", message = message)
        }
    }
}

/// Tells the user that saving the record failed. Nothing is held during the modal loop.
///
/// When the trust records could not be read and writing is refused (`NotWritable`), the notice of
/// the confirmation dialog ([`with_trust_store_notice`]) has already warned that "it will not be
/// saved", so this is not shown on top of it. `prompted` is false when the certificate was accepted
/// without a prompt (Windows verifies it, #3223): no notice was shown then, so this is the only
/// place the user learns of it.
fn notify_trust_not_saved(
    parent: HWND,
    title: &str,
    target: TrustTarget,
    e: &AppError,
    problem: Option<&StoreLoadProblem>,
    prompted: bool,
) {
    if !should_notify_trust_not_saved(problem, prompted) {
        return;
    }
    DialogHelper::show_error_message(parent, title, &trust_not_saved_message(target, e));
}

/// Whether to notify of the save failure. `NotWritable` was already announced in the
/// confirmation dialog, so it is not notified when that dialog was shown (`prompted`).
fn should_notify_trust_not_saved(problem: Option<&StoreLoadProblem>, prompted: bool) -> bool {
    !(prompted && matches!(problem, Some(StoreLoadProblem::NotWritable)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert_names_marks_self_signed_and_unknown() {
        crate::tests::i18n::init_i18n();
        let cert = |subject: &str, issuer: &str, self_signed: bool| CapturedCert {
            fingerprint: String::new(),
            status: CertStatus::New,
            platform_trusted: false,
            subject: subject.to_string(),
            issuer: issuer.to_string(),
            self_signed,
        };
        let unknown = crate::fl!("tofu-cert-name-unknown");
        assert_eq!(
            cert_names(&cert("nas", "nas", true)),
            ("nas".to_string(), crate::fl!("tofu-cert-self-signed"))
        );
        assert_eq!(
            cert_names(&cert("nas", "nas", false)),
            ("nas".to_string(), "nas".to_string()),
            "an internal CA sharing the subject's name is not self-signed"
        );
        assert_eq!(
            cert_names(&cert("a", "CA", false)),
            ("a".to_string(), "CA".to_string())
        );
        assert_eq!(cert_names(&cert("", "", false)), (unknown.clone(), unknown));
    }

    /// A changed host key or certificate must not be accepted with a bare Enter (#3222), nor may a
    /// first-use prompt shown while the trust records could not be read (#3277). The prompts are
    /// modal message boxes, so the source is checked: every arm that asks has to call the expected
    /// function.
    #[test]
    fn changed_identity_prompts_default_to_no() {
        let source = crate::source_of!("connect_flow.rs");
        let production = source
            .split_once("#[cfg(test)]")
            .expect("the tests module follows the production code")
            .0;
        // The whitespace is dropped so that rustfmt line breaks do not matter.
        let code: String = production.split_whitespace().collect();
        let count = |needle: &str| code.matches(needle).count();

        // The arms themselves, so that a new or reshaped prompt is noticed.
        assert_eq!(count("Status::Mismatch"), 3, "arms of a changed key");
        assert_eq!(count("Status::New"), 3, "arms of an unknown key");
        assert_eq!(
            count("Status::AcceptedByWindows=>confirm_first_use("),
            2,
            "a record Windows accepted earlier is asked like a first use"
        );
        assert_eq!(
            count("captured.accepted_without_prompt()||match&captured.status"),
            2,
            "a certificate Windows verifies is accepted without a prompt (#3223)"
        );
        assert_eq!(
            // Two of the three arms sit inside the `||match` and so rustfmt wraps them in a block.
            count("Status::Mismatch{stored}=>DialogHelper::confirm_yes_no_default_no(")
                + count("Status::Mismatch{stored}=>{DialogHelper::confirm_yes_no_default_no("),
            3,
            "a changed key or certificate must default to No"
        );
        assert_eq!(
            count("Status::New=>confirm_first_use(")
                + count("Status::New|CertStatus::AcceptedByWindows=>confirm_first_use("),
            3,
            "the first-use prompt must choose its default from the load problem"
        );
        assert_eq!(
            count(
                "load_problem().as_ref(),matches!(captured.status,CertStatus::AcceptedByWindows),"
            ),
            2,
            "a record Windows accepted is never defaulted to Yes"
        );
        assert_eq!(
            count("load_problem().as_ref(),false,),"),
            1,
            "an SFTP unknown key keeps Yes unless the load problem says No"
        );

        // `confirm_first_use` picks the No default exactly when `first_use_defaults_to_no` says
        // so, and the plain prompt otherwise.
        let first_use: String = production
            .split_once("fn confirm_first_use(")
            .expect("the first-use helper exists")
            .1
            .split_once("\nfn ")
            .expect("another function follows")
            .0
            .split_whitespace()
            .collect();
        assert!(
            first_use.contains(
                "letdefaults_to_no=first_use_defaults_to_no(problem,force_default_no);\
                 letmessage=with_trust_store_notice(message,problem);\
                 ifdefaults_to_no{DialogHelper::confirm_yes_no_default_no(parent,title,&message)\
                 }else{DialogHelper::confirm_yes_no(parent,title,&message)}"
            ),
            "the first-use prompt must default to No exactly when the notice is added: {first_use}"
        );

        // The function the arms call really puts the default on No.
        let helper: String = crate::source_of!("dialog_helper.rs")
            .split_once("pub fn confirm_yes_no_default_no(")
            .expect("the helper exists")
            .1
            .split_once("result == IDYES")
            .expect("the helper compares with IDYES")
            .0
            .split_whitespace()
            .collect();
        assert!(
            helper.contains("MB_YESNO|MB_ICONWARNING|MB_DEFBUTTON2"),
            "the helper must make No the default button"
        );
    }

    /// The first-use prompt defaults to No for both kinds of load problem and keeps Yes when the
    /// records were read (#3277). A set-aside file (`Preserved`) lasts across restarts and an
    /// accepted key is saved, so it is not exempted.
    #[test]
    fn first_use_prompt_defaults_to_no_while_records_are_unreadable() {
        assert!(!first_use_defaults_to_no(None, false));
        let backup = std::path::PathBuf::from(r"C:\data\known_hosts.json.invalid");
        assert!(first_use_defaults_to_no(
            Some(&StoreLoadProblem::Preserved(backup)),
            false
        ));
        assert!(first_use_defaults_to_no(
            Some(&StoreLoadProblem::NotWritable),
            false
        ));
        // A record Windows accepted (the user never approved it) defaults to No on its own.
        assert!(first_use_defaults_to_no(None, true));
    }

    /// A write refusal (NotWritable) was already announced in the confirmation dialog, so the
    /// save-failure notification is not shown on top of it (#2876).
    #[test]
    fn trust_not_saved_is_not_notified_again_when_store_is_not_writable() {
        assert!(should_notify_trust_not_saved(None, true));
        let backup = std::path::PathBuf::from(r"C:\data\known_hosts.json.invalid");
        assert!(should_notify_trust_not_saved(
            Some(&StoreLoadProblem::Preserved(backup)),
            true
        ));
        assert!(!should_notify_trust_not_saved(
            Some(&StoreLoadProblem::NotWritable),
            true
        ));
    }

    /// A certificate accepted without a prompt (#3223) never showed the notice, so a refused save
    /// is notified even when the store is not writable.
    #[test]
    fn trust_not_saved_is_notified_when_no_prompt_was_shown() {
        assert!(should_notify_trust_not_saved(
            Some(&StoreLoadProblem::NotWritable),
            false
        ));
        assert!(should_notify_trust_not_saved(None, false));
    }

    /// The two certificate flows tell the notification whether a prompt was shown.
    #[test]
    fn certificate_flows_pass_whether_a_prompt_was_shown() {
        let source = crate::source_of!("connect_flow.rs");
        let production = source
            .split_once("#[cfg(test)]")
            .expect("the tests module follows the production code")
            .0;
        let code: String = production.split_whitespace().collect();
        assert_eq!(
            code.matches(
                "TrustTarget::Certificate,&e,connections.trusted_certs().load_problem().as_ref(),true,);"
            )
            .count(),
            2,
            "a prompt was shown for the user's approval"
        );
        assert_eq!(
            code.matches(
                "TrustTarget::CertificateAcceptedByWindows,&e,connections.trusted_certs().load_problem().as_ref(),false,);"
            )
            .count(),
            2,
            "no prompt was shown for a certificate Windows accepted"
        );
    }

    /// The cause is inserted into the save-failure notification, and the host key and the
    /// certificate get different wording (#2876).
    #[test]
    fn trust_not_saved_message_embeds_cause_per_target() {
        crate::tests::i18n::init_i18n();
        let e = AppError::Io(std::io::Error::other("disk full"));
        let host = trust_not_saved_message(TrustTarget::HostKey, &e);
        let cert = trust_not_saved_message(TrustTarget::Certificate, &e);
        let windows = trust_not_saved_message(TrustTarget::CertificateAcceptedByWindows, &e);
        assert!(host.contains("disk full"), "{host}");
        assert!(cert.contains("disk full"), "{cert}");
        assert!(windows.contains("disk full\n\n"), "{windows:?}");
        assert_ne!(host, cert);
        assert_ne!(cert, windows);
        // It reaches the second paragraph after the blank line (the note that it is trusted for
        // this session only).
        assert!(host.contains("disk full\n\n"), "{host:?}");
        assert!(cert.contains("disk full\n\n"), "{cert:?}");
    }

    /// If there is no problem with the trust records the confirmation text is unchanged, and if
    /// they were set aside, a notice and the save destination are added (#2875).
    #[test]
    fn trust_store_notice_is_appended_only_when_records_were_unreadable() {
        // Load the real catalog, because the test also checks that the save destination is
        // inserted into the text.
        crate::tests::i18n::init_i18n();
        assert_eq!(with_trust_store_notice("base".to_string(), None), "base");

        let backup = std::path::PathBuf::from(r"C:\data\known_hosts.json.invalid");
        let preserved = with_trust_store_notice(
            "base".to_string(),
            Some(&StoreLoadProblem::Preserved(backup.clone())),
        );
        assert!(preserved.starts_with("base\n\n"));
        assert!(preserved.contains(&backup.display().to_string()));
        assert!(preserved.ends_with(&crate::fl!(
            "tofu-trust-store-preserved",
            path = backup.display().to_string()
        )));

        let blocked =
            with_trust_store_notice("base".to_string(), Some(&StoreLoadProblem::NotWritable));
        assert!(blocked.starts_with("base\n\n"));
        assert_ne!(blocked, preserved);
    }

    /// On reopening, the choice of unchecking "Save credentials" is kept and the password is
    /// cleared.
    #[test]
    fn test_seafile_reopen_keeps_save_choice_and_clears_password() {
        let mut inputs = SeafileReopenInputs {
            host: None,
            port: None,
            user: None,
            secure: None,
            password: Some("old".to_string()),
            save: true,
        };
        let result = SeafileConnectResult {
            host: "h.example.com".to_string(),
            port: 8000,
            user: "a@example.com".to_string(),
            password: "pw".to_string(),
            otp: None,
            secure: false,
            save_credentials: false,
        };
        inputs.carry_over(&result);
        assert!(
            !inputs.save,
            "the unchecked save check does not return to the default on"
        );
        assert_eq!(inputs.password, None);
        assert_eq!(inputs.host.as_deref(), Some("h.example.com"));
        assert_eq!(inputs.port, Some(8000));
        assert_eq!(inputs.user.as_deref(), Some("a@example.com"));
        assert_eq!(inputs.secure, Some(false));
    }

    /// MEGA follows the same rule (#2536): the unchecked save check is kept and the password is
    /// cleared.
    #[test]
    fn test_mega_reopen_keeps_save_choice_and_clears_password() {
        let mut inputs = MegaReopenInputs {
            user: None,
            password: Some("old".to_string()),
            save: true,
        };
        inputs.carry_over(&MegaConnectResult {
            user: "a@example.com".to_string(),
            password: "pw".to_string(),
            otp: Some("123456".to_string()),
            save_credentials: false,
        });
        assert!(
            !inputs.save,
            "the unchecked save check does not return to the default on"
        );
        assert_eq!(inputs.password, None);
        assert_eq!(inputs.user.as_deref(), Some("a@example.com"));
    }

    /// A saved MEGA profile is edited in the MEGA connection dialog. The profile looked up from
    /// the displayed `mega://` has the same identity as `endpoint_profile`.
    #[test]
    fn test_mega_kind_and_endpoint_profile() {
        assert_eq!(
            ConnectionKind::from_scheme("mega"),
            Some(ConnectionKind::Mega)
        );
        let vpath = VirtualPath::from_string("mega://Alice@Example.com/AbCd1234");
        assert_eq!(
            endpoint_profile_of(&vpath),
            Some(crate::infrastructure::mega_filesystem::endpoint_profile(
                "alice@example.com"
            ))
        );
    }

    fn profile(scheme: &str, host: &str, port: u16, user: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: user.map(|u| u.to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_kind_from_scheme_covers_every_connection_scheme() {
        // The pairs where one connection dialog handles two schemes map to the same kind.
        assert_eq!(
            ConnectionKind::from_scheme("sftp"),
            Some(ConnectionKind::Sftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("ftp"),
            Some(ConnectionKind::Ftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("ftps"),
            Some(ConnectionKind::Ftp)
        );
        assert_eq!(
            ConnectionKind::from_scheme("webdav"),
            Some(ConnectionKind::WebDav)
        );
        assert_eq!(
            ConnectionKind::from_scheme("davs"),
            Some(ConnectionKind::WebDav)
        );
        assert_eq!(ConnectionKind::from_scheme("s3"), Some(ConnectionKind::S3));
        assert_eq!(
            ConnectionKind::from_scheme("seafile"),
            Some(ConnectionKind::Seafile)
        );
        assert_eq!(
            ConnectionKind::from_scheme("seafilehttp"),
            Some(ConnectionKind::Seafile)
        );
        assert_eq!(
            ConnectionKind::from_scheme("s3http"),
            Some(ConnectionKind::S3)
        );
        // Case does not matter.
        assert_eq!(
            ConnectionKind::from_scheme("SFTP"),
            Some(ConnectionKind::Sftp)
        );
        // Outside the connection management dialog (SMB has its own dialog, the cloud kinds use
        // bookmarks).
        assert_eq!(ConnectionKind::from_scheme("smb"), None);
        assert_eq!(ConnectionKind::from_scheme("file"), None);
    }

    #[test]
    fn test_endpoint_profile_of_matches_the_holder_identity() {
        // The identity built from the displayed path must match the one from when the connection
        // was registered. If they drift apart, "a pane that is on a deleted connection" cannot be
        // found (or another pane is dragged in).
        let sftp = endpoint_profile_of(&VirtualPath::Sftp {
            host: "h".into(),
            port: 2222,
            user: "alice".into(),
            path: "/srv".into(),
        })
        .unwrap();
        assert!(
            sftp.same_endpoint(&crate::infrastructure::sftp_filesystem::endpoint_profile(
                "h", 2222, "bob"
            ))
        );

        // The identity of S3 includes the access key ID, so a different account is a different
        // endpoint.
        let s3 = endpoint_profile_of(&VirtualPath::S3 {
            host: "h".into(),
            port: 443,
            user: "AKIA1".into(),
            path: "/bucket".into(),
            secure: true,
        })
        .unwrap();
        assert!(
            s3.same_endpoint(&crate::infrastructure::s3_filesystem::endpoint_profile(
                "h", 443, "AKIA1", true
            ))
        );
        assert!(
            !s3.same_endpoint(&crate::infrastructure::s3_filesystem::endpoint_profile(
                "h", 443, "AKIA2", true
            ))
        );

        // The identity of Seafile includes the sign-in name. A different account or a different
        // scheme is a different endpoint. If this falls to `_ => None`, the invalidation of tabs
        // after a disconnect silently stops working.
        let seafile = endpoint_profile_of(&VirtualPath::Seafile {
            host: "h".into(),
            port: 443,
            user: "a@example.com".into(),
            path: "/repo".into(),
            secure: true,
        })
        .unwrap();
        assert!(seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                443,
                "a@example.com",
                true
            )
        ));
        assert!(!seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                443,
                "b@example.com",
                true
            )
        ));
        assert!(!seafile.same_endpoint(
            &crate::infrastructure::seafile_filesystem::endpoint_profile(
                "h",
                80,
                "a@example.com",
                false
            )
        ));

        // ftp / ftps are different endpoints.
        let ftps = endpoint_profile_of(&VirtualPath::Ftp {
            host: "h".into(),
            port: 21,
            user: "u".into(),
            path: "/".into(),
            secure: true,
        })
        .unwrap();
        assert!(
            !ftps.same_endpoint(&crate::infrastructure::ftp_filesystem::endpoint_profile(
                "h", 21, "u", false
            ))
        );
    }

    #[test]
    fn test_endpoint_profile_of_ignores_non_connection_paths() {
        // Local paths and pseudo roots are not connections, so they must not be swept up in a
        // deletion.
        assert!(endpoint_profile_of(&VirtualPath::from_string("C:\\tmp")).is_none());
        assert!(endpoint_profile_of(&VirtualPath::from_string("home://")).is_none());
        assert!(endpoint_profile_of(&VirtualPath::from_string(r"\\server\share")).is_none());
    }

    #[test]
    fn test_prefill_secure_follows_the_scheme() {
        // Whether TLS is used is decided by the scheme. Mixing it up would drop to plain text on
        // edit (FTPS → FTP).
        assert_eq!(
            Prefill::from_profile(&profile("ftps", "h", 990, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("ftp", "h", 21, None)).secure,
            Some(false)
        );
        assert_eq!(
            Prefill::from_profile(&profile("davs", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("webdav", "h", 80, None)).secure,
            Some(false)
        );
        // For S3 the **shorter one is HTTPS** (the opposite of FTP / WebDAV).
        assert_eq!(
            Prefill::from_profile(&profile("s3", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("s3http", "h", 80, None)).secure,
            Some(false)
        );
        // For Seafile too the shorter one is HTTPS.
        assert_eq!(
            Prefill::from_profile(&profile("seafile", "h", 443, None)).secure,
            Some(true)
        );
        assert_eq!(
            Prefill::from_profile(&profile("seafilehttp", "h", 80, None)).secure,
            Some(false)
        );
    }

    #[test]
    fn test_prefill_carries_host_port_and_user() {
        let p = profile("sftp", "host.example", 2222, Some("alice"));
        let prefill = Prefill::from_profile(&p);
        assert_eq!(prefill.host, Some("host.example"));
        assert_eq!(prefill.port, Some(2222));
        assert_eq!(prefill.user, Some("alice"));
    }

    #[test]
    fn test_prefill_none_leaves_every_field_empty() {
        // For a new connection, pass None for everything so that the defaults of each dialog
        // (the default port, and so on) take effect.
        let prefill = Prefill::none();
        assert!(prefill.host.is_none());
        assert!(prefill.port.is_none());
        assert!(prefill.user.is_none());
        assert!(prefill.secure.is_none());
    }

    #[test]
    fn root_has_no_bucket_to_probe() {
        // A connection that starts at the root needs the permission to list buckets, so it is
        // verified with `ListBuckets`.
        assert_eq!(probe_bucket_from_path("/"), None);
        assert_eq!(probe_bucket_from_path(""), None);
    }

    #[test]
    fn first_segment_is_the_bucket() {
        assert_eq!(
            probe_bucket_from_path("/my-bucket"),
            Some("my-bucket".to_string())
        );
        assert_eq!(
            probe_bucket_from_path("/my-bucket/photos/2026"),
            Some("my-bucket".to_string()),
            "even with a key, the bucket is only the first segment"
        );
    }
}
