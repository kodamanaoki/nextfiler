//! Unit tests of [`connections`](super).
//!
//! Saving with DPAPI writes into the user's real data area, so the routes that save are checked
//! only with `.invalid` hosts, which do not collide with real data, and cleaned up afterwards.

use super::*;
use crate::domain::credential::CredentialKind;

/// A host name that does not collide with the DPAPI files of the real data directory (`.invalid`
/// is a reserved TLD).
const TEST_HOST: &str = "seafile-registry-test.invalid";

fn connections(dir: &std::path::Path) -> SeafileConnections {
    SeafileConnections::with_repository(SeafileConnectionRepository::with_profile_path(
        dir.join("seafile.json"),
    ))
}

fn api_token_credential(user: &str) -> Credential {
    Credential::ApiToken {
        username: user.to_string(),
        token: "0123456789abcdef0123456789abcdef01234567".to_string(),
    }
}

#[test]
fn test_scheme_and_default_port_follow_secure() {
    assert_eq!(scheme_str(true), "seafile");
    assert_eq!(scheme_str(false), "seafilehttp");
    assert_eq!(default_port(true), 443);
    assert_eq!(default_port(false), 80);
}

/// The user and the scheme must affect `credential_key`. If they did not, different accounts /
/// different schemes would fight over the same DPAPI file (the token).
#[test]
fn test_credential_key_distinguishes_user_and_scheme() {
    let a = endpoint_profile("h.example.com", 443, "a@example.com", true);
    let b = endpoint_profile("h.example.com", 443, "b@example.com", true);
    let plain = endpoint_profile("h.example.com", 443, "a@example.com", false);
    assert_eq!(a.scheme, "seafile");
    assert_eq!(a.username.as_deref(), Some("a@example.com"));
    assert_ne!(
        a.credential_key(),
        b.credential_key(),
        "a different user is a different key"
    );
    assert_ne!(
        a.credential_key(),
        plain.credential_key(),
        "a different scheme is a different key"
    );
}

/// User names that differ only in punctuation must not collapse into the same `credential_key`
/// (i.e. the same DPAPI file). `credential_key` turns everything other than alphanumerics and `-`
/// into `_`, so putting the raw user name into `path` would collide.
#[test]
fn test_credential_key_does_not_collide_on_punctuation() {
    let key = |user: &str| endpoint_profile("h.example.com", 443, user, true).credential_key();
    let dot = key("john.doe@corp.example");
    let underscore = key("john_doe@corp.example");
    let plus = key("john+doe@corp.example");
    assert_ne!(dot, underscore);
    assert_ne!(dot, plus);
    assert_ne!(underscore, plus);
    assert_eq!(
        dot,
        key("john.doe@corp.example"),
        "the same user is the same key"
    );
}

#[test]
fn test_endpoint_profile_omits_empty_user() {
    let profile = endpoint_profile("host", 80, "", false);
    assert_eq!(profile.username, None);
    assert_eq!(profile.path, None);
}

/// What is stored is only `ApiToken`, and the password never appears on the route:
/// `register` accepts a `Credential`, and `api_token` rejects anything other than `ApiToken`.
/// When it is rejected, nothing is persisted.
#[test]
fn test_only_api_token_credentials_are_accepted_and_nothing_else_is_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "a@example.com", true);

    let password = Credential::UsernamePassword {
        username: "a@example.com".into(),
        domain: None,
        password: "p".into(),
    };
    assert!(matches!(
        conns.register(&profile, password, false),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    assert!(
        conns.list().is_empty(),
        "if rejected, the profile is not written either"
    );
    assert!(api_token(None, "https://h:443").is_err());

    conns
        .register(&profile, api_token_credential("a@example.com"), false)
        .unwrap();
    let saved = conns.list();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].credential_kind, Some(CredentialKind::ApiToken));
}

/// `save = false` **deletes** the token file saved earlier (a declaration of state).
#[test]
fn test_register_without_save_deletes_the_stored_credential() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "del@example.com", true);
    let credential = api_token_credential("del@example.com");

    conns
        .repository
        .save_credential(&profile, &credential)
        .unwrap();
    assert_eq!(
        conns.repository.load_credential(&profile),
        Some(credential.clone())
    );

    conns.register(&profile, credential.clone(), false).unwrap();
    assert_eq!(
        conns.repository.load_credential(&profile),
        None,
        "the token file must not remain when the choice is not to save"
    );

    // save = true saves (forget is used for the cleanup, and its deletion is checked too).
    conns.register(&profile, credential.clone(), true).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), Some(credential));
    ConnectionRegistry::forget(&conns, &profile).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
}

/// Disconnecting and deleting invalidate even the `Arc`s that have already been handed out (#1593).
#[test]
fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
    for release in [
        &ConnectionRegistry::disconnect as &dyn Fn(&SeafileConnections, &ConnectionProfile),
        &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile(TEST_HOST, 443, "r@example.com", true);
        let handed_out = conns
            .register(&profile, api_token_credential("r@example.com"), false)
            .unwrap();

        release(&conns, &profile);

        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/repo-id/k")),
                Err(AppError::FileSystemRetired(_))
            ),
            "the FS of a connection that was let go must not be operable from where it was handed out"
        );
    }
}

/// #2885: Reconnecting with the same token (for example pressing OK in the connection management
/// edit without changing anything; the token is one per user, so signing in again gives the same
/// value) does not replace the instance that was handed out — if it were retired, a running job
/// holding it would get `FileSystemRetired` at its next file and fail midway.
#[test]
fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "same@example.com", true);
    let handed_out = conns
        .register(&profile, api_token_credential("same@example.com"), false)
        .unwrap();
    let again = conns
        .register(&profile, api_token_credential("same@example.com"), false)
        .unwrap();

    assert!(
        Arc::ptr_eq(&handed_out, &again),
        "re-registering the same registration content returns the instance already handed out"
    );
    let resolved = conns
        .resolve(TEST_HOST, 443, "same@example.com", true)
        .unwrap();
    assert!(
        Arc::ptr_eq(&resolved, &handed_out),
        "the instance in the cache also remains the one handed out"
    );
}

/// Re-registering with a different token (reconnecting after the token was regenerated on the
/// server, and the like) replaces the old instance and retires it (so that it does not keep
/// communicating with the old token).
#[test]
fn test_reregistering_with_another_token_retires_the_filesystem_already_handed_out() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "rotated@example.com", true);
    let handed_out = conns
        .register(&profile, api_token_credential("rotated@example.com"), false)
        .unwrap();
    let rotated = Credential::ApiToken {
        username: "rotated@example.com".to_string(),
        token: "fedcba9876543210fedcba9876543210fedcba98".to_string(),
    };
    let current = conns.register(&profile, rotated, false).unwrap();

    assert!(
        matches!(
            handed_out.get_item(std::path::Path::new("/repo-id/k")),
            Err(AppError::FileSystemRetired(_))
        ),
        "the old instance that was replaced must not be operable from where it was handed out"
    );
    assert!(!Arc::ptr_eq(&handed_out, &current));
    let resolved = conns
        .resolve(TEST_HOST, 443, "rotated@example.com", true)
        .unwrap();
    assert!(
        Arc::ptr_eq(&resolved, &current),
        "the current instance in the cache is the FS returned by the re-registration"
    );
}

/// Disconnecting only removes from the cache and leaves the saved connection.
#[test]
fn test_registry_disconnect_keeps_the_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "a@example.com", true);
    conns
        .register(&profile, api_token_credential("a@example.com"), false)
        .unwrap();
    assert!(ConnectionRegistry::is_mounted(&conns, &profile));

    ConnectionRegistry::disconnect(&conns, &profile);
    assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
    assert_eq!(ConnectionRegistry::list(&conns).len(), 1);
}

/// It does not drag along another account on the same server.
#[test]
fn test_registry_forget_keeps_the_other_account_on_the_same_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let a = endpoint_profile(TEST_HOST, 443, "a@example.com", true);
    let b = endpoint_profile(TEST_HOST, 443, "b@example.com", true);
    conns
        .register(&a, api_token_credential("a@example.com"), false)
        .unwrap();
    conns
        .register(&b, api_token_credential("b@example.com"), false)
        .unwrap();
    assert_eq!(ConnectionRegistry::list(&conns).len(), 2);

    ConnectionRegistry::forget(&conns, &a).unwrap();

    let rest = ConnectionRegistry::list(&conns);
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].username.as_deref(), Some("b@example.com"));
    assert!(ConnectionRegistry::is_mounted(&conns, &b));
}

#[test]
fn test_resolve_unregistered_endpoint_reports_not_connected() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    match conns.resolve("seafile.example.com", 443, "a@example.com", true) {
        Err(AppError::ConnectionNotRegistered(_)) => {}
        Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
        Ok(_) => panic!("an unregistered endpoint should not resolve"),
    }
}

/// Input that omits the user narrows down successfully if there is exactly one registration on that
/// host.
#[test]
fn test_resolve_without_user_uses_the_only_registered_connection() {
    let mine = endpoint_profile("seafile.example.com", 443, "a@example.com", true);
    // A different host, scheme or port must be dropped by the narrowing.
    let profiles = vec![
        endpoint_profile("other.example.com", 443, "z@example.com", true),
        endpoint_profile("seafile.example.com", 443, "z@example.com", false),
        endpoint_profile("seafile.example.com", 444, "z@example.com", true),
        mine.clone(),
    ];

    let selected = select_profile(profiles, scheme_str(true), "seafile.example.com", 443, "")
        .expect("it can be narrowed down if there is exactly one registration");
    assert_eq!(selected.username, mine.username);
    assert_eq!(selected.host, "seafile.example.com");

    let only = select_profile(
        vec![mine.clone()],
        scheme_str(true),
        "seafile.example.com",
        443,
        "",
    )
    .expect("it can be resolved even from a Vec of just one entry");
    assert_eq!(only.username.as_deref(), Some("a@example.com"));
}

/// When there are several accounts, the first is not silently chosen.
#[test]
fn test_resolve_without_user_is_ambiguous_when_several_are_registered() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    for user in ["a@example.com", "b@example.com"] {
        let mut profile = endpoint_profile("seafile.example.com", 443, user, true);
        profile.credential_kind = Some(CredentialKind::ApiToken);
        conns.repository.upsert_profile(&profile).unwrap();
    }

    match conns.resolve("seafile.example.com", 443, "", true) {
        Err(AppError::ConnectionAmbiguous { endpoint, count }) => {
            assert_eq!(count, 2);
            assert_eq!(endpoint, "seafile://seafile.example.com:443");
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("it should not be able to decide which account"),
    }
}

/// `seafile://` and `seafilehttp://` are different endpoints.
#[test]
fn test_secure_and_plain_do_not_resolve_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let mut profile = endpoint_profile("host", 443, "a@example.com", true);
    profile.credential_kind = Some(CredentialKind::ApiToken);
    conns.repository.upsert_profile(&profile).unwrap();

    match conns.resolve("host", 443, "a@example.com", false) {
        Err(AppError::ConnectionNotRegistered(endpoint)) => {
            assert_eq!(endpoint, "seafilehttp://host:443");
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("the plain side should be unregistered"),
    }
}

/// If registered (cached), it can be resolved even without a saved copy.
#[test]
fn test_resolve_returns_the_registered_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "a@example.com", true);
    let registered = conns
        .register(&profile, api_token_credential("a@example.com"), false)
        .unwrap();
    let resolved = conns
        .resolve(TEST_HOST, 443, "a@example.com", true)
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(Arc::ptr_eq(&registered, &resolved));
    // Even with an empty user, if there is exactly one it returns the same cache entry.
    let resolved = conns
        .resolve(TEST_HOST, 443, "", true)
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(Arc::ptr_eq(&registered, &resolved));
}

/// Classification of sign-ins: 2FA required, rejected, succeeded (mockito).
#[test]
fn test_login_classifies_otp_required_rejected_and_token() {
    let mut server = mockito::Server::new();
    let url = url::Url::parse(&server.url()).unwrap();
    let host = url.host_str().unwrap().to_string();
    let port = url.port().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());

    let otp = server
        .mock("POST", "/api2/auth-token/")
        .with_status(400)
        .with_header("X-Seafile-OTP", "required")
        .with_body(r#"{"non_field_errors":["Two factor auth token is missing."]}"#)
        .create();
    assert_eq!(
        conns.login(&host, port, false, "u", "p", None).unwrap(),
        LoginOutcome::OtpRequired
    );
    otp.remove();

    let bad = server
        .mock("POST", "/api2/auth-token/")
        .with_status(400)
        .with_body(r#"{"non_field_errors":["Unable to login with provided credentials."]}"#)
        .create();
    match conns.login(&host, port, false, "u", "p", None) {
        Err(AppError::AuthenticationError(detail)) => {
            assert!(
                format!("{detail:?}").contains("Unable to login"),
                "the server's message is carried as the detail: {detail:?}"
            );
        }
        other => panic!("got {other:?}"),
    }
    bad.remove();

    let _ok = server
        .mock("POST", "/api2/auth-token/")
        .with_status(200)
        .with_body(r#"{"token":"abc"}"#)
        .create();
    assert_eq!(
        conns
            .login(&host, port, false, "u", "p", Some("123456"))
            .unwrap(),
        LoginOutcome::Token("abc".to_string())
    );
}

#[test]
fn test_probe_auth_pings_with_the_token() {
    let mut server = mockito::Server::new();
    let url = url::Url::parse(&server.url()).unwrap();
    let ping = server
        .mock("GET", "/api2/auth/ping/")
        .match_header("authorization", "Token tok")
        .with_status(200)
        .with_body("\"pong\"")
        .expect(1)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    conns
        .probe_auth(url.host_str().unwrap(), url.port().unwrap(), false, "tok")
        .unwrap();
    ping.assert();
}
