//! Unit tests of [`connections`](super).
//!
//! Saving with DPAPI writes into the user's real data area, so here we look only at the **routes
//! that involve no saving** (assembling the profile, the branches of resolution, the guard on the
//! credentials kind). Actual saving and decryption are checked in in-app verification.

use super::*;
use crate::domain::credential::CredentialKind;

fn connections(dir: &std::path::Path) -> S3Connections {
    S3Connections::with_repository(S3ConnectionRepository::with_profile_path(
        dir.join("s3.json"),
    ))
}

fn access_key(id: &str) -> Credential {
    Credential::AccessKey {
        access_key_id: id.to_string(),
        secret_access_key: "secret".to_string(),
        region: "us-east-1".to_string(),
    }
}

#[test]
fn test_scheme_and_default_port_follow_secure() {
    // **The shorter one is HTTPS** (the opposite of FTP / WebDAV).
    assert_eq!(scheme_str(true), "s3");
    assert_eq!(scheme_str(false), "s3http");
    assert_eq!(default_port(true), 443);
    assert_eq!(default_port(false), 80);
}

/// The access key ID affects `credential_key`. If it did not, different accounts on the same
/// endpoint would fight over the same DPAPI file.
#[test]
fn test_endpoint_profile_puts_the_access_key_in_the_credential_key() {
    let profile = endpoint_profile("s3.example.com", 443, "AKIA1", true);
    assert_eq!(profile.scheme, "s3");
    assert_eq!(profile.username.as_deref(), Some("AKIA1"));
    assert_eq!(profile.credential_key(), "s3_s3_example_com_p443_AKIA1");
}

#[test]
fn test_endpoint_profile_omits_empty_access_key() {
    let profile = endpoint_profile("host", 80, "", false);
    assert_eq!(profile.username, None);
    assert_eq!(profile.path, None);
}

/// A host name that does not collide with the DPAPI files of the real data directory (`.invalid`
/// is a reserved TLD).
const TEST_HOST: &str = "s3-registry-test.invalid";

/// **Disconnecting or deleting retires even the `Arc` that was already handed out** (#1593).
///
/// In S3 the client holds the access key, so merely removing it from the cache leaves the state
/// "the list shows it as not connected, yet an open tab can still operate with the credentials
/// that were supposed to be erased". What is checked is not the state of the holder but that
/// **operations from the side that was handed the `Arc` become impossible**.
#[test]
fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
    for release in [
        &ConnectionRegistry::disconnect as &dyn Fn(&S3Connections, &ConnectionProfile),
        &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile(TEST_HOST, 443, "AKIA1", true);
        let handed_out = conns
            .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
            .unwrap();

        release(&conns, &profile);

        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/my-bucket/k")),
                Err(AppError::FileSystemRetired(_))
            ),
            "the FS of a released connection must not be operable from where it was handed out"
        );
    }
}

/// #2877: Re-registering the same endpoint (the case where an edit in connection management fixed
/// the secret key without changing the access key ID) retires the old instance that was already
/// handed out. With only a replacement in the cache, the old FS held by a tab or a running job
/// would keep communicating with the old secret key.
///
/// An edit that changed the access key ID changes the whole identity, so it is not here but the
/// deletion in `ConnectionManagerService::forget_replaced` that retires the old instance.
#[test]
fn test_reregistering_the_same_endpoint_retires_the_filesystem_already_handed_out() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let handed_out = conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    let corrected = Credential::AccessKey {
        access_key_id: "AKIA1".to_string(),
        secret_access_key: "corrected-secret".to_string(),
        region: "us-east-1".to_string(),
    };
    let current = conns
        .register(TEST_HOST, 443, true, corrected, false)
        .unwrap();

    assert!(
        matches!(
            handed_out.get_item(std::path::Path::new("/my-bucket/k")),
            Err(AppError::FileSystemRetired(_))
        ),
        "the replaced old instance must not be operable from where it was handed out"
    );
    // Do not call get_item on current (it would try a real connection). Only check that it is the
    // current one in the cache.
    let resolved = conns.resolve(TEST_HOST, 443, "AKIA1", true).unwrap();
    assert!(
        std::ptr::eq(
            Arc::as_ptr(&resolved) as *const (),
            Arc::as_ptr(&current) as *const ()
        ),
        "the current instance in the cache is the FS returned by the re-registration"
    );
    assert!(
        !std::ptr::eq(
            Arc::as_ptr(&handed_out) as *const (),
            Arc::as_ptr(&current) as *const ()
        ),
        "the re-registration creates a new instance"
    );
}

/// #2877: A reconnect that changes neither the credentials nor the user name (pressing OK in a
/// connection management edit without changing anything, etc.) does not replace the instance that
/// was handed out — if it were retired, a running job holding it would get `FileSystemRetired` at
/// the next file and fail midway. Only the fact that it is the same instance is checked (`get_item`
/// is not called because it tries a real connection).
#[test]
fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let handed_out = conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    let again = conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    assert!(
        std::ptr::eq(
            Arc::as_ptr(&handed_out) as *const (),
            Arc::as_ptr(&again) as *const ()
        ),
        "re-registering the same content returns the instance already handed out"
    );
    let resolved = conns.resolve(TEST_HOST, 443, "AKIA1", true).unwrap();
    assert!(
        std::ptr::eq(
            Arc::as_ptr(&resolved) as *const (),
            Arc::as_ptr(&handed_out) as *const ()
        ),
        "the instance in the cache also stays the one handed out"
    );
}

/// #2877: Resolving a path that omits the access key ID (`s3://host/bucket`) returns the cached
/// instance of the narrowed-down profile. If it rebuilt instead, a tab would keep holding the one
/// retired by a re-registration, and the identity comparison for swapping would not hold (a
/// registration that is not saved has no credentials and could not be rebuilt, which used to end
/// in a not-connected error).
#[test]
fn test_resolving_without_the_access_key_returns_the_registered_instance() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let registered = conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();

    let resolved = conns.resolve(TEST_HOST, 443, "", true).unwrap();

    assert!(std::ptr::eq(
        Arc::as_ptr(&resolved) as *const (),
        Arc::as_ptr(&registered) as *const ()
    ));
}

/// #1329: Disconnecting only removes it from the cache and leaves the saved connection.
#[test]
fn test_registry_disconnect_keeps_the_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "AKIA1", true);

    // save_credentials=false: writes only the profile JSON (at a temporary path) and does not
    // touch DPAPI.
    conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    assert!(ConnectionRegistry::is_mounted(&conns, &profile));

    ConnectionRegistry::disconnect(&conns, &profile);
    assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
    assert_eq!(
        ConnectionRegistry::list(&conns).len(),
        1,
        "disconnecting must not erase the saved connection"
    );
}

/// #1329: Another account on the same endpoint is not dragged along (the identity of S3 includes
/// the access key ID).
#[test]
fn test_registry_forget_keeps_the_other_account_on_the_same_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    conns
        .register(TEST_HOST, 443, true, access_key("AKIA2"), false)
        .unwrap();
    assert_eq!(ConnectionRegistry::list(&conns).len(), 2);

    ConnectionRegistry::forget(&conns, &endpoint_profile(TEST_HOST, 443, "AKIA1", true)).unwrap();

    let rest = ConnectionRegistry::list(&conns);
    assert_eq!(rest.len(), 1);
    assert_eq!(
        rest[0].username.as_deref(),
        Some("AKIA2"),
        "the other account remains: {rest:?}"
    );
    assert!(ConnectionRegistry::is_mounted(
        &conns,
        &endpoint_profile(TEST_HOST, 443, "AKIA2", true)
    ));
}

/// S3 accepts only the access-key method. Other credential kinds cannot form a signature, so they
/// are rejected up front.
#[test]
fn test_only_access_key_credentials_are_accepted() {
    assert!(signing_credentials(Some(&access_key("AKIA1"))).is_ok());
    assert!(signing_credentials(None).is_err());
    assert!(
        signing_credentials(Some(&Credential::UsernamePassword {
            username: "u".into(),
            domain: None,
            password: "p".into(),
        }))
        .is_err()
    );
}

/// The region goes into the credential scope of the signature, so it must be passed through to the
/// signing side as it is.
#[test]
fn test_signing_credentials_carry_the_region() {
    let credential = Credential::AccessKey {
        access_key_id: "AKIA1".to_string(),
        secret_access_key: "s".to_string(),
        region: "ap-northeast-1".to_string(),
    };
    let signing = signing_credentials(Some(&credential)).unwrap();
    assert_eq!(signing.region, "ap-northeast-1");
    assert_eq!(signing.access_key_id, "AKIA1");
}

/// **When the starting bucket is known, `probe_auth` verifies by listing it.**
///
/// If it were fixed to `ListBuckets`, a least-privilege key without `s3:ListAllMyBuckets` (a normal
/// configuration granting permission only for a specific bucket) could not even register the
/// connection. It is a different action, so it gets a 403 even if the key has the permission to
/// list the bucket.
#[test]
fn test_probe_auth_uses_the_bucket_when_one_is_given() {
    let mut server = mockito::Server::new();
    let url = url::Url::parse(&server.url()).unwrap();
    // The listing of the whole account is rejected (reproducing a least-privilege key).
    let list_all = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>no ListAllMyBuckets</Message></Error>")
        .expect(0)
        .create();
    // The listing of the specified bucket passes.
    let list_bucket = server
        .mock("GET", "/my-bucket")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .expect(1)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    conns
        .probe_auth(
            url.host_str().unwrap(),
            url.port().unwrap(),
            false,
            Some("my-bucket"),
            &access_key("AKIA1"),
        )
        .expect("with a bucket specified, it must verify without sending ListBuckets");

    list_all.assert();
    list_bucket.assert();
}

/// With no bucket specified (a connection that starts from the root), it verifies with
/// `ListBuckets` — because showing the root listing needs that permission anyway.
#[test]
fn test_probe_auth_falls_back_to_list_buckets_at_the_root() {
    let mut server = mockito::Server::new();
    let url = url::Url::parse(&server.url()).unwrap();
    let list_all = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListAllMyBucketsResult><Buckets/></ListAllMyBucketsResult>")
        .expect(1)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    conns
        .probe_auth(
            url.host_str().unwrap(),
            url.port().unwrap(),
            false,
            None,
            &access_key("AKIA1"),
        )
        .expect("with the root specified, it verifies with ListBuckets");

    list_all.assert();
}

#[test]
fn test_resolve_unregistered_endpoint_reports_not_connected() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    // `dyn FileSystem` does not implement Debug, so check with a match.
    match conns.resolve("s3.example.com", 443, "AKIA1", true) {
        Err(AppError::ConnectionNotRegistered(_)) => {}
        Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
        Ok(_) => panic!("an unregistered endpoint should not resolve"),
    }
}

/// An input that omits the access key ID (`s3://host/bucket`) may be resolved if there is
/// **exactly one** registration for that host.
#[test]
fn test_resolve_without_access_key_uses_the_only_registered_connection() {
    let mine = endpoint_profile("s3.example.com", 443, "AKIA1", true);
    // A different host, scheme or port is dropped by the narrowing.
    let profiles = vec![
        endpoint_profile("other.example.com", 443, "AKIA9", true),
        endpoint_profile("s3.example.com", 443, "AKIA9", false),
        endpoint_profile("s3.example.com", 444, "AKIA9", true),
        mine.clone(),
    ];

    let selected = select_profile(profiles, scheme_str(true), "s3.example.com", 443, "")
        .expect("it can be narrowed down if there is only one registration");
    assert_eq!(selected.username, mine.username);
    assert_eq!(selected.host, "s3.example.com");

    let only = select_profile(
        vec![mine.clone()],
        scheme_str(true),
        "s3.example.com",
        443,
        "",
    )
    .expect("a Vec with just one entry also resolves");
    assert_eq!(only.username.as_deref(), Some("AKIA1"));
}

/// **When the same endpoint has several accounts, the first is not silently picked.** Picking one
/// would delete or overwrite with an unintended account.
#[test]
fn test_resolve_without_access_key_is_ambiguous_when_several_are_registered() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    for id in ["AKIA1", "AKIA2"] {
        let mut profile = endpoint_profile("s3.example.com", 443, id, true);
        profile.credential_kind = Some(CredentialKind::AccessKey);
        conns.repository.upsert_profile(&profile).unwrap();
    }

    match conns.resolve("s3.example.com", 443, "", true) {
        Err(AppError::ConnectionAmbiguous { endpoint, count }) => {
            assert_eq!(count, 2);
            assert_eq!(endpoint, "s3://s3.example.com:443");
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("it should not be able to decide which account is meant"),
    }
}

/// `s3://` and `s3http://` are different endpoints. A registration of one must not resolve the
/// other.
#[test]
fn test_secure_and_plain_do_not_resolve_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let mut profile = endpoint_profile("host", 443, "AKIA1", true);
    profile.credential_kind = Some(CredentialKind::AccessKey);
    conns.repository.upsert_profile(&profile).unwrap();

    match conns.resolve("host", 443, "AKIA1", false) {
        Err(AppError::ConnectionNotRegistered(endpoint)) => {
            assert_eq!(endpoint, "s3http://host:443");
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("the plain side should be unregistered"),
    }
}
