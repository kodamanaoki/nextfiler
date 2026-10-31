//! Unit tests of [`connections`](super).
//!
//! Saving with DPAPI writes to the user's real data area, so the routes that save are checked only
//! with `.invalid` sign-in names that do not collide with real data, and cleaned up afterward (each
//! test uses a different sign-in name = parallel runs do not fight over the same DPAPI file). The
//! server is mockito's `cs`.

use super::*;
use crate::domain::credential::CredentialKind;
use crate::infrastructure::mega_filesystem::test_support::{CS_PATH, MASTER, ME};
use mockito::{Matcher, Mock, Server, ServerGuard};
use serde_json::json;
use std::path::Path;

/// The session key put in the response of `resume_session` (the key that wraps the master key in
/// the saved byte sequence).
const SEK: [u8; 16] = [0x44; 16];

fn connections(dir: &Path, server: &ServerGuard) -> MegaConnections {
    MegaConnections::with_repository(
        MegaConnectionRepository::with_profile_path(dir.join("mega.json")),
        server.url(),
    )
}

/// A saved session (the master key goes in only in the form `ECB(SEK, master key)`).
fn credential(login: &str) -> Credential {
    session_credential(
        login,
        &MegaSession {
            sid: b64_encode(&[0x21u8; 43]),
            master_key: MASTER,
            user_handle: ME.to_string(),
            rsa: None,
            session_key: Some(SEK),
        },
    )
}

/// The `cs` requests whose body has `"a":"<command>"`.
fn command_mock(server: &mut ServerGuard, command: &str, body: String, expect: usize) -> Mock {
    server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(format!(r#""a":"{command}""#)))
        .with_body(body)
        .expect(expect)
        .create()
}

/// The success response of resuming a session (`us`).
fn resume_ok(server: &mut ServerGuard, expect: usize) -> Mock {
    command_mock(
        server,
        "us",
        json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string(),
        expect,
    )
}

/// Cleanup: deletes the DPAPI file and the profile in the real data area.
fn cleanup(conns: &MegaConnections, login: &str) {
    let profile = endpoint_profile(login);
    let _ = conns.repository.delete_credential(&profile);
    let _ = conns.repository.delete_profile(&profile);
}

#[test]
fn endpoint_profile_is_fixed_host_plus_login() {
    let profile = endpoint_profile("  Me@Example.COM ");
    assert_eq!(profile.scheme, "mega");
    assert_eq!(profile.host, "mega.nz");
    assert_eq!(profile.port, None);
    assert_eq!(profile.username.as_deref(), Some("me@example.com"));
    // Sign-in names that differ only in case are the same connection.
    assert_eq!(
        profile.credential_key(),
        endpoint_profile("me@example.com").credential_key()
    );
    let empty = endpoint_profile("");
    assert_eq!((empty.username, empty.path), (None, None));
}

/// Sign-in names that differ only in punctuation must not collapse into the same `credential_key`
/// (= the same DPAPI file). `credential_key` turns everything other than alphanumerics and `-` into
/// `_`, so putting the raw sign-in name into `path` would collide.
#[test]
fn credential_key_distinguishes_similar_emails() {
    let key = |login: &str| endpoint_profile(login).credential_key();
    let dot = key("john.doe@corp.example");
    let underscore = key("john_doe@corp.example");
    let plus = key("john+doe@corp.example");
    assert_ne!(dot, underscore);
    assert_ne!(dot, plus);
    assert_ne!(underscore, plus);
    assert_eq!(
        dot,
        key("john.doe@corp.example"),
        "the same sign-in name gives the same key"
    );
}

/// Checks the saved session against the server and then saves it to the profile and DPAPI, and
/// `forget` closes the server-side session (`sml`) and deletes the credentials and the profile.
#[test]
fn register_saves_and_forget_deletes() {
    let login = "register-saves@nextfiler.invalid";
    let mut server = Server::new();
    let resume = resume_ok(&mut server, 1);
    let logout = command_mock(&mut server, "sml", "[0]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);
    let credential = credential(login);
    assert!(matches!(&credential, Credential::MegaSession { session, .. } if !session.is_empty()));

    let fs = conns.register(&profile, credential.clone(), true).unwrap();
    resume.assert();
    assert_eq!(fs.login(), login);
    assert_eq!(conns.repository.load_credential(&profile), Some(credential));
    let saved = conns.list();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].credential_kind, Some(CredentialKind::MegaSession));
    assert!(conns.is_mounted(&profile));

    conns.forget(&profile).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
    assert!(!conns.is_mounted(&profile));
    wait_close(&conns);
    logout.assert();
    cleanup(&conns, login);
}

/// Waits for the thread that "closes the server-side session", started by the latest `forget`, to
/// finish.
fn wait_close(conns: &MegaConnections) {
    if let Some(handle) = conns.last_close.lock().unwrap().take() {
        handle.join().unwrap();
    }
}

/// The deletion continues even if `sml` fails (best effort).
#[test]
fn forget_sends_sml_best_effort() {
    let login = "forget-sml@nextfiler.invalid";
    let mut server = Server::new();
    let _resume = resume_ok(&mut server, 1);
    // Even if the server returns -9 (ENOENT), the credentials and the profile are deleted.
    let logout = command_mock(&mut server, "sml", "[-9]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);
    conns.register(&profile, credential(login), true).unwrap();

    conns.forget(&profile).unwrap();
    // The deletion has finished without waiting for the closing communication.
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
    wait_close(&conns);
    logout.assert();
    cleanup(&conns, login);
}

/// Even when not connected, it resumes the saved session and closes it. If nothing is saved, it
/// does not communicate.
#[test]
fn forget_of_unmounted_connection_resumes_then_closes_the_session() {
    let login = "forget-unmounted@nextfiler.invalid";
    let mut server = Server::new();
    let resume = resume_ok(&mut server, 1);
    let logout = command_mock(&mut server, "sml", "[0]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential(login))
        .unwrap();
    assert!(!conns.is_mounted(&profile));

    conns.forget(&profile).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
    wait_close(&conns);
    resume.assert();
    logout.assert();

    // A forget of a connection with nothing saved sends nothing (idempotent). It does not start the
    // closing thread either.
    conns.forget(&profile).unwrap();
    assert!(conns.last_close.lock().unwrap().is_none());
    cleanup(&conns, login);
}

#[test]
fn register_without_save_deletes_the_stored_credential() {
    let login = "register-nosave@nextfiler.invalid";
    let mut server = Server::new();
    let _resume = resume_ok(&mut server, 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);
    let credential = credential(login);
    conns
        .repository
        .save_credential(&profile, &credential)
        .unwrap();

    conns.register(&profile, credential, false).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert_eq!(
        conns.list().len(),
        1,
        "the profile remains (only the credentials are gone)"
    );
    cleanup(&conns, login);
}

/// Credentials other than a session are not accepted and nothing is persisted. An expired session is
/// not saved either.
#[test]
fn register_persists_nothing_for_a_wrong_or_expired_credential() {
    let login = "register-reject@nextfiler.invalid";
    let mut server = Server::new();
    // Resuming is expired (-15 ESID).
    let _resume = command_mock(&mut server, "us", "[-15]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);

    let password = Credential::UsernamePassword {
        username: login.to_string(),
        domain: None,
        password: "p".to_string(),
    };
    assert!(matches!(
        conns.register(&profile, password, true),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    assert!(matches!(
        conns.register(&profile, credential(login), true),
        Err(AppError::Unauthorized)
    ));
    assert!(
        conns.list().is_empty(),
        "on a rejection the profile is not written either"
    );
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(!conns.is_mounted(&profile));
    cleanup(&conns, login);
}

#[test]
fn resolve_without_credential_is_not_registered() {
    let login = "resolve-none@nextfiler.invalid";
    let server = Server::new();
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    // There is no profile.
    assert!(matches!(
        conns.resolve(login),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    // There is a profile but no credentials (the choice not to save).
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    assert!(matches!(
        conns.resolve(login),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    cleanup(&conns, login);
}

/// If not in the cache, it resumes the saved session and makes it an FS, and from then on returns
/// the cache (resuming happens once). The case of the sign-in name is not distinguished. If `login`
/// is empty, it resolves only when there is exactly one registration.
#[test]
fn resolve_resumes_the_stored_session_once() {
    let login = "resolve-resume@nextfiler.invalid";
    let mut server = Server::new();
    let resume = resume_ok(&mut server, 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential(login))
        .unwrap();

    let fs = conns.resolve("Resolve-Resume@NextFiler.invalid").unwrap();
    assert_eq!(fs.login(), login);
    assert!(Arc::ptr_eq(&fs, &conns.resolve(login).unwrap()));
    assert!(Arc::ptr_eq(&fs, &conns.resolve("").unwrap()));
    // Resolution (the UI thread) does not communicate. Resuming happens only once, on the first
    // operation.
    assert!(!resume.matched(), "resolve resumed the session");
    assert!(conns.is_mounted(&profile));
    // There is no mock for `f`, so fetching the listing fails, but resuming is done before that.
    let _ = fs.try_exists(Path::new("/"));
    let _ = fs.try_exists(Path::new("/"));
    resume.assert();

    // Disconnecting removes it from the cache, and the FS that was held is invalidated. The saved
    // data remains.
    conns.disconnect(&profile);
    assert!(!conns.is_mounted(&profile));
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(conns.repository.load_credential(&profile).is_some());
    cleanup(&conns, login);
}

/// An expired session is `Unauthorized`, and the saved credentials are not deleted (not lost to a
/// transient failure).
#[test]
fn resolve_keeps_the_credential_when_the_session_expired() {
    let login = "resolve-expired@nextfiler.invalid";
    let mut server = Server::new();
    let _resume = command_mock(&mut server, "us", "[-15]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential(login))
        .unwrap();

    // Resolution does not communicate so it succeeds, and the expiry is found on the first
    // operation.
    let fs = conns.resolve(login).unwrap();
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::Unauthorized)
    ));
    assert!(fs.is_session_expired());
    // The next resolution returns the expiry (without communicating) = the address bar guides the
    // user to the connection dialog. The expired FS is removed from the cache and invalidated. The
    // credentials are not deleted.
    assert!(matches!(conns.resolve(login), Err(AppError::Unauthorized)));
    assert!(!conns.is_mounted(&profile));
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(conns.repository.load_credential(&profile).is_some());
    // The resolution after that rebuilds from the saved session (so it does not get stuck even
    // until it is overwritten by a new sign-in).
    assert!(conns.resolve(login).is_ok());
    cleanup(&conns, login);
}

/// The check right after the connection dialog (`register`) is done with the interactive policy,
/// but the client the FS keeps holding has the **default policy** (it does not give up early in a
/// worker's transfers).
#[test]
fn register_hands_the_fs_a_client_with_the_default_policy() {
    let login = "register-policy@nextfiler.invalid";
    let mut server = Server::new();
    let _resume = resume_ok(&mut server, 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);
    let fs = conns.register(&profile, credential(login), false).unwrap();
    assert_eq!(fs.client().retry_policy(), RetryPolicy::default());
    assert!(fs.client().session().is_some(), "holds a resumed session");
    cleanup(&conns, login);
}

/// A session that differs only in the `sid` byte (a reproduction of MEGA, where every new sign-in
/// gives a different session).
fn credential_with_sid(login: &str, sid_byte: u8) -> Credential {
    session_credential(
        login,
        &MegaSession {
            sid: b64_encode(&[sid_byte; 43]),
            master_key: MASTER,
            user_handle: ME.to_string(),
            rsa: None,
            session_key: Some(SEK),
        },
    )
}

/// Returns `body` only for a resume (`us`) with that session (`sid`).
fn resume_with_sid(server: &mut ServerGuard, sid_byte: u8, body: String) -> Mock {
    let sid = b64_encode(&[sid_byte; 43]);
    server
        .mock(
            "POST",
            Matcher::Regex(format!(r"^/cs\?id=[a-z]{{10}}&sid={sid}$")),
        )
        .match_body(Matcher::Regex(r#""a":"us""#.into()))
        .with_body(body)
        .create()
}

/// #2885: A registration after signing in again with the same sign-in name (such as OK in the
/// connection management edit without changing anything) does not replace the instance already
/// handed out even if the session is different — retiring it would make a running job that holds it
/// get `FileSystemRetired` on the next file and fail midway. The instance that is kept runs on the
/// new session.
#[test]
fn reregistering_the_same_login_keeps_the_filesystem_already_handed_out() {
    let login = "reregister-same@nextfiler.invalid";
    let mut server = Server::new();
    let ok = json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string();
    let _first = resume_with_sid(&mut server, 0x21, ok.clone());
    let _second = resume_with_sid(&mut server, 0x22, ok);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);

    let handed_out = conns
        .register(&profile, credential_with_sid(login, 0x21), false)
        .unwrap();
    let again = conns
        .register(&profile, credential_with_sid(login, 0x22), false)
        .unwrap();

    assert!(
        Arc::ptr_eq(&handed_out, &again),
        "re-registering the same sign-in name returns the instance already handed out"
    );
    assert!(Arc::ptr_eq(&handed_out, &conns.resolve(login).unwrap()));
    assert_eq!(
        handed_out.client().session().map(|s| s.sid),
        Some(b64_encode(&[0x22u8; 43])),
        "the instance that is kept runs on the newly verified session"
    );
    assert!(
        !matches!(
            handed_out.try_exists(Path::new("/")),
            Err(AppError::FileSystemRetired(_))
        ),
        "the instance already handed out has not been retired"
    );
    cleanup(&conns, login);
}

/// Even when re-registering onto an FS that was only resolved (the saved session not resumed yet),
/// the instance is kept and runs on the new session — even if the old session is dead on the server
/// side, one new sign-in fixes it. What is saved is also the new session, matching the session in use.
#[test]
fn reregistering_over_an_unresumed_session_switches_it_to_the_new_one() {
    let login = "reregister-pending@nextfiler.invalid";
    let mut server = Server::new();
    let old_resume = resume_with_sid(&mut server, 0x21, "[-15]".to_string());
    let _new_resume = resume_with_sid(
        &mut server,
        0x22,
        json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string(),
    );
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential_with_sid(login, 0x21))
        .unwrap();
    let handed_out = conns.resolve(login).unwrap();

    let again = conns
        .register(&profile, credential_with_sid(login, 0x22), true)
        .unwrap();

    assert!(Arc::ptr_eq(&handed_out, &again));
    // An operation does not go to resume the old saved session (even if it has expired, it does not
    // become Unauthorized).
    assert!(!matches!(
        handed_out.try_exists(Path::new("/")),
        Err(AppError::Unauthorized | AppError::FileSystemRetired(_))
    ));
    assert!(
        !old_resume.matched(),
        "resumed the old session that should have been discarded"
    );
    assert!(!handed_out.is_session_expired());
    assert_eq!(
        handed_out.client().session().map(|s| s.sid),
        Some(b64_encode(&[0x22u8; 43]))
    );
    assert_eq!(
        conns.repository.load_credential(&profile),
        Some(credential_with_sid(login, 0x22)),
        "what is saved is the new session"
    );
    cleanup(&conns, login);
}

/// The FS of an expired session is replaced and retired by re-registration even with the same sign-in
/// name (the very purpose of signing in again is that replacement).
#[test]
fn reregistering_over_an_expired_session_replaces_and_retires_it() {
    let login = "reregister-expired@nextfiler.invalid";
    let mut server = Server::new();
    let _expired = resume_with_sid(&mut server, 0x21, "[-15]".to_string());
    let _fresh = resume_with_sid(
        &mut server,
        0x22,
        json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string(),
    );
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential_with_sid(login, 0x21))
        .unwrap();
    let stale = conns.resolve(login).unwrap();
    assert!(matches!(
        stale.try_exists(Path::new("/")),
        Err(AppError::Unauthorized)
    ));
    assert!(stale.is_session_expired());

    let current = conns
        .register(&profile, credential_with_sid(login, 0x22), false)
        .unwrap();

    assert!(!Arc::ptr_eq(&stale, &current));
    assert!(matches!(
        stale.try_exists(Path::new("/")),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(
        Arc::ptr_eq(&current, &conns.resolve(login).unwrap()),
        "the current instance in the cache is the FS returned by the re-registration"
    );
    cleanup(&conns, login);
}

/// Deleting a connection that was only resolved (session not resumed) resumes the saved session and
/// then closes it.
#[test]
fn forget_right_after_resolve_resumes_then_closes_the_session() {
    let login = "forget-pending@nextfiler.invalid";
    let mut server = Server::new();
    let resume = resume_ok(&mut server, 1);
    let logout = command_mock(&mut server, "sml", "[0]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential(login))
        .unwrap();
    let fs = conns.resolve(login).unwrap();
    assert!(
        fs.client().session().is_none(),
        "premise: resolution does not resume"
    );

    conns.forget(&profile).unwrap();
    wait_close(&conns);
    resume.assert();
    logout.assert();
    assert_eq!(conns.repository.load_credential(&profile), None);
    cleanup(&conns, login);
}

/// Even if resuming fails (for a reason other than expiry), the pending state is kept and resuming
/// is retried on the next operation.
#[test]
fn a_failed_resume_is_retried_by_the_next_operation() {
    let login = "resume-retry@nextfiler.invalid";
    let mut server = Server::new();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    let ok_body = json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string();
    let _us = server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(r#""a":"us""#.into()))
        .with_body_from_request(move |_| {
            // The first time is a transient failure (-18 ETEMPUNAVAIL), and it succeeds from the
            // second time.
            if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                b"[-18]".to_vec()
            } else {
                ok_body.clone().into_bytes()
            }
        })
        .expect(2)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    conns
        .repository
        .save_credential(&profile, &credential(login))
        .unwrap();
    let fs = conns.resolve(login).unwrap();

    assert!(
        fs.try_exists(Path::new("/")).is_err(),
        "the first resume fails"
    );
    assert!(fs.client().session().is_none());
    assert!(
        !fs.is_session_expired(),
        "a transient failure is not read as expiry"
    );
    // Resume again on the second operation (there is no mock for `f`, so fetching the listing may
    // fail).
    let _ = fs.try_exists(Path::new("/"));
    assert!(fs.client().session().is_some());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    cleanup(&conns, login);
}

/// A rejection of the credentials or the code is `AuthenticationError` (`us0` gives -9).
#[test]
fn login_rejection_is_an_authentication_error() {
    let mut server = Server::new();
    let _us0 = command_mock(&mut server, "us0", "[-9]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    assert!(matches!(
        conns.login("nobody@nextfiler.invalid", "pw", None),
        Err(AppError::AuthenticationError(_))
    ));
}
