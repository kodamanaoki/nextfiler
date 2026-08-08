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

#[test]
fn test_resolve_unregistered_endpoint_reports_not_connected() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    // `dyn FileSystem` は Debug を実装しないため match で確かめる。
    match conns.resolve("s3.example.com", 443, "AKIA1", true) {
        Err(AppError::CredentialsNotConfigured(_)) => {}
        Err(other) => panic!("expected CredentialsNotConfigured, got {other:?}"),
        Ok(_) => panic!("未登録エンドポイントは解決できないはず"),
    }
}

/// アクセスキー ID を省いた入力（`s3://host/bucket`）は、その host に登録が
/// **1 つだけ**なら解決してよい。
#[test]
fn test_resolve_without_access_key_uses_the_only_registered_connection() {
    let dir = tempfile::tempdir().unwrap();
    let conns = connections(dir.path());
    let mut profile = endpoint_profile("s3.example.com", 443, "AKIA1", true);
    profile.credential_kind = Some(CredentialKind::AccessKey);
    conns.repository.upsert_profile(&profile).unwrap();

    // 資格情報は保存していないので「未接続（資格情報なし）」まで進むこと自体が、
    // プロファイルの絞り込みが当たった証拠。
    match conns.resolve("s3.example.com", 443, "", true) {
        Err(AppError::CredentialsNotConfigured(message)) => {
            assert!(
                message.contains("no saved credential"),
                "プロファイルは見つかっているはず: {message}"
            );
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("資格情報が無いので構築できないはず"),
    }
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
        Err(AppError::CredentialsNotConfigured(message)) => {
            assert!(
                message.contains("2 saved connections"),
                "曖昧であることを伝える文面にする: {message}"
            );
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
        Err(AppError::CredentialsNotConfigured(message)) => {
            assert!(message.contains("not connected"), "got {message}");
        }
        Err(other) => panic!("got {other:?}"),
        Ok(_) => panic!("平文側は未登録のはず"),
    }
}
