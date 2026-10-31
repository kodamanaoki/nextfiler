//! A use case that bundles the saved connections of the connection file systems across protocols
//! (#1329).
//!
//! It receives the holders of SFTP / FTP / WebDAV / S3 as [`ConnectionRegistry`] and flattens them
//! into the "single sequence of rows" that the connection management dialog handles. The
//! differences between protocols (what the identifier includes, whether TOFU records are kept,
//! whether real sessions are held) are closed inside the registry side, so this service only does
//! the decision of the order and the delegation of operations.
//!
//! It does not depend on the infrastructure layer (it touches it only through domain traits).

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::error::AppError;
use crate::domain::virtual_path::find_remote_scheme;

/// One row of the connection management dialog.
#[derive(Debug, Clone)]
pub struct ConnectionRow {
    /// The saved connection profile.
    pub profile: ConnectionProfile,
    /// Whether the app holds the FS of this endpoint (= whether it is a target of disconnection).
    ///
    /// **This is not whether a socket is open at this very moment**
    /// ([`ConnectionRegistry::is_mounted`]).
    pub mounted: bool,
    /// The position of the registry responsible for this row (the order passed to
    /// [`ConnectionManagerService::new`]).
    registry_index: usize,
}

/// Returns the display name shown in the protocol column of the list, from the URL scheme.
///
/// The display name is **the very scheme typed into the address bar** (writing `davs` as just
/// "WebDAV" would make it indistinguishable from `webdav://`, and one could no longer tell which
/// one editing opens). It is a proper noun, so it is not translated. An unknown scheme is returned
/// uppercased.
pub fn protocol_label(scheme: &str) -> String {
    match find_remote_scheme(scheme) {
        Some(s) => s.label.to_string(),
        None => scheme.to_ascii_uppercase(),
    }
}

/// The display string shown in the destination column of the list (`user@host:port`; `host:port` if
/// there is no user name).
///
/// The S3 `username` is the access key ID and the only clue for telling apart different accounts on
/// the same endpoint, so it is shown here. The port is always shown (`sftp://host:22` and `:2222`
/// are different destinations).
pub fn endpoint_label(profile: &ConnectionProfile) -> String {
    let host_port = match profile.port {
        Some(port) => format!("{}:{}", profile.host, port),
        None => profile.host.clone(),
    };
    match profile.username.as_deref() {
        Some(user) if !user.is_empty() => format!("{user}@{host_port}"),
        _ => host_port,
    }
}

/// A use case that bundles listing, disconnecting, and deleting saved connections.
pub struct ConnectionManagerService<'a> {
    registries: Vec<&'a dyn ConnectionRegistry>,
}

impl<'a> ConnectionManagerService<'a> {
    /// Builds it from registries in order. The `registry_index` of a row points into this order.
    pub fn new(registries: Vec<&'a dyn ConnectionRegistry>) -> Self {
        Self { registries }
    }

    /// Returns the saved connections of all registries as a single sequence.
    ///
    /// The order is kept stable by ascending (protocol display name, host, port, user name). If it
    /// followed the order the registries were added in or the JSON save order, the rows would be
    /// swapped each time the same list is reopened, and the row that was selected would be replaced
    /// by a different connection.
    pub fn rows(&self) -> Vec<ConnectionRow> {
        let mut rows: Vec<ConnectionRow> = self
            .registries
            .iter()
            .enumerate()
            .flat_map(|(registry_index, registry)| {
                registry.list().into_iter().map(move |profile| {
                    let mounted = registry.is_mounted(&profile);
                    ConnectionRow {
                        profile,
                        mounted,
                        registry_index,
                    }
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            protocol_label(&a.profile.scheme)
                .cmp(&protocol_label(&b.profile.scheme))
                .then_with(|| a.profile.host.cmp(&b.profile.host))
                .then_with(|| a.profile.port.cmp(&b.profile.port))
                .then_with(|| a.profile.username.cmp(&b.profile.username))
        });
        rows
    }

    /// Closes the session and removes the created FS from the cache. Saved settings are not
    /// deleted.
    pub fn disconnect(&self, row: &ConnectionRow) {
        if let Some(registry) = self.registries.get(row.registry_index) {
            registry.disconnect(&row.profile);
        }
    }

    /// After disconnecting, deletes the saved profile, credentials, and TOFU record.
    pub fn forget(&self, row: &ConnectionRow) -> Result<(), AppError> {
        match self.registries.get(row.registry_index) {
            Some(registry) => registry.forget(&row.profile),
            None => Ok(()),
        }
    }

    /// When an edit changes the destination itself, cleans up the entry before replacement.
    ///
    /// When the identity of the connection (scheme / host / port / path) changes,
    /// [`ConnectionProfile::credential_key`] changes too, so just saving again leaves **the old
    /// profile and the old DPAPI file behind as orphans**. If the identity has not changed,
    /// the upsert at save time has already overwritten it, so nothing is done.
    pub fn forget_replaced(
        &self,
        previous: &ConnectionRow,
        current: &ConnectionProfile,
    ) -> Result<(), AppError> {
        if previous.profile.same_endpoint(current) {
            return Ok(());
        }
        self.forget(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A registry that only records the operations called on it.
    ///
    /// [`ConnectionRegistry`] is `Send + Sync`, so interior mutability is held with a `Mutex`
    /// (`RefCell` is not `Sync`).
    #[derive(Default)]
    struct MockRegistry {
        profiles: Mutex<Vec<ConnectionProfile>>,
        mounted: Mutex<Vec<String>>,
        disconnected: Mutex<Vec<String>>,
        forgotten: Mutex<Vec<String>>,
        forget_error: Option<String>,
    }

    impl MockRegistry {
        fn with(profiles: Vec<ConnectionProfile>) -> Self {
            Self {
                profiles: Mutex::new(profiles),
                ..Default::default()
            }
        }

        fn mount(self, key: &str) -> Self {
            self.mounted.lock().unwrap().push(key.to_string());
            self
        }

        fn failing_forget(mut self, message: &str) -> Self {
            self.forget_error = Some(message.to_string());
            self
        }

        fn recorded(lock: &Mutex<Vec<String>>) -> Vec<String> {
            lock.lock().unwrap().clone()
        }
    }

    impl ConnectionRegistry for MockRegistry {
        fn list(&self) -> Vec<ConnectionProfile> {
            self.profiles.lock().unwrap().clone()
        }
        fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
            self.mounted
                .lock()
                .unwrap()
                .contains(&profile.credential_key())
        }
        fn disconnect(&self, profile: &ConnectionProfile) {
            let key = profile.credential_key();
            self.disconnected.lock().unwrap().push(key.clone());
            self.mounted.lock().unwrap().retain(|k| k != &key);
        }
        fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
            if let Some(message) = &self.forget_error {
                return Err(AppError::InternalError(message.clone().into()));
            }
            self.disconnect(profile);
            self.forgotten
                .lock()
                .unwrap()
                .push(profile.credential_key());
            self.profiles
                .lock()
                .unwrap()
                .retain(|p| !p.same_endpoint(profile));
            Ok(())
        }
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
    fn test_protocol_label_keeps_the_scheme_distinguishable() {
        // `webdav` and `davs`, and `s3` and `s3http`, are different endpoints. They must be
        // distinguishable in the display too.
        assert_eq!(protocol_label("webdav"), "WebDAV");
        assert_eq!(protocol_label("davs"), "DAVS");
        assert_ne!(protocol_label("webdav"), protocol_label("davs"));
        assert_eq!(protocol_label("s3"), "S3");
        assert_eq!(protocol_label("s3http"), "S3HTTP");
        assert_ne!(protocol_label("s3"), protocol_label("s3http"));
        assert_eq!(protocol_label("seafile"), "Seafile");
        assert_eq!(protocol_label("seafilehttp"), "Seafile (HTTP)");
        assert_ne!(protocol_label("seafile"), protocol_label("seafilehttp"));
        assert_eq!(protocol_label("mega"), "MEGA");
        assert_eq!(protocol_label("sftp"), "SFTP");
        assert_eq!(protocol_label("ftps"), "FTPS");
        // Case does not matter. An unknown scheme also appears without disappearing.
        assert_eq!(protocol_label("SFTP"), "SFTP");
        assert_eq!(protocol_label("wpd"), "WPD");
    }

    #[test]
    fn test_endpoint_label_shows_user_and_port() {
        assert_eq!(
            endpoint_label(&profile("sftp", "host.example", 2222, Some("alice"))),
            "alice@host.example:2222"
        );
        assert_eq!(
            endpoint_label(&profile("webdav", "host.example", 80, None)),
            "host.example:80"
        );
        // An empty user name does not produce `@` (the registration route turns empty into `None`,
        // but even if `Some("")` comes from a hand-edited save file, `@host` is not written).
        assert_eq!(
            endpoint_label(&profile("ftp", "host.example", 21, Some(""))),
            "host.example:21"
        );
    }

    #[test]
    fn test_rows_merge_registries_in_a_stable_order() {
        // Returned in the same order regardless of registration order or JSON save order (row
        // selection is not swapped).
        let sftp = MockRegistry::with(vec![
            profile("sftp", "z.example", 22, Some("u")),
            profile("sftp", "a.example", 22, Some("u")),
        ]);
        let ftp = MockRegistry::with(vec![profile("ftp", "m.example", 21, Some("u"))]);

        let service = ConnectionManagerService::new(vec![&sftp, &ftp]);
        let labels: Vec<String> = service
            .rows()
            .iter()
            .map(|r| {
                format!(
                    "{} {}",
                    protocol_label(&r.profile.scheme),
                    endpoint_label(&r.profile)
                )
            })
            .collect();

        assert_eq!(
            labels,
            vec![
                "FTP u@m.example:21",
                "SFTP u@a.example:22",
                "SFTP u@z.example:22",
            ]
        );
    }

    #[test]
    fn test_rows_report_mounted_state_per_endpoint() {
        let key = profile("sftp", "a.example", 22, Some("u")).credential_key();
        let sftp = MockRegistry::with(vec![
            profile("sftp", "a.example", 22, Some("u")),
            profile("sftp", "b.example", 22, Some("u")),
        ])
        .mount(&key);

        let service = ConnectionManagerService::new(vec![&sftp]);
        let rows = service.rows();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].mounted, "a.example is connected");
        assert!(!rows[1].mounted, "b.example is not connected");
    }

    #[test]
    fn test_disconnect_does_not_remove_the_saved_connection() {
        let key = profile("sftp", "a.example", 22, Some("u")).credential_key();
        let sftp =
            MockRegistry::with(vec![profile("sftp", "a.example", 22, Some("u"))]).mount(&key);
        let service = ConnectionManagerService::new(vec![&sftp]);

        let row = service.rows().remove(0);
        service.disconnect(&row);

        assert_eq!(MockRegistry::recorded(&sftp.disconnected), vec![key]);
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "disconnecting does not involve deletion"
        );
        assert_eq!(service.rows().len(), 1, "the saved connection remains");
        assert!(!service.rows()[0].mounted);
    }

    #[test]
    fn test_forget_removes_the_row() {
        let sftp = MockRegistry::with(vec![
            profile("sftp", "a.example", 22, Some("u")),
            profile("sftp", "b.example", 22, Some("u")),
        ]);
        let service = ConnectionManagerService::new(vec![&sftp]);

        let row = service.rows().remove(0);
        service.forget(&row).unwrap();

        let rest = service.rows();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].profile.host, "b.example");
    }

    #[test]
    fn test_operations_are_routed_to_the_owning_registry() {
        // A row must not delete the connection of a different registry along with it.
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))]);
        let ftp = MockRegistry::with(vec![profile("ftp", "host", 21, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp, &ftp]);

        // The order is FTP -> SFTP. Delete the FTP row.
        let rows = service.rows();
        assert_eq!(rows[0].profile.scheme, "ftp");
        service.forget(&rows[0]).unwrap();

        assert_eq!(MockRegistry::recorded(&ftp.forgotten).len(), 1);
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "the SFTP side is untouched"
        );
        assert_eq!(sftp.list().len(), 1);
    }

    #[test]
    fn test_forget_propagates_the_error() {
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))])
            .failing_forget("disk is full");
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);
        assert!(service.forget(&row).is_err());
    }

    #[test]
    fn test_forget_replaced_cleans_up_only_when_the_endpoint_changed() {
        let sftp = MockRegistry::with(vec![profile("sftp", "old.example", 22, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);

        // Saved again to the same destination (only the user name changed) -> already upserted, so
        // nothing is done.
        service
            .forget_replaced(&row, &profile("sftp", "old.example", 22, Some("other")))
            .unwrap();
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "if the identity is the same, the old entry must not be deleted (deleting it would delete the connection just saved)"
        );

        // The host changed -> the old profile and DPAPI file would become orphans, so delete them.
        service
            .forget_replaced(&row, &profile("sftp", "new.example", 22, Some("u")))
            .unwrap();
        assert_eq!(
            MockRegistry::recorded(&sftp.forgotten),
            vec!["sftp_old_example_p22".to_string()]
        );
    }

    #[test]
    fn test_forget_replaced_detects_a_port_only_change() {
        // The port is also part of the identity. Even with the same host it is a different
        // endpoint, so cleanup is needed.
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);

        service
            .forget_replaced(&row, &profile("sftp", "host", 2222, Some("u")))
            .unwrap();
        assert_eq!(MockRegistry::recorded(&sftp.forgotten).len(), 1);
    }
}
