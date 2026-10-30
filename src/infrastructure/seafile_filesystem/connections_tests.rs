//! [`connections`](super) の単体テスト。
//!
//! DPAPI を伴う保存はユーザーの実データ領域へ書くため、保存する経路は実データと衝突しない
//! `.invalid` ホストだけで確かめ、終わったら後片付けする。

use super::*;
use crate::domain::credential::CredentialKind;

/// 実データディレクトリの DPAPI ファイルと衝突しないホスト名（`.invalid` は予約 TLD）。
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

/// ユーザーと scheme が `credential_key` に効くこと。効かないと別アカウント／別 scheme が
/// 同じ DPAPI ファイル（トークン）を奪い合う。
#[test]
fn test_credential_key_distinguishes_user_and_scheme() {
    let a = endpoint_profile("h.example.com", 443, "a@example.com", true);
    let b = endpoint_profile("h.example.com", 443, "b@example.com", true);
    let plain = endpoint_profile("h.example.com", 443, "a@example.com", false);
    assert_eq!(a.scheme, "seafile");
    assert_eq!(a.username.as_deref(), Some("a@example.com"));
    assert_ne!(a.credential_key(), b.credential_key(), "user 違いは別キー");
    assert_ne!(
        a.credential_key(),
        plain.credential_key(),
        "scheme 違いは別キー"
    );
}

/// 句読点だけが違うユーザー名が同じ `credential_key`（＝同じ DPAPI ファイル）に潰れないこと。
/// `credential_key` は英数字と `-` 以外を `_` にするので、`path` へ生のユーザー名を入れると衝突する。
#[test]
fn test_credential_key_does_not_collide_on_punctuation() {
    let key = |user: &str| endpoint_profile("h.example.com", 443, user, true).credential_key();
    let dot = key("john.doe@corp.example");
    let underscore = key("john_doe@corp.example");
    let plus = key("john+doe@corp.example");
    assert_ne!(dot, underscore);
    assert_ne!(dot, plus);
    assert_ne!(underscore, plus);
    assert_eq!(dot, key("john.doe@corp.example"), "同一ユーザーは同じキー");
}

#[test]
fn test_endpoint_profile_omits_empty_user() {
    let profile = endpoint_profile("host", 80, "", false);
    assert_eq!(profile.username, None);
    assert_eq!(profile.path, None);
}

/// 保存物は `ApiToken` だけで、パスワードは経路上に現れない:
/// `register` が受けるのは `Credential`、`api_token` は `ApiToken` 以外を拒否する。
/// 拒否された場合は何も永続化されない。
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
    assert!(conns.list().is_empty(), "拒否したらプロファイルも書かない");
    assert!(api_token(None, "https://h:443").is_err());

    conns
        .register(&profile, api_token_credential("a@example.com"), false)
        .unwrap();
    let saved = conns.list();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].credential_kind, Some(CredentialKind::ApiToken));
}

/// `save = false` は、以前保存したトークンファイルを**削除する**（状態の宣言）。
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
        "保存しない選択でトークンファイルが残ってはいけない"
    );

    // save = true は保存する（後片付けに forget を使い、その削除も確かめる）。
    conns.register(&profile, credential.clone(), true).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), Some(credential));
    ConnectionRegistry::forget(&conns, &profile).unwrap();
    assert_eq!(conns.repository.load_credential(&profile), None);
    assert!(conns.list().is_empty());
}

/// 切断・削除は、既に配った `Arc` まで無効化する（#1593）。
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
            "手放した接続の FS は、配った先から操作できてはいけない"
        );
    }
}

/// #2885: 同じトークンでの繋ぎ直し（接続管理の編集で何も変えずに OK 等。トークンは利用者ごとに
/// 1 本なのでログインし直しても同じ値）は、配ったインスタンスを置き換えない——retire すると、
/// それを握って実行中のジョブが次のファイルで `FileSystemRetired` になって途中で落ちる。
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
        "同じ登録内容の再登録は、配布済みのインスタンスを返す"
    );
    let resolved = conns
        .resolve(TEST_HOST, 443, "same@example.com", true)
        .unwrap();
    assert!(
        Arc::ptr_eq(&resolved, &handed_out),
        "キャッシュ上のインスタンスも配布済みのまま"
    );
}

/// 別のトークンでの再登録（サーバー側でトークンを作り直した後の繋ぎ直し等）は、旧インスタンスを
/// 置き換えて retire する（古いトークンで通信を続けさせない）。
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
        "置き換えられた旧インスタンスは、配った先から操作できてはいけない"
    );
    assert!(!Arc::ptr_eq(&handed_out, &current));
    let resolved = conns
        .resolve(TEST_HOST, 443, "rotated@example.com", true)
        .unwrap();
    assert!(
        Arc::ptr_eq(&resolved, &current),
        "キャッシュ上の現行インスタンスは再登録で返った FS"
    );
}

/// 切断はキャッシュから外すだけで、保存済み接続は残す。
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

/// 同じサーバーの別アカウントを巻き添えにしない。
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
        Ok(_) => panic!("未登録エンドポイントは解決できないはず"),
    }
}

/// ユーザーを省いた入力は、その host に登録が 1 つだけなら絞り込みが当たる。
#[test]
fn test_resolve_without_user_uses_the_only_registered_connection() {
    let mine = endpoint_profile("seafile.example.com", 443, "a@example.com", true);
    // 別ホスト・別スキーム・別ポートは絞り込みで落ちること。
    let profiles = vec![
        endpoint_profile("other.example.com", 443, "z@example.com", true),
        endpoint_profile("seafile.example.com", 443, "z@example.com", false),
        endpoint_profile("seafile.example.com", 444, "z@example.com", true),
        mine.clone(),
    ];

    let selected = select_profile(profiles, scheme_str(true), "seafile.example.com", 443, "")
        .expect("登録が 1 つだけなら絞り込める");
    assert_eq!(selected.username, mine.username);
    assert_eq!(selected.host, "seafile.example.com");

    let only = select_profile(
        vec![mine.clone()],
        scheme_str(true),
        "seafile.example.com",
        443,
        "",
    )
    .expect("1 件だけの Vec でも解決できる");
    assert_eq!(only.username.as_deref(), Some("a@example.com"));
}

/// 複数アカウントがあるとき、黙って先頭を選ばない。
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
        Ok(_) => panic!("どのアカウントか決められないはず"),
    }
}

/// `seafile://` と `seafilehttp://` は別エンドポイント。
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
        Ok(_) => panic!("平文側は未登録のはず"),
    }
}

/// 登録済み（キャッシュ済み）なら保存が無くても解決できる。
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
    // user 空でも 1 件なら同じキャッシュを返す。
    let resolved = conns
        .resolve(TEST_HOST, 443, "", true)
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(Arc::ptr_eq(&registered, &resolved));
}

/// ログインの分類: 2FA 必須・拒否・成功（mockito）。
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
                "サーバー文言を詳細に載せる: {detail:?}"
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
