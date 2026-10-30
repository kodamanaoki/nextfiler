//! [`connections`](super) の単体テスト。
//!
//! DPAPI を伴う保存はユーザーの実データ領域へ書くため、保存する経路は実データと衝突しない
//! `.invalid` のログイン名だけで確かめ、終わったら後片付けする（テストごとに別のログイン名を
//! 使う＝並列実行で同じ DPAPI ファイルを奪い合わない）。サーバーは mockito の `cs`。

use super::*;
use crate::domain::credential::CredentialKind;
use crate::infrastructure::mega_filesystem::test_support::{CS_PATH, MASTER, ME};
use mockito::{Matcher, Mock, Server, ServerGuard};
use serde_json::json;
use std::path::Path;

/// `resume_session` の応答に載せるセッション鍵（保存用バイト列の中のマスター鍵を包む鍵）。
const SEK: [u8; 16] = [0x44; 16];

fn connections(dir: &Path, server: &ServerGuard) -> MegaConnections {
    MegaConnections::with_repository(
        MegaConnectionRepository::with_profile_path(dir.join("mega.json")),
        server.url(),
    )
}

/// 保存したセッション（マスター鍵は `ECB(SEK, マスター鍵)` の形でしか入らない）。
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

/// `cs` のうち本文に `"a":"<command>"` を持つもの。
fn command_mock(server: &mut ServerGuard, command: &str, body: String, expect: usize) -> Mock {
    server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(format!(r#""a":"{command}""#)))
        .with_body(body)
        .expect(expect)
        .create()
}

/// セッション再開（`us`）の成功応答。
fn resume_ok(server: &mut ServerGuard, expect: usize) -> Mock {
    command_mock(
        server,
        "us",
        json!([{ "u": ME, "sek": b64_encode(&SEK) }]).to_string(),
        expect,
    )
}

/// 後片付け: 実データ領域の DPAPI ファイルとプロファイルを消す。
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
    // 大小だけが違うログイン名は同じ接続。
    assert_eq!(
        profile.credential_key(),
        endpoint_profile("me@example.com").credential_key()
    );
    let empty = endpoint_profile("");
    assert_eq!((empty.username, empty.path), (None, None));
}

/// 句読点だけが違うログイン名が同じ `credential_key`（＝同じ DPAPI ファイル）に潰れないこと。
/// `credential_key` は英数字と `-` 以外を `_` にするので、`path` へ生のログイン名を入れると衝突する。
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
        "同一ログイン名は同じキー"
    );
}

/// 保存したセッションをサーバーで確かめてからプロファイルと DPAPI へ保存し、`forget` でサーバー側の
/// セッションを閉じて（`sml`）資格情報・プロファイルを消す。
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

/// 直近の `forget` が起こした「サーバー側のセッションを閉じる」スレッドの完了を待つ。
fn wait_close(conns: &MegaConnections) {
    if let Some(handle) = conns.last_close.lock().unwrap().take() {
        handle.join().unwrap();
    }
}

/// `sml` が失敗しても削除は続ける（ベストエフォート）。
#[test]
fn forget_sends_sml_best_effort() {
    let login = "forget-sml@nextfiler.invalid";
    let mut server = Server::new();
    let _resume = resume_ok(&mut server, 1);
    // サーバーが -9（ENOENT）を返しても、資格情報とプロファイルは消える。
    let logout = command_mock(&mut server, "sml", "[-9]".to_string(), 1);
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path(), &server);
    let profile = endpoint_profile(login);
    conns.register(&profile, credential(login), true).unwrap();

    conns.forget(&profile).unwrap();
    // 削除は閉じる通信を待たずに終わっている。
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
    wait_close(&conns);
    logout.assert();
    cleanup(&conns, login);
}

/// 未接続でも、保存したセッションを再開して閉じる。保存が無ければ通信しない。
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

    // 保存が無い接続の forget は何も送らない（冪等）。閉じるスレッドも起こさない。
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
        "プロファイルは残る（資格情報だけが無い）"
    );
    cleanup(&conns, login);
}

/// セッション以外の資格情報は受け付けず、何も永続化しない。失効したセッションも保存しない。
#[test]
fn register_persists_nothing_for_a_wrong_or_expired_credential() {
    let login = "register-reject@nextfiler.invalid";
    let mut server = Server::new();
    // 再開は失効（-15 ESID）。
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
    assert!(conns.list().is_empty(), "拒否したらプロファイルも書かない");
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
    // プロファイルが無い。
    assert!(matches!(
        conns.resolve(login),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    // プロファイルはあるが資格情報が無い（保存しない選択）。
    let mut profile = endpoint_profile(login);
    profile.credential_kind = Some(CredentialKind::MegaSession);
    conns.repository.upsert_profile(&profile).unwrap();
    assert!(matches!(
        conns.resolve(login),
        Err(AppError::ConnectionNotRegistered(_))
    ));
    cleanup(&conns, login);
}

/// キャッシュに無ければ保存したセッションを再開して FS にし、以後はキャッシュを返す（再開は 1 回）。
/// ログイン名の大小は区別しない。`login` が空なら登録が 1 件のときだけ解決する。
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
    // 解決（UI スレッド）では通信しない。再開は最初の操作で 1 回だけ。
    assert!(!resume.matched(), "resolve がセッションを再開した");
    assert!(conns.is_mounted(&profile));
    // `f` のモックは無いので一覧の取得は失敗するが、その前に再開は済む。
    let _ = fs.try_exists(Path::new("/"));
    let _ = fs.try_exists(Path::new("/"));
    resume.assert();

    // 切断するとキャッシュから外れ、掴んでいた FS は無効化される。保存は残る。
    conns.disconnect(&profile);
    assert!(!conns.is_mounted(&profile));
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(conns.repository.load_credential(&profile).is_some());
    cleanup(&conns, login);
}

/// 失効したセッションは `Unauthorized` で、保存した資格情報は消さない（一時的な失敗で失わない）。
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

    // 解決は通信しないので成功し、失効は最初の操作で分かる。
    let fs = conns.resolve(login).unwrap();
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::Unauthorized)
    ));
    assert!(fs.is_session_expired());
    // 次の解決は（通信せずに）失効を返す＝アドレスバーは接続ダイアログへ案内する。失効した FS は
    // キャッシュから外れて無効化される。資格情報は消さない。
    assert!(matches!(conns.resolve(login), Err(AppError::Unauthorized)));
    assert!(!conns.is_mounted(&profile));
    assert!(matches!(
        fs.try_exists(Path::new("/")),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(conns.repository.load_credential(&profile).is_some());
    // その次の解決は保存済みセッションから作り直す（再ログインで上書きされるまでの間も詰まらない）。
    assert!(conns.resolve(login).is_ok());
    cleanup(&conns, login);
}

/// 接続ダイアログの直後（`register`）の確かめは対話用の方針で行うが、FS が持ち続けるクライアントは
/// **既定の方針**（ワーカーの転送で早めに諦めない）。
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
    assert!(
        fs.client().session().is_some(),
        "再開済みのセッションを持つ"
    );
    cleanup(&conns, login);
}

/// `sid` のバイトだけ違うセッション（ログインし直すたびに別のセッションになる MEGA の再現）。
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

/// そのセッション（`sid`）での再開（`us`）にだけ `body` を返す。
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

/// #2885: 同じログイン名でログインし直した登録（接続管理の編集で何も変えずに OK 等）は、セッションが
/// 別物でも配ったインスタンスを置き換えない——retire すると、それを握って実行中のジョブが次の
/// ファイルで `FileSystemRetired` になって途中で落ちる。保ったインスタンスは新しいセッションで動く。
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
        "同じログイン名の再登録は、配布済みのインスタンスを返す"
    );
    assert!(Arc::ptr_eq(&handed_out, &conns.resolve(login).unwrap()));
    assert_eq!(
        handed_out.client().session().map(|s| s.sid),
        Some(b64_encode(&[0x22u8; 43])),
        "保ったインスタンスは、確かめたばかりの新しいセッションで動く"
    );
    assert!(
        !matches!(
            handed_out.try_exists(Path::new("/")),
            Err(AppError::FileSystemRetired(_))
        ),
        "配布済みのインスタンスは retire されていない"
    );
    cleanup(&conns, login);
}

/// 解決しただけ（保存済みセッション未再開）の FS へ再登録しても、インスタンスは保ったまま新しい
/// セッションで動く——旧セッションがサーバー側で死んでいても、再ログイン 1 回で直る。保存される
/// のも新しいセッションで、使うセッションと揃う。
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
    // 操作は保存済みの旧セッションを再開しにいかない（失効していても Unauthorized にならない）。
    assert!(!matches!(
        handed_out.try_exists(Path::new("/")),
        Err(AppError::Unauthorized | AppError::FileSystemRetired(_))
    ));
    assert!(!old_resume.matched(), "捨てたはずの旧セッションを再開した");
    assert!(!handed_out.is_session_expired());
    assert_eq!(
        handed_out.client().session().map(|s| s.sid),
        Some(b64_encode(&[0x22u8; 43]))
    );
    assert_eq!(
        conns.repository.load_credential(&profile),
        Some(credential_with_sid(login, 0x22)),
        "保存されるのは新しいセッション"
    );
    cleanup(&conns, login);
}

/// 失効したセッションの FS は、同じログイン名でも再登録で置き換えて retire する（再ログインの目的が
/// まさにその置き換え）。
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
        "キャッシュ上の現行インスタンスは再登録で返った FS"
    );
    cleanup(&conns, login);
}

/// 解決しただけ（セッション未再開）の接続を削除すると、保存済みセッションを再開してから閉じる。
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
    assert!(fs.client().session().is_none(), "前提: 解決では再開しない");

    conns.forget(&profile).unwrap();
    wait_close(&conns);
    resume.assert();
    logout.assert();
    assert_eq!(conns.repository.load_credential(&profile), None);
    cleanup(&conns, login);
}

/// 再開が（失効以外の理由で）失敗しても保留を残し、次の操作で再開し直す。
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
            // 1 回目は一時的な失敗（-18 ETEMPUNAVAIL）、2 回目から成功。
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

    assert!(fs.try_exists(Path::new("/")).is_err(), "1 回目の再開は失敗");
    assert!(fs.client().session().is_none());
    assert!(!fs.is_session_expired(), "一時的な失敗は失効と読まない");
    // 2 回目の操作で再開し直す（`f` のモックは無いので一覧の取得は失敗してよい）。
    let _ = fs.try_exists(Path::new("/"));
    assert!(fs.client().session().is_some());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    cleanup(&conns, login);
}

/// 資格情報・コードの拒否は `AuthenticationError`（`us0` が -9）。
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
