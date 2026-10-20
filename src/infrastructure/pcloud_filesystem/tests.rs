//! pCloud provider / FS のテスト（mockito）。
//!
//! FS レベルの API（`collect_directory` / `open_read` / `resolve_virtual_path`）は内部で
//! `block_on_async` を使うので、`#[tokio::test]` の中からは呼ばない（`rest_cloud_test_support`
//! 冒頭の注記）。FS レベルは同期の `#[test]` + `Server::new()`、provider レベルの非同期操作は
//! `#[tokio::test]` + `Server::new_async()` で書く。
//!
//! **共通の契約ハーネス（`rest_cloud_test_support::assert_contract` / `assert_api_contract`）には
//! 乗らない**（M2 時点）。ハーネスは (1) 一覧の folder/file id が接頭辞なしの `11` / `22`、
//! (2) 2 ページに分かれる一覧、(3) `create_file` / `copy_one` の成功、を固定で前提にしているが、
//! pCloud は id が `d11` / `f22` と接頭辞込みで、一覧はページング無し、書き込み系は M3 までは
//! 未実装のため。ここではハーネスが見ている項目を pCloud の綴りで個別に固定している。
//! 宣言と実装が対であることを見る [`assert_timestamp_declaration_matches_implementation`] だけは
//! provider の形に依らないので、そのまま通す。

use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    EmptyDirRemoval, FileSystem, FileType, NameEquivalence, TimestampSupport, WritableFileSystem,
    collect_directory,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider};
use crate::infrastructure::rest_cloud_test_support;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use models::{IdKind, extract_id, parse_id};
use std::io::{Read, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

// ─── 共通ヘルパー ─────────────────────────────────────────────────────────────

fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// 候補ホスト（ベース URL）を差し替えた provider。
fn provider_with_hosts(hosts: &[String]) -> PCloudProvider {
    let mut provider = PCloudProvider::create();
    provider.hosts = hosts.to_vec();
    provider
}

/// provider レベルテスト用の `CloudHttp`。`base_url` は pCloud では使われない（リージョンは
/// provider が決める）ので空でよい。
macro_rules! http {
    ($client:expr) => {
        CloudHttp {
            client: &$client,
            base_url: "",
            token: "dummy_token",
        }
    };
    ($client:expr, $token:expr) => {
        CloudHttp {
            client: &$client,
            base_url: "",
            token: $token,
        }
    };
}

/// FS レベルテスト用。候補ホストを mockito サーバーの URL へ差し替えた [`PCloudFileSystem`]。
fn create_test_fs(hosts: &[String]) -> PCloudFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::PCloud);
    let mut fs = PCloudFileSystem::new(auth_service);
    let hosts = hosts.to_vec();
    fs.provider_mut().hosts = hosts;
    fs
}

const INVALID_TOKEN: &str = r#"{"result":2094,"error":"Invalid 'access_token' provided."}"#;

/// `listfolder?folderid={id}&timeformat=timestamp`（nofiles なし）にだけ一致する正規表現。
fn listfolder_pattern(folder_id: u64) -> Matcher {
    Matcher::Regex(format!(
        r"^/listfolder\?folderid={folder_id}&timeformat=timestamp$"
    ))
}

/// `listfolder?folderid={id}&nofiles=1&timeformat=timestamp` にだけ一致する正規表現。
fn listfolder_nofiles_pattern(folder_id: u64) -> Matcher {
    Matcher::Regex(format!(
        r"^/listfolder\?folderid={folder_id}&nofiles=1&timeformat=timestamp$"
    ))
}

fn stat_pattern(file_id: u64) -> Matcher {
    Matcher::Regex(format!(r"^/stat\?fileid={file_id}&timeformat=timestamp$"))
}

const LIST_BODY: &str = r#"{"result":0,"metadata":{
    "id":"d0","name":"/","isfolder":true,"folderid":0,
    "contents":[
        {"id":"d11","name":"docs","isfolder":true,"folderid":11,"parentfolderid":0,
         "modified":1700000100,"created":1700000000},
        {"id":"f22","name":"memo.txt","isfolder":false,"fileid":22,"parentfolderid":0,
         "size":42,"modified":1704193445,"created":1699174923}
    ]}}"#;

fn epoch(secs: u64) -> Option<SystemTime> {
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

// ─── エラーの写像（HTTP 200 + 本文の result）──────────────────────────────────

/// **HTTP ステータスだけで判定する退行を捕まえる。** pCloud は失敗でも 200 を返し、本文の
/// `result` が 0 でないことでしか失敗を伝えない。ステータスだけを見る実装は、この応答を
/// 成功として読み、`metadata` が無いことで別のエラー（解析失敗）に化ける。
#[tokio::test]
async fn result_nonzero_on_http_200_is_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("GET", stat_pattern(7))
        .with_status(200)
        .with_body(r#"{"result":2009,"error":"File not found."}"#)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .get_metadata(&http!(client), Path::new("pcloud://f7"))
        .await
        .expect_err("result 2009 は HTTP 200 でも失敗");

    assert!(
        matches!(&err, AppError::PathNotFound(p) if p == "pcloud://f7"),
        "2009 は PathNotFound(pcloud://…) になるはずが {err:?}"
    );
    m.assert_async().await;
}

/// 存在しない folderid の `listfolder`（2005）は `PathNotFound`。
#[tokio::test]
async fn result_2005_on_listfolder_is_path_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(999))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d999"), None)
        .await
        .expect_err("2005 は失敗");

    assert!(
        matches!(&err, AppError::PathNotFound(p) if p == "pcloud://d999"),
        "2005 は PathNotFound になるはずが {err:?}"
    );
}

/// 認証・不在以外の `result` は `PCloudError` で、メソッド名・コード・文言を運ぶ。
#[tokio::test]
async fn other_result_codes_become_pcloud_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":2003,"error":"Access denied. You do not have permissions to perform this operation."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect_err("2003 は失敗");

    match err {
        AppError::PCloudError(m) => {
            assert!(m.contains("listfolder"), "メソッド名を含むはず: {m}");
            assert!(m.contains("2003"), "コードを含むはず: {m}");
            assert!(m.contains("Access denied"), "文言を含むはず: {m}");
        }
        other => panic!("PCloudError を期待: {other:?}"),
    }
}

/// HTTP 自体の失敗: 401 は `Unauthorized`、それ以外の非 200 は `PCloudError`。
#[tokio::test]
async fn http_level_failures_are_mapped() {
    let mut server = Server::new_async().await;
    let _unauthorized = server
        .mock("GET", listfolder_pattern(1))
        .with_status(401)
        .with_body("nope")
        .create_async()
        .await;
    let _server_error = server
        .mock("GET", listfolder_pattern(2))
        .with_status(500)
        .with_body("boom")
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("401");
    assert!(matches!(err, AppError::Unauthorized), "{err:?}");

    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d2"), None)
        .await
        .expect_err("500");
    assert!(
        matches!(&err, AppError::PCloudError(m) if m.contains("500")),
        "{err:?}"
    );
}

// ─── リージョン解決 ───────────────────────────────────────────────────────────

/// 候補 1 が 2094（リージョン違い）なら候補 2 へ進み、**解決後は候補 2 にしか飛ばない**。
/// 候補 1 のモックを `expect(1)` で見張る（初回の 1 回だけ）。
#[tokio::test]
async fn region_falls_back_to_second_host_on_2094() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    for round in 1..=2 {
        let (items, next) = provider
            .list_page(&http!(client), Path::new("pcloud://d0"), None)
            .await
            .unwrap_or_else(|e| panic!("{round} 回目の list_page は成功するはず: {e:?}"));
        assert_eq!(items.len(), 2, "{round} 回目");
        assert_eq!(next, None);
    }

    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

/// 解決済みキャッシュは**トークン単位**。別のトークンは未解決なので、候補 1 から試し直す。
#[tokio::test]
async fn region_cache_is_per_token() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // token_a: 候補 1 は 2094、候補 2 が通る。token_b: 候補 1 が通る。
    let _a1 = first
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_a")
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .create_async()
        .await;
    let _b1 = first
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_b")
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;
    let _a2 = second
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_a")
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    provider
        .list_page(&http!(client, "token_a"), Path::new("d0"), None)
        .await
        .expect("token_a は候補 2 で通る");
    provider
        .list_page(&http!(client, "token_b"), Path::new("d0"), None)
        .await
        .expect("token_b は候補 1 で通る（token_a の解決結果を引きずらない）");
    _b1.assert_async().await;
}

/// すべての候補が 2094 なら `Unauthorized`（トークンが本当に不正）。
#[tokio::test]
async fn both_regions_2094_is_unauthorized() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect_err("全候補 2094");

    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

/// 解決済みのホストが 2094 を返したら `Unauthorized`。**他の候補へ再試行しない**（解決済みの
/// ホストで認証が通らなくなった＝トークン失効であって、リージョン違いではない）。
#[tokio::test]
async fn cached_host_2094_is_unauthorized_without_reprobe() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // 1 回目（folderid=0）は候補 1 が通り、リージョンが候補 1 に解決される。
    let ok = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;
    // 2 回目（folderid=1）は解決済みの候補 1 が 2094 を返す。
    let revoked = first
        .mock("GET", listfolder_pattern(1))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    // 候補 2 は一度も叩かれてはならない。
    let untouched = second
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(0)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("1 回目は通る");
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("解決済みホストの 2094");

    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
    ok.assert_async().await;
    revoked.assert_async().await;
    untouched.assert_async().await;
}

/// 「Log in required」（1000）も認証失敗として扱う（解決済みホストでは `Unauthorized`）。
#[tokio::test]
async fn cached_host_login_required_is_unauthorized() {
    let mut server = Server::new_async().await;
    let _ok = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;
    let _revoked = server
        .mock("GET", listfolder_pattern(1))
        .with_status(200)
        .with_body(r#"{"result":1000,"error":"Log in required."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("1 回目は通る");
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("1000");
    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
}

// ─── 読み取り ─────────────────────────────────────────────────────────────────

/// `d` / `f` の id が `pcloud://d…` / `pcloud://f…` になり、サイズ・更新日時（Unix 秒）・
/// フォルダー判別が載る。ページングは無いのでカーソルは常に `None`。
#[tokio::test]
async fn list_page_maps_folders_and_files() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let (items, next) = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[0].path, Path::new("pcloud://d11"));
    assert_eq!(items[0].size, 0);
    assert_eq!(items[0].last_modified, epoch(1_700_000_100));

    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].path, Path::new("pcloud://f22"));
    assert_eq!(items[1].size, 42);
    assert_eq!(items[1].last_modified, epoch(1_704_193_445));
    assert_eq!(items[1].created, epoch(1_699_174_923));
    assert_ne!(
        items[1].created, items[1].last_modified,
        "作成日時と更新日時は別々に読む"
    );
    assert_eq!(next, None, "ページング無し: カーソルは常に None");
}

/// 親フォルダーは `pcloud://d…` でも裸の `d…`（ナビゲーション経由）でも同じ列挙になる。
#[tokio::test]
async fn list_page_accepts_bare_and_schemed_ids() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    for parent in ["pcloud://d0", "d0"] {
        provider
            .list_page(&http!(client), Path::new(parent), None)
            .await
            .unwrap_or_else(|e| panic!("{parent}: {e:?}"));
    }
    m.assert_async().await;
}

/// ファイルの id を列挙しようとしても要求は飛ばず `PathNotFound`（種別は id の接頭辞で判る）。
#[tokio::test]
async fn list_page_on_a_file_id_does_not_call_the_api() {
    let mut server = Server::new_async().await;
    let untouched = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(0)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://f22"), None)
        .await
        .expect_err("ファイル id は列挙できない");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    untouched.assert_async().await;
}

/// `get_metadata`: ファイル（`f`）は `stat`、フォルダー（`d`）は `nofiles=1` の `listfolder`。
/// ルートの名前（pCloud は `"/"`）はアプリ側の綴りへ揃う。
#[tokio::test]
async fn get_metadata_uses_stat_for_files_and_listfolder_for_folders() {
    let mut server = Server::new_async().await;
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"f22","name":"memo.txt","isfolder":false,
                "fileid":22,"parentfolderid":0,"size":42,"modified":1704193445,"created":1699174923}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("GET", listfolder_nofiles_pattern(11))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d11","name":"docs","isfolder":true,
                "folderid":11,"parentfolderid":0,"modified":1700000100,"created":1700000000}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let root = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0}}"#)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();

    let file = provider
        .get_metadata(&http!(client), Path::new("pcloud://f22"))
        .await
        .expect("stat");
    assert_eq!(file.name, "memo.txt");
    assert_eq!(file.file_type, FileType::File);
    assert_eq!(file.size, 42);

    let dir = provider
        .get_metadata(&http!(client), Path::new("d11"))
        .await
        .expect("listfolder nofiles");
    assert_eq!(dir.name, "docs");
    assert_eq!(dir.file_type, FileType::Directory);
    assert_eq!(dir.path, Path::new("pcloud://d11"));

    let root_item = provider
        .get_metadata(&http!(client), Path::new("pcloud://d0"))
        .await
        .expect("root");
    assert_eq!(
        root_item.name, "pCloud",
        "ルートの名前 `/` はアプリ側の綴りへ"
    );

    stat.assert_async().await;
    folder.assert_async().await;
    root.assert_async().await;
}

// ─── 名前の同一性・衝突検出 ───────────────────────────────────────────────────

/// pCloud は同一フォルダー内で `a.txt` と `A.TXT` を共存させる（実測 2026-10-20）ので、
/// 名前の同一性は大文字小文字を区別する。
#[test]
fn name_equivalence_is_exact() {
    let provider = PCloudProvider::create();
    assert_eq!(provider.name_equivalence(), NameEquivalence::Exact);
    let eq = provider.name_equivalence();
    assert_ne!(eq.name_key("a.txt"), eq.name_key("A.TXT"));
    assert_ne!(eq.name_key("dirA"), eq.name_key("DIRA"));
    assert_eq!(eq.name_key("a.txt"), eq.name_key("a.txt"));
}

/// `a.txt` を探して `A.TXT` だけが在るなら `None`。大小非区別の照合に退行すると、存在しない
/// 衝突を見つけて「上書き確認」を出し、共存できるはずの名前を潰してしまう。
#[tokio::test]
async fn find_existing_is_case_sensitive() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(5))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d5","name":"w","isfolder":true,"folderid":5,
            "contents":[
              {"id":"f100","name":"A.TXT","isfolder":false,"fileid":100,"size":1},
              {"id":"d101","name":"DIRA","isfolder":true,"folderid":101}
            ]}}"#,
        )
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let http = http!(client);
    let dir = Path::new("pcloud://d5");

    assert!(
        provider
            .find_existing(&http, dir, "a.txt")
            .await
            .expect("find")
            .is_none(),
        "`a.txt` と `A.TXT` は別名"
    );
    assert!(
        provider
            .find_existing(&http, dir, "dira")
            .await
            .expect("find")
            .is_none(),
        "`dira` と `DIRA` は別名"
    );
    let hit = provider
        .find_existing(&http, dir, "A.TXT")
        .await
        .expect("find")
        .expect("完全一致は見つかる");
    assert_eq!(hit.path, Path::new("pcloud://f100"));
}

/// 同一判定は id で行う（`pcloud://` 付きと裸 id が混在する）。
#[test]
fn is_same_item_compares_ids_not_spelling() {
    let provider = PCloudProvider::create();
    assert!(provider.is_same_item(Path::new("pcloud://f1"), Path::new("f1")));
    assert!(!provider.is_same_item(Path::new("pcloud://f1"), Path::new("pcloud://f2")));
    // 同じ番号でも種別が違えば別の項目（フォルダー 1 とファイル 1）。
    assert!(!provider.is_same_item(Path::new("pcloud://d1"), Path::new("pcloud://f1")));
}

#[test]
fn item_name_prefers_carried_names_and_duplicate_parent_is_dest_dir() {
    let provider = PCloudProvider::create();
    let names = vec!["report.txt".to_string()];
    assert_eq!(
        provider.item_name(Path::new("pcloud://f9"), Some(&names), 0),
        "report.txt"
    );
    assert_eq!(provider.item_name(Path::new("pcloud://f9"), None, 0), "f9");
    let dest = Path::new("pcloud://d4");
    assert_eq!(
        provider.duplicate_parent(Path::new("pcloud://f9"), dest),
        dest
    );
}

// ─── id の組立・分解 ──────────────────────────────────────────────────────────

#[test]
fn id_helpers_round_trip() {
    assert_eq!(extract_id(Path::new("pcloud://d12")), "d12");
    assert_eq!(extract_id(Path::new("d12")), "d12", "裸 id は no-op");
    assert_eq!(parse_id("d0"), Some((IdKind::Folder, 0)));
    assert_eq!(parse_id("f456"), Some((IdKind::File, 456)));
    assert_eq!(parse_id("456"), None, "接頭辞が無い id は種別が判らない");
    assert_eq!(parse_id("dabc"), None);
    assert_eq!(parse_id("d"), None);
    assert_eq!(parse_id(""), None);
    assert_eq!(models::format_id(IdKind::Folder, 7), "d7");
    assert_eq!(models::format_id(IdKind::File, 7), "f7");
}

// ─── ダウンロード（getfilelink）──────────────────────────────────────────────

/// `getfilelink` の hosts/path へ **認証ヘッダー無しで** GET して本体を返す。
/// （`getfilelink` 自体は Bearer を付ける。署名済み URL に Bearer を付けて送らない。）
#[test]
fn open_read_follows_getfilelink() {
    let mut server = Server::new();
    let link_body = format!(
        r#"{{"result":0,"hosts":["{}"],"path":"/dl/abc","expires":"Tue, 20 Oct 2026 12:00:00 +0000"}}"#,
        server.url()
    );
    let link = server
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(link_body)
        .expect(1)
        .create();
    let body = server
        .mock("GET", "/dl/abc")
        .match_header("authorization", Matcher::Missing)
        .with_status(200)
        .with_body("hello pcloud")
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut reader = fs
        .open_read(Path::new("pcloud://f22"))
        .expect("open_read should follow getfilelink");
    let mut text = String::new();
    reader.read_to_string(&mut text).expect("read body");

    assert_eq!(text, "hello pcloud");
    link.assert();
    body.assert();
}

/// 同期の `open_read` でも、リージョン未解決なら解決してから `getfilelink` を投げる
/// （候補 1 が 2094 → 候補 2 で通る）。
#[test]
fn open_read_resolves_region_when_unresolved() {
    let mut first = Server::new();
    let mut second = Server::new();
    let miss = first
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create();
    let link_body = format!(
        r#"{{"result":0,"hosts":["{}"],"path":"/dl/xyz"}}"#,
        second.url()
    );
    let link = second
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .with_status(200)
        .with_body(link_body)
        .expect(1)
        .create();
    let body = second
        .mock("GET", "/dl/xyz")
        .with_status(200)
        .with_body("eu")
        .create();

    let fs = create_test_fs(&[first.url(), second.url()]);
    let mut text = String::new();
    fs.open_read(Path::new("pcloud://f22"))
        .expect("open_read")
        .read_to_string(&mut text)
        .expect("read");

    assert_eq!(text, "eu");
    miss.assert();
    link.assert();
    body.assert();
}

/// フォルダー id は読めない（要求を飛ばさず `PathNotFound`）。
#[test]
fn open_read_on_a_folder_id_is_path_not_found() {
    let mut server = Server::new();
    let untouched = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&[server.url()]);
    let err = fs
        .open_read(Path::new("pcloud://d3"))
        .err()
        .expect("フォルダーは open_read できない");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    untouched.assert();
}

// ─── FS レベル（全件収集）─────────────────────────────────────────────────────

/// FS 経由の全件収集: ページング無しの `listfolder` 1 回で全件が集まる。
#[test]
fn collect_directory_reads_all_children_in_one_call() {
    let mut server = Server::new();
    let m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let items = collect_directory(&fs, Path::new("pcloud://d0")).expect("collect");
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["docs", "memo.txt"]
    );
    m.assert();
}

/// FS 経由でも、存在しない folderid（2005）は `PathNotFound` で届く。
#[test]
fn collect_directory_on_missing_folder_is_path_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", listfolder_pattern(404))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create();
    let fs = create_test_fs(&[server.url()]);
    let err = collect_directory(&fs, Path::new("pcloud://d404")).expect_err("2005");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

// ─── resolve_virtual_path ─────────────────────────────────────────────────────

/// 単一セグメントのパスに、`parentfolderid` をルートまでたどって祖先チェーンを補完する。
/// ルートの綴りは pCloud の `"/"` ではなくアプリ側の `pCloud`。
#[test]
fn resolve_virtual_path_walks_parentfolderid() {
    let mut server = Server::new();
    // ファイル f9 → 親 d300 → 親 d200 → 親 d0（ルート）。
    let file = server
        .mock("GET", stat_pattern(9))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"f9","name":"memo.txt","isfolder":false,
                "fileid":9,"parentfolderid":300}}"#,
        )
        .expect(1)
        .create();
    let d300 = server
        .mock("GET", listfolder_nofiles_pattern(300))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d300","name":"reports","isfolder":true,
                "folderid":300,"parentfolderid":200}}"#,
        )
        .expect(1)
        .create();
    let d200 = server
        .mock("GET", listfolder_nofiles_pattern(200))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d200","name":"work","isfolder":true,
                "folderid":200,"parentfolderid":0}}"#,
        )
        .expect(1)
        .create();
    // ルート（d0）は引かない。
    let root = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0}}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let resolved = fs.resolve_virtual_path(VirtualPath::PCloud {
        segments: vec![("f9".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::PCloud { segments } => assert_eq!(
            segments,
            vec![
                ("d0".to_string(), "pCloud".to_string()),
                ("d200".to_string(), "work".to_string()),
                ("d300".to_string(), "reports".to_string()),
                ("f9".to_string(), "memo.txt".to_string()),
            ]
        ),
        other => panic!("expected PCloud variant, got {other:?}"),
    }
    file.assert();
    d300.assert();
    d200.assert();
    root.assert();
}

/// ルートそのもの・複数セグメント（補完済み）・取得失敗のときは入力のまま返す。
#[test]
fn resolve_virtual_path_leaves_unresolvable_input_untouched() {
    let mut server = Server::new();
    let untouched = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .expect(0)
        .create();
    let _gone = server
        .mock("GET", listfolder_nofiles_pattern(77))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create();
    let fs = create_test_fs(&[server.url()]);

    let root = VirtualPath::PCloud {
        segments: vec![("d0".to_string(), "pCloud".to_string())],
    };
    assert_eq!(fs.resolve_virtual_path(root.clone()), root);

    let chain = VirtualPath::PCloud {
        segments: vec![
            ("d0".to_string(), "pCloud".to_string()),
            ("d5".to_string(), "x".to_string()),
        ],
    };
    assert_eq!(fs.resolve_virtual_path(chain.clone()), chain);

    let missing = VirtualPath::PCloud {
        segments: vec![("d77".to_string(), String::new())],
    };
    let resolved = fs.resolve_virtual_path(missing.clone());
    assert!(
        matches!(&resolved, VirtualPath::PCloud { segments } if segments.len() == 1 && segments[0].0 == "d77"),
        "取得に失敗したら途中から始まるチェーンを作らず入力のまま: {resolved:?}"
    );

    // 他のバリアントは素通し。
    let physical = VirtualPath::Physical(std::path::PathBuf::from(r"C:\tmp"));
    assert_eq!(fs.resolve_virtual_path(physical.clone()), physical);
    untouched.assert();
}

// ─── 宣言と実装の対・書き込み系（M3 までの仮実装）─────────────────────────────────

/// `timestamp_change_support()` の宣言と `update_modified_time` の実装が対であること。
/// pCloud は宣言が `None`（既定）なので `Unsupported` を返し、1 往復も払わない。
#[tokio::test]
async fn timestamp_declaration_matches_implementation() {
    rest_cloud_test_support::assert_timestamp_declaration_matches_implementation::<PCloudProvider>(
        "pCloud",
        Path::new("pcloud://f10"),
    )
    .await;
}

/// 既定の候補は `PCLOUD_API_HOSTS`（`https://` 付き）で、`base_url()` は空（固定なし）。
#[test]
fn default_hosts_are_the_two_regions_with_https() {
    let provider = PCloudProvider::create();
    assert_eq!(
        provider.hosts,
        vec![
            "https://api.pcloud.com".to_string(),
            "https://eapi.pcloud.com".to_string()
        ]
    );
    // `base_url()` は空（＝固定なし）。リージョンは `api_call` がトークンごとに決める。
    assert_eq!(provider.base_url(), "");
}

// ─── M3: 書き込み系 ───────────────────────────────────────────────────────────

const OK: &str = r#"{"result":0}"#;

/// `/{method}?…` で、クエリに `parts`（`k=v`）が**すべて**含まれる要求にだけ一致する。
fn call(method: &str, parts: &[&str]) -> Matcher {
    let mut all = vec![Matcher::Regex(format!(r"^/{method}\?"))];
    for part in parts {
        all.push(Matcher::Regex(format!(r"[?&]{}(&|$)", regex::escape(part))));
    }
    Matcher::AllOf(all)
}

fn file_meta(file_id: u64, parent: u64, name: &str) -> String {
    format!(
        r#"{{"result":0,"metadata":{{"id":"f{file_id}","name":"{name}","isfolder":false,
        "fileid":{file_id},"parentfolderid":{parent},"size":5,"modified":1704193445,"created":1699174923}}}}"#
    )
}

fn upload_body(file_id: u64, parent: u64, name: &str) -> String {
    format!(
        r#"{{"result":0,"fileids":[{file_id}],"metadata":[{{"id":"f{file_id}","name":"{name}",
        "isfolder":false,"fileid":{file_id},"parentfolderid":{parent},"size":0}}]}}"#
    )
}

/// 書き込みの provider レベルテストの下ごしらえ。
async fn write_fixture() -> (mockito::ServerGuard, PCloudProvider, reqwest::Client) {
    let server = Server::new_async().await;
    let provider = provider_with_hosts(&[server.url()]);
    (server, provider, client())
}

/// **黙って上書きする退行を捕まえる。** `renamefile` は `noover=1` が無いと同名の既存ファイルを
/// 黙って上書きする（応答に `deletedfileid`。実測 2026-10-20）。ファイルもフォルダーも付ける。
#[tokio::test]
async fn rename_sends_noover() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock(
            "GET",
            call("renamefile", &["fileid=5", "toname=b.txt", "noover=1"]),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock(
            "GET",
            call(
                "renamefolder",
                &["folderid=8", "toname=new%20dir", "noover=1"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    provider
        .rename(&http, Path::new("pcloud://f5"), "b.txt", None)
        .await
        .expect("file rename");
    provider
        .rename(&http, Path::new("pcloud://d8"), "new dir", None)
        .await
        .expect("folder rename");
    file.assert_async().await;
    folder.assert_async().await;
}

/// 移動も同じ: `tofolderid` を伴う `renamefile` / `renamefolder` に `noover=1`。
#[tokio::test]
async fn move_sends_noover() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock(
            "GET",
            call(
                "renamefile",
                &["fileid=5", "tofolderid=9", "noover=1", "toname=c.txt"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock(
            "GET",
            call("renamefolder", &["folderid=8", "tofolderid=9", "noover=1"]),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    provider
        .move_one(
            &http,
            Path::new("pcloud://f5"),
            Path::new("pcloud://d9"),
            Some("c.txt"),
            None,
        )
        .await
        .expect("file move");
    provider
        .move_one(&http, Path::new("pcloud://d8"), Path::new("d9"), None, None)
        .await
        .expect("folder move");
    file.assert_async().await;
    folder.assert_async().await;
}

/// 2004（既存）は、Box の `item_name_in_use` / Dropbox の `path/conflict` と同じ
/// `AppError::AlreadyExists` になり、載るのは衝突した**名前**。改名・移動・コピー・フォルダー作成
/// のすべてで。
#[tokio::test]
async fn rename_conflict_2004_maps_to_existing_error() {
    let (mut server, provider, client) = write_fixture().await;
    let _m = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(r#"{"result":2004,"error":"File or folder already exists."}"#)
        .create_async()
        .await;

    let http = http!(client);
    let f = Path::new("pcloud://f5");
    let d = Path::new("pcloud://d9");
    let is_existing = |r: Result<(), AppError>, name: &str| {
        assert!(
            matches!(&r, Err(AppError::AlreadyExists(n)) if n == name),
            "AlreadyExists({name}) を期待: {r:?}"
        );
    };
    is_existing(provider.rename(&http, f, "b.txt", None).await, "b.txt");
    is_existing(provider.rename(&http, d, "dir", None).await, "dir");
    is_existing(
        provider.move_one(&http, f, d, Some("m.txt"), None).await,
        "m.txt",
    );
    is_existing(
        provider.copy_one(&http, f, d, Some("c.txt"), None).await,
        "c.txt",
    );
    let created = provider.create_dir(&http, d, "made").await;
    assert!(
        matches!(&created, Err(AppError::AlreadyExists(n)) if n == "made"),
        "{created:?}"
    );
}

/// `copyfile` は `noover=1`（付けないと上書き）。`modified` があれば `mtime=<Unix 秒>`、
/// `new_name` があれば `toname`。`modified` が無ければ `mtime` は送らない。
#[tokio::test]
async fn copy_file_sends_noover_and_mtime() {
    let (mut server, provider, client) = write_fixture().await;
    let with_mtime = server
        .mock(
            "GET",
            call(
                "copyfile",
                &[
                    "fileid=5",
                    "tofolderid=9",
                    "noover=1",
                    "toname=c.txt",
                    "mtime=981173106",
                ],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let without_mtime = server
        .mock(
            "GET",
            // `mtime` を含まない完全一致（`modified` が無ければ送らない）。
            Matcher::Regex(r"^/copyfile\?fileid=6&tofolderid=9&noover=1$".to_string()),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    provider
        .copy_one(
            &http,
            Path::new("pcloud://f5"),
            Path::new("pcloud://d9"),
            Some("c.txt"),
            Some(when),
        )
        .await
        .expect("copy with mtime");
    provider
        .copy_one(&http, Path::new("pcloud://f6"), Path::new("d9"), None, None)
        .await
        .expect("copy without mtime");
    with_mtime.assert_async().await;
    without_mtime.assert_async().await;

    // フォルダーは受けない（`copies_folders()` が偽で共通層が器の作成＋1 件ずつに置き換える）。
    let err = provider
        .copy_one(&http, Path::new("pcloud://d5"), Path::new("d9"), None, None)
        .await
        .expect_err("folder copy");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");
    assert!(!provider.copies_folders());
}

/// フォルダーのコピーは `copyfolder`（`toname` を無視し、同名フォルダーがあると中身を混ぜる）を
/// **使わず**、`createfolder` で器を作って配下を `copyfile` で 1 件ずつ運ぶ。
#[test]
fn copy_folder_uses_tree_copy_not_copyfolder() {
    let mut server = Server::new();
    // 宛先（d0）の列挙: 衝突なし。
    let _dest = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0,"contents":[]}}"#)
        .create();
    // 出所のメタデータ（フォルダー判別）。
    let _src_meta = server
        .mock("GET", listfolder_nofiles_pattern(10))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d10","name":"proj","isfolder":true,"folderid":10,
            "parentfolderid":0,"modified":1700000100}}"#,
        )
        .create();
    // 出所の配下: ファイル 1 件。
    let _src_children = server
        .mock("GET", listfolder_pattern(10))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d10","name":"proj","isfolder":true,"folderid":10,
            "contents":[{"id":"f20","name":"a.txt","isfolder":false,"fileid":20,"size":3,
                         "modified":1704193445,"created":1699174923}]}}"#,
        )
        .create();
    let create = server
        .mock("GET", call("createfolder", &["folderid=0", "name=proj"]))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d50","name":"proj","isfolder":true,"folderid":50,
            "parentfolderid":0}}"#,
        )
        .expect(1)
        .create();
    let copy_file = server
        .mock(
            "GET",
            call(
                "copyfile",
                &["fileid=20", "tofolderid=50", "noover=1", "mtime=1704193445"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create();
    let copyfolder = server
        .mock("GET", Matcher::Regex(r"^/copyfolder".to_string()))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["proj".to_string()];
    fs.copy_items(
        &[PathBuf::from("pcloud://d10")],
        Some(&names),
        None,
        Path::new("pcloud://d0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("folder copy");

    create.assert();
    copy_file.assert();
    copyfolder.assert();
}

/// `create_file` は**既存を変えない**。`uploadfile` は同名があると同じ fileid のまま上書きする
/// ので `renameifexists=1` で別名に逃がし、別名になったら片付けて `AlreadyExists` を返す。
#[tokio::test]
async fn create_file_is_exclusive() {
    let (mut server, provider, client) = write_fixture().await;
    assert!(provider.supports_exclusive_create());
    assert!(provider.requires_create_before_write());

    let created = server
        .mock(
            "POST",
            call(
                "uploadfile",
                &[
                    "folderid=3",
                    "filename=new.txt",
                    "nopartial=1",
                    "renameifexists=1",
                ],
            ),
        )
        .with_status(200)
        .with_body(upload_body(77, 3, "new.txt"))
        .expect(1)
        .create_async()
        .await;
    // 既存がある名前: pCloud は `taken (2).txt` として別に作る。
    let renamed = server
        .mock(
            "POST",
            call("uploadfile", &["folderid=3", "filename=taken.txt"]),
        )
        .with_status(200)
        .with_body(upload_body(78, 3, "taken (2).txt"))
        .expect(1)
        .create_async()
        .await;
    let cleanup = server
        .mock("GET", call("deletefile", &["fileid=78"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    // 成功した名前のほうは片付けない。
    let no_cleanup = server
        .mock("GET", call("deletefile", &["fileid=77"]))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let http = http!(client);
    let path = provider
        .create_file(&http, Path::new("pcloud://d3"), "new.txt")
        .await
        .expect("fresh name");
    assert_eq!(path, Path::new("pcloud://f77"));

    let err = provider
        .create_file(&http, Path::new("pcloud://d3"), "taken.txt")
        .await
        .expect_err("既存の名前");
    assert!(
        matches!(&err, AppError::AlreadyExists(n) if n == "taken.txt"),
        "{err:?}"
    );
    created.assert_async().await;
    renamed.assert_async().await;
    cleanup.assert_async().await;
    no_cleanup.assert_async().await;
}

/// 0 バイトの作成は **PUT で送らず**、空のファイル部を持つ multipart の POST で送る。
///
/// 長さ 0 の `PUT uploadfile` はサーバーが約 2 分応答を返さない（2026-10-20 実測。実機検証で
/// 新規ファイル作成が 2 分固まり、その間 pCloud の後続ジョブも待たされた）。名前はファイル部の
/// `filename` が使われる（クエリの `filename` は無視される。実測）ので、そこへ入れること。
/// 長さは明示する（reqwest は本文の長さヘッダーを付けないことがある。#1077 / #1080）。
#[tokio::test]
async fn upload_zero_bytes_uses_multipart_post_not_put() {
    let (mut server, provider, client) = write_fixture().await;
    let (_, form) = super::provider::empty_upload_form("z.txt");
    let post = server
        .mock("POST", call("uploadfile", &["renameifexists=1"]))
        .match_header(
            "content-type",
            Matcher::Regex(r"^multipart/form-data; boundary=".to_string()),
        )
        .match_header("content-length", form.len().to_string().as_str())
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Regex(
            r#"Content-Disposition: form-data; name="file"; filename="z\.txt"\r\n"#.to_string(),
        ))
        .with_status(200)
        .with_body(upload_body(1, 0, "z.txt"))
        .expect(1)
        .create_async()
        .await;
    let put = server
        .mock("PUT", Matcher::Regex(r"^/uploadfile".to_string()))
        .expect(0)
        .create_async()
        .await;
    provider
        .create_file(&http!(client), Path::new("pcloud://d0"), "z.txt")
        .await
        .expect("create_file");
    post.assert_async().await;
    put.assert_async().await;
}

/// 既存ファイルを 0 バイトへ上書きする書き込みも PUT でなく multipart の POST（同じ fileid への上書き。
/// `renameifexists` を付けない）。
#[test]
fn open_write_of_zero_bytes_uses_multipart_post() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .create();
    let post = server
        .mock(
            "POST",
            Matcher::Regex(
                r"^/uploadfile\?folderid=300&filename=memo\.txt&nopartial=1$".to_string(),
            ),
        )
        .match_body(Matcher::Regex(r#"filename="memo\.txt""#.to_string()))
        .with_status(200)
        .with_body(upload_body(22, 300, "memo.txt"))
        .expect(1)
        .create();
    let put = server
        .mock("PUT", Matcher::Regex(r"^/uploadfile".to_string()))
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut writer = fs
        .as_writable()
        .expect("writable")
        .open_write(Path::new("pcloud://f22"), Some(0), None, None)
        .expect("open_write");
    writer.flush().expect("flush");
    post.assert();
    put.assert();
}

/// 空ファイルの multipart 本文: 区切り・ファイル部・終端の形と、名前の `"` / 改行の符号化。
#[test]
fn empty_upload_form_has_one_empty_file_part() {
    let (content_type, form) = super::provider::empty_upload_form("a\"b\r\nc.txt");
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("boundary");
    let body = String::from_utf8(form).expect("utf-8");
    assert_eq!(
        body,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"a%22b%0D%0Ac.txt\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n\
             --{boundary}--\r\n"
        )
    );
}

/// 既存ファイルへの書き込みは `stat` で親と名前を得て、`PUT uploadfile?folderid=<親>&filename=<名前>`
/// （`renameifexists` を付けない＝同じ fileid へ上書き）で**長さ付き**の生バイトを送る。
/// 進捗は送ったバイト数。
#[test]
fn open_write_overwrites_same_fileid_in_parent() {
    let mut server = Server::new();
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .expect(1)
        .create();
    let body = b"hello pcloud".to_vec();
    let upload = server
        .mock(
            "PUT",
            // `renameifexists` を含まない完全一致（同じ fileid への上書き）。
            Matcher::Regex(
                r"^/uploadfile\?folderid=300&filename=memo\.txt&nopartial=1$".to_string(),
            ),
        )
        .match_header("content-length", body.len().to_string().as_str())
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Exact(String::from_utf8(body.clone()).unwrap()))
        .with_status(200)
        .with_body(upload_body(22, 300, "memo.txt"))
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let progress = Arc::new(AtomicU64::new(0));
    let seen = progress.clone();
    let callback: Arc<dyn Fn(u64) + Send + Sync> =
        Arc::new(move |sent| seen.store(sent, Ordering::SeqCst));
    let mut writer = fs
        .open_write(
            Path::new("pcloud://f22"),
            Some(body.len() as u64),
            Some(callback),
            None,
        )
        .expect("open_write");
    // 小分けに書いても 1 回の PUT になる。
    writer.write_all(&body[..5]).unwrap();
    writer.write_all(&body[5..]).unwrap();
    assert_eq!(
        progress.load(Ordering::SeqCst),
        0,
        "送信は flush まで始まらない"
    );
    writer.flush().expect("flush uploads");

    assert_eq!(progress.load(Ordering::SeqCst), body.len() as u64);
    stat.assert();
    upload.assert();
}

/// 本文が複数の塊にまたがっても、`Content-Length` は全体の長さ（チャンク転送にならない）。
#[test]
fn upload_put_has_content_length() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(5))
        .with_status(200)
        .with_body(file_meta(5, 1, "big.bin"))
        .create();
    let payload = vec![7u8; 200 * 1024 + 3];
    let upload = server
        .mock(
            "PUT",
            call("uploadfile", &["folderid=1", "filename=big.bin"]),
        )
        .match_header("content-length", payload.len().to_string().as_str())
        .match_header("transfer-encoding", Matcher::Missing)
        .with_status(200)
        .with_body(upload_body(5, 1, "big.bin"))
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut writer = fs
        .open_write(Path::new("f5"), None, None, None)
        .expect("open_write");
    writer.write_all(&payload).unwrap();
    writer.flush().expect("flush");
    upload.assert();
}

/// 書き込みの途中でキャンセルされたら、送らずに中断する（`Drop` でも送らない）。
#[test]
fn open_write_cancel_never_uploads() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(5))
        .with_status(200)
        .with_body(file_meta(5, 1, "c.bin"))
        .create();
    let upload = server
        .mock("PUT", Matcher::Any)
        .with_status(200)
        .with_body(upload_body(5, 1, "c.bin"))
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut writer = fs
        .open_write(Path::new("f5"), None, None, Some(cancel.clone()))
        .expect("open_write");
    writer.write_all(b"abc").unwrap();
    cancel.store(true, Ordering::SeqCst);
    assert!(
        writer.write_all(b"def").is_err(),
        "キャンセル後の write は失敗"
    );
    let _ = writer.flush();
    drop(writer);
    // flush されずに捨てた writer も送らない。
    let dropped = fs
        .open_write(Path::new("f5"), None, None, None)
        .expect("open_write");
    drop(dropped);
    upload.assert();
}

/// 削除はごみ箱行きの API を使う: ファイル `deletefile`、フォルダー `deletefolderrecursive`。
/// 完全削除ではなく、OAuth では復元できない（`trashes_restorably` を宣言しない）。
#[tokio::test]
async fn delete_file_and_folder_use_trash_methods() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock("GET", call("deletefile", &["fileid=7"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("GET", call("deletefolderrecursive", &["folderid=8"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let http = http!(client);
    provider
        .delete_one(&http, Path::new("pcloud://f7"))
        .await
        .expect("delete file");
    provider
        .delete_one(&http, Path::new("pcloud://d8"))
        .await
        .expect("delete folder");
    file.assert_async().await;
    folder.assert_async().await;
    assert!(!provider.deletes_permanently());
    assert!(!provider.trashes_restorably());
}

/// 空フォルダーの削除は `deletefolder`（空でなければ 2006 で止まる＝`PCloudError`）。
/// ファイル id は要求を飛ばさず弾く。
#[tokio::test]
async fn remove_empty_dir_uses_deletefolder() {
    let (mut server, provider, client) = write_fixture().await;
    let ok = server
        .mock("GET", call("deletefolder", &["folderid=8"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let full = server
        .mock("GET", call("deletefolder", &["folderid=9"]))
        .with_status(200)
        .with_body(r#"{"result":2006,"error":"Directory not empty."}"#)
        .expect(1)
        .create_async()
        .await;
    let recursive = server
        .mock(
            "GET",
            Matcher::Regex(r"^/deletefolderrecursive".to_string()),
        )
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let http = http!(client);
    let removed = provider
        .remove_empty_dir(&http, Path::new("pcloud://d8"))
        .await
        .expect("empty folder");
    assert!(matches!(removed, EmptyDirRemoval::Removed));

    let err = provider
        .remove_empty_dir(&http, Path::new("pcloud://d9"))
        .await
        .expect_err("2006");
    assert!(
        matches!(&err, AppError::PCloudError(m) if m.contains("2006")),
        "{err:?}"
    );
    let err = provider
        .remove_empty_dir(&http, Path::new("pcloud://f1"))
        .await
        .expect_err("file id");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    ok.assert_async().await;
    full.assert_async().await;
    recursive.assert_async().await;
}

/// 更新日時の変更は**自分自身への `copyfile`**（親と名前は `stat` から）。`noover` を付けると
/// 自分自身と衝突して 2004 になるので**付けない**。
#[tokio::test]
async fn update_modified_time_uses_self_copyfile_with_mtime() {
    let (mut server, provider, client) = write_fixture().await;
    assert_eq!(
        provider.timestamp_change_support(),
        TimestampSupport::ModifiedOnly
    );
    assert!(!provider.server_side_ops_preserve_modified_time());
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .expect(1)
        .create_async()
        .await;
    let copy = server
        .mock(
            "GET",
            // 完全一致: `noover` を含む綴りは別物として弾く。`ctime` は `stat` の作成日時
            // （`file_meta` の 1699174923）——渡さないと自己コピーが作成日時を「今」にして、
            // 更新日時だけの変更で作成日時まで失う（PR #2747 レビュー P2）。
            Matcher::Regex(
                r"^/copyfile\?fileid=22&tofolderid=300&toname=memo\.txt&mtime=981173106&ctime=1699174923$"
                    .to_string(),
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let noover = server
        .mock("GET", call("copyfile", &["noover=1"]))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    provider
        .update_modified_time(&http!(client), Path::new("pcloud://f22"), when)
        .await
        .expect("update_modified_time");
    stat.assert_async().await;
    copy.assert_async().await;
    noover.assert_async().await;

    // フォルダーには使えない（`copyfile` はファイル専用）。
    let err = provider
        .update_modified_time(&http!(client), Path::new("pcloud://d1"), when)
        .await
        .expect_err("folder");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");
}

/// `createfolder` は新フォルダーの `pcloud://d<folderid>` を返す。名前は URL エンコードされる。
#[tokio::test]
async fn create_dir_returns_folder_path() {
    let (mut server, provider, client) = write_fixture().await;
    let m = server
        .mock(
            "GET",
            call(
                "createfolder",
                &["folderid=4", "name=%E8%B3%87%E6%96%99%20A"],
            ),
        )
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d77","name":"資料 A","isfolder":true,
            "folderid":77,"parentfolderid":4}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let path = provider
        .create_dir(&http!(client), Path::new("pcloud://d4"), "資料 A")
        .await
        .expect("create_dir");
    assert_eq!(path, Path::new("pcloud://d77"));
    m.assert_async().await;

    // 空名は要求を飛ばさず弾く。
    let err = provider
        .create_dir(&http!(client), Path::new("pcloud://d4"), "")
        .await
        .expect_err("empty name");
    assert!(matches!(err, AppError::InvalidPath(_)), "{err:?}");
}

/// 書き込み系も**読み取りと同じリージョン解決**を通る: 未解決で 1 本目が 2094 なら 2 本目へ進み、
/// 解決後は 2 本目にしか飛ばない（`createfolder` は 1 回目だけ両方、2 回目以降は片方）。
#[tokio::test]
async fn writes_go_through_region_resolution() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", Matcher::Regex(r"^/createfolder\?".to_string()))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", Matcher::Regex(r"^/createfolder\?".to_string()))
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d9","name":"x","isfolder":true,"folderid":9}}"#)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    for _ in 0..2 {
        provider
            .create_dir(&http!(client), Path::new("pcloud://d0"), "x")
            .await
            .expect("create_dir");
    }
    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

// ─── 既存同名の解決（セルフレビュー high）──────────────────────────────────

/// `resolve_existing` が子を列挙して**実 id** を返し、`name_exists` が真になること。
///
/// 既定の `Ok(None)` のままだと、`requires_create_before_write() == true` の組で共通層が
/// 「既存なし」と決め打ちする（`unique_name::name_exists`）——新規作成の採番が効かず 2004 で
/// 落ち、別 FS からのコピーで衝突ダイアログが出ず、既存フォルダーへの階層コピーが止まる。
#[test]
fn resolve_existing_finds_the_same_name_by_listing() {
    let mut server = Server::new();
    let _list = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0,"contents":[
                {"id":"f20","name":"New File","isfolder":false,"fileid":20,"size":0},
                {"id":"d30","name":"proj","isfolder":true,"folderid":30}]}}"#,
        )
        .create();
    let fs = create_test_fs(&[server.url()]);
    let w = fs.as_writable().expect("pCloud は書き込める");

    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "New File")
            .expect("列挙できるはず"),
        Some(PathBuf::from("f20"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "proj")
            .expect("列挙できるはず"),
        Some(PathBuf::from("d30"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "new file")
            .expect("列挙できるはず"),
        None,
        "大文字小文字を区別する"
    );
    assert!(crate::application::unique_name::name_exists(
        &fs,
        Path::new("pcloud://d0"),
        "New File"
    ));
    assert!(!crate::application::unique_name::name_exists(
        &fs,
        Path::new("pcloud://d0"),
        "Other"
    ));
}

/// 未解決のリージョンで、認証以外の**失敗**応答はキャッシュしないこと（セルフレビュー low）。
///
/// 失敗でホストを固定すると、もしそれが別リージョンだった場合に以後は 2094 が続き、
/// 再ログインまで直らない。成功したときだけ固定する。
#[tokio::test]
async fn region_is_cached_only_on_success() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // 1 本目: 候補 1 が 2009（失敗）を返す → キャッシュしない。
    // 2 本目: 候補 1 が 2094、候補 2 が成功 → 候補 1 に固定されていなければ候補 2 で通る。
    let stat_fail = first
        .mock("GET", Matcher::Regex(r"^/stat\?".to_string()))
        .with_status(200)
        .with_body(r#"{"result":2009,"error":"File not found."}"#)
        .expect(1)
        .create_async()
        .await;
    let list_first = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let list_second = second
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    let err = provider
        .get_metadata(&http!(client), Path::new("pcloud://f9"))
        .await
        .expect_err("2009 は失敗");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("候補 2 で成功するはず（候補 1 に固定されていない）");

    stat_fail.assert_async().await;
    list_first.assert_async().await;
    list_second.assert_async().await;
}

/// 名前を変えない移動の衝突で、`AlreadyExists("")`（空の名前）にならないこと（セルフレビュー low）。
#[tokio::test]
async fn move_conflict_without_new_name_keeps_a_name() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/renamefile\?".to_string()))
        .with_status(200)
        .with_body(r#"{"result":2004,"error":"File or folder already exists."}"#)
        .create_async()
        .await;
    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .move_one(
            &http!(client),
            Path::new("pcloud://f5"),
            Path::new("pcloud://d6"),
            None,
            None,
        )
        .await
        .expect_err("2004 は衝突");
    match err {
        AppError::AlreadyExists(name) => assert!(!name.is_empty(), "名前が空"),
        other => panic!("AlreadyExists のはず: {other:?}"),
    }
}
