//! [`connections`](super) の単体テスト。
//!
//! DPAPI を伴う保存はユーザーの実データ領域へ書くため、ここでは**保存を伴わない経路**
//! （プロファイルの組み立て・解決の分岐・資格情報種別のガード）だけを見る。
//! 実際の保存・復号は実機検証で確かめる。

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
    // **短いほうが HTTPS**（FTP / WebDAV とは逆）。
    assert_eq!(scheme_str(true), "s3");
    assert_eq!(scheme_str(false), "s3http");
    assert_eq!(default_port(true), 443);
    assert_eq!(default_port(false), 80);
}

/// アクセスキー ID が `credential_key` に効くこと。効かないと、同じエンドポイントの
/// 別アカウントが同じ DPAPI ファイルを奪い合う。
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

/// 実データディレクトリの DPAPI ファイルと衝突しないホスト名（`.invalid` は予約 TLD）。
const TEST_HOST: &str = "s3-registry-test.invalid";

/// **切断・削除は、既に配った `Arc` まで無効化する**（#1593）。
///
/// S3 はクライアントがアクセスキーを保持しているため、キャッシュから外すだけでは
/// 「一覧では未接続なのに、開いているタブからは消したはずの資格情報で操作できる」状態が
/// 残る。見るのはホルダーの状態ではなく、**配った側から操作できなくなること**。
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
            "手放した接続の FS は、配った先から操作できてはいけない"
        );
    }
}

/// #2877: 同じエンドポイントの再登録（接続管理の編集でアクセスキー ID を変えずにシークレット
/// キーを直した場合）は、既に配った旧インスタンスを無効化する。キャッシュの置き換えだけだと、
/// タブや実行中ジョブが掴んだ旧 FS が古いシークレットキーで通信を続けてしまう。
///
/// アクセスキー ID を変えた編集は identity ごと変わるので、ここではなく
/// `ConnectionManagerService::forget_replaced` の削除が旧インスタンスを無効化する。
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
        "置き換えられた旧インスタンスは、配った先から操作できてはいけない"
    );
    // current に get_item は呼ばない（実接続を試みるため）。キャッシュ上の現行であることだけ見る。
    let resolved = conns.resolve(TEST_HOST, 443, "AKIA1", true).unwrap();
    assert!(
        std::ptr::eq(
            Arc::as_ptr(&resolved) as *const (),
            Arc::as_ptr(&current) as *const ()
        ),
        "キャッシュ上の現行インスタンスは再登録で返った FS"
    );
    assert!(
        !std::ptr::eq(
            Arc::as_ptr(&handed_out) as *const (),
            Arc::as_ptr(&current) as *const ()
        ),
        "再登録で新しいインスタンスが作られる"
    );
}

/// #2877: 資格情報もユーザー名も変えない繋ぎ直し（接続管理の編集で何も変えずに OK 等）は、
/// 配ったインスタンスを置き換えない——retire すると、それを握って実行中のジョブが次のファイルで
/// `FileSystemRetired` になって途中で落ちる。同一インスタンスであることだけを見る
/// （`get_item` は実接続を試みるので呼ばない）。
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
        "同じ登録内容の再登録は、配布済みのインスタンスを返す"
    );
    let resolved = conns.resolve(TEST_HOST, 443, "AKIA1", true).unwrap();
    assert!(
        std::ptr::eq(
            Arc::as_ptr(&resolved) as *const (),
            Arc::as_ptr(&handed_out) as *const ()
        ),
        "キャッシュ上のインスタンスも配布済みのまま"
    );
}

/// #2877: アクセスキー ID を省いたパス（`s3://host/bucket`）の解決は、絞り込んだプロファイルの
/// キャッシュ済みインスタンスを返す。作り直すと、再登録で retire されたものをタブが掴み続け、
/// 付け替えの同一性比較も成り立たない（保存しない登録は資格情報が無いので作り直せず、
/// 未接続エラーになっていた）。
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

/// #1329: 切断はキャッシュから外すだけで、保存済み接続は残す。
#[test]
fn test_registry_disconnect_keeps_the_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let profile = endpoint_profile(TEST_HOST, 443, "AKIA1", true);

    // save_credentials=false: プロファイル JSON（一時パス）だけを書き、DPAPI は触らない。
    conns
        .register(TEST_HOST, 443, true, access_key("AKIA1"), false)
        .unwrap();
    assert!(ConnectionRegistry::is_mounted(&conns, &profile));

    ConnectionRegistry::disconnect(&conns, &profile);
    assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
    assert_eq!(
        ConnectionRegistry::list(&conns).len(),
        1,
        "切断で保存済み接続が消えてはいけない"
    );
}

/// #1329: 同じエンドポイントの別アカウントを巻き添えにしない
/// （S3 の identity はアクセスキー ID まで含む）。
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
        "別アカウントは残る: {rest:?}"
    );
    assert!(ConnectionRegistry::is_mounted(
        &conns,
        &endpoint_profile(TEST_HOST, 443, "AKIA2", true)
    ));
}

/// S3 はアクセスキー方式のみ。他の資格情報種別は署名を組めないので手前で弾く。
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

/// リージョンは署名の資格情報スコープに入るので、そのまま署名側へ渡ること。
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

/// **`probe_auth` は開始バケットが分かるならそれを列挙して検証する。**
///
/// `ListBuckets` に固定すると `s3:ListAllMyBuckets` を持たない最小権限キー
/// （特定バケットにだけ権限を与えた通常の構成）が接続を登録すらできない。別アクションなので、
/// バケットの一覧権限があっても 403 になる。
#[test]
fn test_probe_auth_uses_the_bucket_when_one_is_given() {
    let mut server = mockito::Server::new();
    let url = url::Url::parse(&server.url()).unwrap();
    // アカウント全体の一覧は拒否される（最小権限キーの再現）。
    let list_all = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>no ListAllMyBuckets</Message></Error>")
        .expect(0)
        .create();
    // 指定バケットの一覧は通る。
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
        .expect("バケット指定なら ListBuckets を投げずに検証できること");

    list_all.assert();
    list_bucket.assert();
}

/// バケット未指定（ルートから始める接続）は `ListBuckets` で検証する
/// ——ルート一覧を出すにはどのみちその権限が要るため。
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
        .expect("ルート指定なら ListBuckets で検証する");

    list_all.assert();
}

#[test]
fn test_resolve_unregistered_endpoint_reports_not_connected() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    // `dyn FileSystem` は Debug を実装しないため match で確かめる。
    match conns.resolve("s3.example.com", 443, "AKIA1", true) {
        Err(AppError::ConnectionNotRegistered(_)) => {}
        Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
        Ok(_) => panic!("未登録エンドポイントは解決できないはず"),
    }
}

/// アクセスキー ID を省いた入力（`s3://host/bucket`）は、その host に登録が
/// **1 つだけ**なら解決してよい。
#[test]
fn test_resolve_without_access_key_uses_the_only_registered_connection() {
    let mine = endpoint_profile("s3.example.com", 443, "AKIA1", true);
    // 別ホスト・別スキーム・別ポートは絞り込みで落ちること。
    let profiles = vec![
        endpoint_profile("other.example.com", 443, "AKIA9", true),
        endpoint_profile("s3.example.com", 443, "AKIA9", false),
        endpoint_profile("s3.example.com", 444, "AKIA9", true),
        mine.clone(),
    ];

    let selected = select_profile(profiles, scheme_str(true), "s3.example.com", 443, "")
        .expect("登録が 1 つだけなら絞り込める");
    assert_eq!(selected.username, mine.username);
    assert_eq!(selected.host, "s3.example.com");

    let only = select_profile(
        vec![mine.clone()],
        scheme_str(true),
        "s3.example.com",
        443,
        "",
    )
    .expect("1 件だけの Vec でも解決できる");
    assert_eq!(only.username.as_deref(), Some("AKIA1"));
}

/// **同じエンドポイントに複数アカウントがあるとき、黙って先頭を選ばない。**
/// 選ぶと意図しないアカウントで削除・上書きをしてしまう。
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
        Ok(_) => panic!("どのアカウントか決められないはず"),
    }
}

/// `s3://` と `s3http://` は別エンドポイント。片方の登録でもう片方が解決されないこと。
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
        Ok(_) => panic!("平文側は未登録のはず"),
    }
}
