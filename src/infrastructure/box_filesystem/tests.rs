use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    EmptyDirRemoval, FileSystem, FileType, SearchableFileSystem, VecSink, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use crate::infrastructure::rest_cloud_test_support::{
    self, EndpointFixture, ListPageFixture, PaginationFixture, RestCloudProviderCase,
};
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use provider::{BoxProvider, extract_file_id};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ─── 共通ヘルパー ─────────────────────────────────────────────────────────────

/// provider レベルテスト用の HTTP クライアント。
fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// provider レベルテスト用の `CloudHttp` を借用で組み立てるためのマクロ。
/// `token` はダミー（`AuthService` を要さず、モックサーバーはトークンを検証しない）。
macro_rules! http {
    ($client:expr, $url:expr) => {
        CloudHttp {
            client: &$client,
            base_url: &$url,
            token: "dummy_token",
        }
    };
}

/// FS レベルテスト（`resolve_existing` / `resolve_virtual_path` / 衝突解決）用に、
/// モックサーバー URL を注入した [`BoxFileSystem`] を作る。
fn create_test_fs(url: &str) -> BoxFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::Box);
    BoxFileSystem::new(auth_service).with_base_url(url)
}

// ─── 共通契約（Google Drive と同型）────────────────────────────────────────────

/// Box を [`rest_cloud_test_support`] の契約ハーネスに掛けるためのケース記述。
///
/// `extract_file_id` の正規化・一覧のマッピング・ページング・`create_file` の id 払い出し・
/// `copy_one` は Google Drive と同型なので、検証はハーネス側にあり、ここには Box の
/// URL と JSON の綴りだけを置く。
fn contract_case() -> RestCloudProviderCase {
    RestCloudProviderCase {
        label: "Box",
        service_type: ServiceType::Box,
        path_scheme: "box://",
        extract_file_id,
        root_id: "0",
        write_parent_id: "0",
        list: ListPageFixture {
            // `created_at`（#1748）と `content_modified_at`（#1847）を要求していることまで
            // URL で縛る。`content_modified_at` は `modified_at` を部分文字列に含むので、
            // 綴りの長いほうを名指しする。
            url_pattern: r"^/folders/0/items\?fields=[^&]*content_modified_at[^&]*created_at",
            // **`modified_at` と `content_modified_at` に別の時刻を入れること**（#1847）。
            // 同値だと読み側が `modified_at` を採ったままでも値が一致して緑になり、
            // フィールドの取り違えを検出できない（#1835 で同じ穴を踏んでいる）。
            // `modified_at` 側は「実装が読んではいけない値」＝囮。
            body: r#"{
                "total_count": 2,
                "offset": 0,
                "limit": 1000,
                "entries": [
                    {"type":"folder","id":"11","name":"docs","size":0,"modified_at":"2025-05-06T07:08:09-08:00","content_modified_at":"2024-01-02T03:04:05-08:00"},
                    {"type":"file","id":"22","name":"memo.txt","size":42,"modified_at":"2025-05-06T07:08:09-08:00","content_modified_at":"2024-01-02T03:04:05-08:00","created_at":"2023-11-05T01:02:03-08:00"}
                ]
            }"#,
            // 2024-01-02T03:04:05-08:00 = 2024-01-02T11:04:05Z（`content_modified_at` 側）
            file_modified_epoch: 1_704_193_445,
            // 2023-11-05T01:02:03-08:00 = 2023-11-05T09:02:03Z（更新日時とは別の時刻）
            file_created_epoch: 1_699_174_923,
        },
        pagination: PaginationFixture {
            // total_count がページ件数を超える間、offset を進めて取りに行く。
            page1_pattern: r"^/folders/0/items.*offset=0",
            page1_body: r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
            page2_pattern: r"^/folders/0/items.*offset=1",
            page2_body: r#"{"total_count":2,"offset":1,"limit":1,"entries":[{"type":"file","id":"2","name":"b"}]}"#,
        },
        create_file: EndpointFixture {
            path: "/files/content",
            status: 201,
            body: r#"{"total_count":1,"entries":[{"type":"file","id":"77","name":"a.txt"}]}"#,
        },
        copy_one: EndpointFixture {
            path: "/files/10/copy",
            status: 201,
            body: r#"{"type":"file","id":"100","name":"copy.txt"}"#,
        },
    }
}

#[test]
fn box_satisfies_the_rest_cloud_provider_contract() {
    rest_cloud_test_support::assert_contract::<BoxProvider>(&contract_case());
}

#[tokio::test]
async fn box_satisfies_the_rest_cloud_provider_api_contract() {
    rest_cloud_test_support::assert_api_contract::<BoxProvider>(&contract_case()).await;
}

// ─── 読み取り（provider レベル）─────────────────────────────────────────────────

/// まだ全件取得していない場合、`list_page` は次の offset を継続カーソルとして返す。
#[tokio::test]
async fn test_list_page_returns_next_offset() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a");
    // まだ 1/2 件のため、次ページの offset=1 を返す
    assert_eq!(next, Some("1".to_string()));
}

/// `get_metadata` はまず `/folders/{id}` を引く（フォルダーの場合）。
#[tokio::test]
async fn test_get_metadata_folder() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://11"))
        .await
        .expect("get_metadata should succeed for folder");
    assert_eq!(item.name, "docs");
    assert_eq!(item.file_type, FileType::Directory);
}

/// `/folders/{id}` が 404 のときは `/files/{id}` にフォールバックして取得する。
#[tokio::test]
async fn test_get_metadata_file_fallback() {
    let mut server = Server::new_async().await;
    let _folder = server
        .mock("GET", Matcher::Regex(r"^/folders/22".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _file = server
        .mock("GET", Matcher::Regex(r"^/files/22".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"22","name":"memo.txt","size":7}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://22"))
        .await
        .expect("get_metadata should fall back to /files");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
}

/// `open_read` は `box://{id}` を裸 id に正規化して `/files/{id}/content` をダウンロードする。
///
/// **成功経路では種別を確かめに行かない**（#1864）。`/web_links/*` に `expect(0)` を張って
/// 往復ゼロを契約として固定する——ここを緩めると、普通のファイルのコピー・D&D・ハッシュが
/// 全部 1 往復重くなる。
#[test]
fn test_open_read_strips_box_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC/content".to_string()))
        .with_status(200)
        .with_body("hello box")
        .create();
    let no_kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/".to_string()))
        .with_status(200)
        .expect(0)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("box://ABC"))
        .expect("open_read should normalize box:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello box");
    m.assert();
    no_kind_probe.assert();
}

/// `web_link`（Box のブックマーク）の `open_read` は `Unsupported` になる（#1864）。
///
/// ブックマークに本体バイトは無く `/files/{id}/content` は 404 になる。以前はその 404 が
/// **最初の `read()` まで表面化しなかった**ため、`cross_fs_copy_items` は先に `open_write` を
/// 済ませ、宛先に 0 バイトの器を残したうえで Box の生 JSON をモーダルに出していた。
#[test]
fn test_open_read_web_link_is_unsupported() {
    let mut server = Server::new();
    let content = server
        .mock("GET", Matcher::Regex(r"^/files/77/content".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404,"code":"not_found"}"#)
        .create();
    let kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/77".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"nf-bookmark"}"#)
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("box://77"))
        .err()
        .expect("web_link は読めないので Err になるはず");

    assert!(
        matches!(err, AppError::Unsupported),
        "web_link は Unsupported へ落ちるはずが {err:?}"
    );
    content.assert();
    kind_probe.assert();
}

/// 存在しない id は **`Unsupported` にしない**（#1864）。
///
/// 種別の確認は「在るが files ではない id」を見分けるためのもので、`/web_links/{id}` も
/// 404 なら元のエラーをそのまま返す。ここを畳むと、消えた項目や壊れたパスまで
/// 「非対応」と言い切ってしまう。
#[test]
fn test_open_read_missing_id_keeps_original_error() {
    let mut server = Server::new();
    let _content = server
        .mock("GET", Matcher::Regex(r"^/files/99/content".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404,"code":"not_found"}"#)
        .create();
    let kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/99".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("box://99"))
        .err()
        .expect("存在しない id も Err になるはず");

    assert!(
        matches!(err, AppError::BoxError(_)),
        "元のエラーが残るはずが {err:?}"
    );
    kind_probe.assert();
}

/// 単一セグメントの Box パスに対し、`path_collection` から**ルートまでの祖先チェーン**を
/// 補完する（#1778）。深さに依らず往復は 1 回。
#[test]
fn test_resolve_virtual_path_fills_parent_chain() {
    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"11","name":"docs","path_collection":{"entries":[
                {"id":"0","name":"All Files"},{"id":"7","name":"work"}]}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![
                    // ルート(0) の綴りは Box の `All Files` ではなくアプリ側の `Box` へ揃える。
                    ("0".to_string(), "Box".to_string()),
                    ("7".to_string(), "work".to_string()),
                    ("11".to_string(), "docs".to_string()),
                ]
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
    // 段の数だけ引き直さない——`path_collection` が 1 応答で全段返す。
    m.assert();
}

/// **ファイル**でも祖先チェーンが埋まる（#1778）。
///
/// 以前は `/folders/{id}` を決め打ちで叩いていたため、ファイルでは 404 になって素通ししていた。
/// タグの付与キー（`box://{id}`）が指すのは主にファイルなので、そこが埋まらないと「場所」列は
/// 空欄のままだった。`/folders` → 404 → `/files` のフォールバックへ寄せたことを、
/// **404 を返すフォルダー用モックと対で**確かめる。
#[test]
fn test_resolve_virtual_path_fills_chain_for_a_file() {
    let mut server = Server::new();
    let folder = server
        .mock("GET", Matcher::Regex(r"^/folders/22".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();
    let file = server
        .mock("GET", Matcher::Regex(r"^/files/22".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"file","id":"22","name":"報告書.docx","path_collection":{"entries":[
                {"id":"0","name":"All Files"},{"id":"7","name":"work"}]}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("22".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![
                    ("0".to_string(), "Box".to_string()),
                    ("7".to_string(), "work".to_string()),
                    ("22".to_string(), "報告書.docx".to_string()),
                ]
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
    folder.assert();
    file.assert();
}

/// `path_collection` が返らない応答では**入力のまま**返す（#1778）。
///
/// 部分的な絶対所在は「途中から始まるパス」になり、しかも自己整合するので受け取り側の照合
/// （`item_location_of`）では気付けない。揃わないなら空欄へ倒すのが正しい。
#[test]
fn test_resolve_virtual_path_keeps_input_without_path_collection() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(segments, vec![("11".to_string(), String::new())]);
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}

/// `path_collection` が**在っても**、頭がアカウントのルートでなければ入力のまま返す（#1821）。
///
/// Box の構造上の擬似ルートは `0` だけではない——**ごみ箱は id `1`** で、その頭の名前は
/// アカウントのロケール依存（実測 `ごみ箱` / 英語アカウントでは `Trash`）。`path_collection`
/// が在ることを「ルートまで揃っている」と読むと、`ごみ箱\…` から始まる所在がそのまま
/// `VirtualPath` になる。しかも `ごみ箱` は `is_plain_child_name` を満たす普通の名前なので、
/// 下流の検査でも受け取り側の照合（`item_location_of`。同じ材料から表示を導く）でも気付けない。
#[test]
fn test_resolve_virtual_path_keeps_input_when_chain_starts_in_the_trash() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/33".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"33","name":"docs","path_collection":{"total_count":1,
                "entries":[{"id":"1","name":"ごみ箱"}]}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("33".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![("33".to_string(), String::new())],
                "ごみ箱を頭に持つチェーンからは所在を組まない"
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}

// ─── 書き込み（provider レベル）─────────────────────────────────────────────────

/// `create_dir` は `POST /folders` で作成し、新しい実 id を返す。
#[tokio::test]
async fn test_create_dir_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/folders")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"newdir"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_dir(&http!(client, url), Path::new("0"), "newdir")
        .await
        .expect("create_dir should succeed");
    assert_eq!(id, PathBuf::from("99"));
}

/// **名前はそのまま送り、弾くのはサーバーに任せる**（#1855）。
///
/// Box は項目名に `/` `\` を許さないので Google Drive のような実害は無いが、以前の
/// 「連結した綴りを `Path::file_name()` / `Path::parent()` で割り戻す」形だと、その名前は
/// 400 で拒まれる代わりに**黙って別の親（`0/a` という実在しない id）を指していた**。
/// 名前と親 id が要求のとおりであることをここで固定する。
#[tokio::test]
async fn create_dir_sends_the_name_verbatim_and_keeps_the_parent_id() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/folders")
        .match_body(Matcher::Json(serde_json::json!({
            "name": "a/b",
            "parent": { "id": "PARENT_ID" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"a/b"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_dir(&http!(client, url), Path::new("box://PARENT_ID"), "a/b")
        .await
        .expect("要求はサーバーへ届くこと（拒むかはサーバーが決める）");
    assert_eq!(id, PathBuf::from("99"));
    m.assert_async().await;
}

/// 名前が空なら往復せずに弾く（作る先の無い要求を Box へ投げない、#1855）。
///
/// FS 層にも関門があるが（#1871）、**`copy_tree` は器を作るのにこの `create_dir` を直に
/// 呼ぶ**のでそこには届かない。守っている窓が違うので、ガードもテストも別に要る。
#[tokio::test]
async fn create_dir_rejects_an_empty_name_without_a_round_trip() {
    let mut server = Server::new_async().await;
    let never = server
        .mock("POST", "/folders")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .create_dir(&http!(client, url), Path::new("box://PARENT_ID"), "")
        .await
        .expect_err("名前が無ければ失敗すること");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "InvalidPath で返ること: {err:?}"
    );
    never.assert_async().await;
}

/// `resolve_existing`（WritableFileSystem 経由）は親フォルダーを列挙し、名前一致した
/// アイテムの実 id を返す。
#[test]
fn test_resolve_existing_matches_name() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"other.txt"},
                {"type":"file","id":"2","name":"target.txt"}
            ]}"#,
        )
        .expect_at_least(1)
        .create();

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing(Path::new("0"), "target.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(found, Some(PathBuf::from("2")));

    let missing = fs
        .resolve_existing(Path::new("0"), "nope.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(missing, None);
}

/// `rename` はファイルとして `PUT /files/{id}` を実行する。
#[tokio::test]
async fn test_rename_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(
            &http!(client, url),
            Path::new("box://55"),
            "renamed.txt",
            None,
        )
        .await
        .expect("rename should succeed for file");
}

/// ファイルとして 404 のときは `PUT /folders/{id}` にフォールバックしてリネームする。
#[tokio::test]
async fn test_rename_folder_fallback() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("PUT", "/files/66")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _folder = server
        .mock("PUT", "/folders/66")
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"66","name":"renamed"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://66"), "renamed", None)
        .await
        .expect("rename should fall back to /folders");
}

/// `delete_one` はファイルを `DELETE /files/{id}` で削除する。
#[tokio::test]
async fn test_delete_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://33"))
        .await
        .expect("delete_one should succeed for file");
}

/// ファイルとして 404 のときはフォルダーとして `DELETE /folders/{id}?recursive=true` する。
#[tokio::test]
async fn test_delete_one_folder_recursive() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("DELETE", "/files/44")
        .with_status(404)
        .create_async()
        .await;
    let _folder = server
        .mock(
            "DELETE",
            Matcher::Regex(r"^/folders/44\?recursive=true$".to_string()),
        )
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://44"))
        .await
        .expect("delete_one should fall back to recursive folder delete");
}

/// `remove_empty_dir`（#2029）は `recursive=true` を付けない `DELETE /folders/{id}` を送る。
/// 配下ごと消してしまう `?recursive=true` の DELETE は一度も送らないこと。
#[tokio::test]
async fn remove_empty_dir_sends_a_non_recursive_folder_delete() {
    let mut server = Server::new_async().await;
    let never_recursive = server
        .mock("DELETE", Matcher::Regex("recursive".to_string()))
        .expect(0)
        .create_async()
        .await;
    let _m = server
        .mock("DELETE", "/folders/55")
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let outcome = provider
        .remove_empty_dir(&http!(client, url), Path::new("box://55"))
        .await
        .expect("空のフォルダーは消せること");
    assert_eq!(outcome, EmptyDirRemoval::Removed);
    never_recursive.assert_async().await;
}

/// Box が 409 `folder_not_empty` を返したら `Err`（空でないフォルダーを消せてはならない）。
#[tokio::test]
async fn remove_empty_dir_fails_when_box_reports_folder_not_empty() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/folders/56")
        .with_status(409)
        .with_body(r#"{"code":"folder_not_empty","message":"Folder not empty"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .remove_empty_dir(&http!(client, url), Path::new("box://56"))
        .await;
    assert!(result.is_err(), "空でないフォルダーを消せてはならない");
}

/// `move_one` は親 id を付け替える（`PUT /files/{id}` に `parent.id`）。
#[tokio::test]
async fn test_move_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/20")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"20","name":"m.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("box://20"),
            Path::new("0"),
            None,
            None,
        )
        .await
        .expect("move_one should succeed");
}

/// `open_write`（simple モード）は flush 時に新バージョンを `POST /files/{id}/content` する。
///
/// flush は `block_on_async` でブロッキング実行するため、current-thread ランタイム上で
/// 直接呼ぶとドライバを塞いでデッドロックする。本番同様に `spawn_blocking`（＝ランタイム
/// スレッド外）から実行する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_simple_new_version() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files/F2/content")
        // Box は upload version でも `attributes` パートを必須とする。欠落の回帰を捕捉する。
        .match_body(Matcher::Regex(r#"name="attributes""#.to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"entries":[{"type":"file","id":"F2","name":"a.txt","size":5}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F2"),
                Some(5),
                None,
                None,
            )
            .expect("open_write should succeed");
        writer.write_all(b"hello").expect("write should succeed");
        writer.flush().expect("flush should upload new version");
    })
    .await
    .expect("blocking upload task should not panic");

    m.assert_async().await;
}

/// `open_write`（chunked モード）はセッション開始 → パート PUT → commit の順に送る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_chunked_session_commit() {
    let mut server = Server::new_async().await;
    let base = server.url();
    // セッション作成（part_size を小さくしてパート分割を発生させる）。
    // パート PUT / commit の URL はレスポンスの session_endpoints を使うため、
    // モックサーバーの実 URL を返す（自前 URL 構築には依存しない）。
    let _sess = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/F1/upload_sessions$".to_string()),
        )
        .with_status(201)
        .with_body(format!(
            r#"{{"id":"S1","part_size":8,"session_endpoints":{{"upload_part":"{base}/files/upload_sessions/S1","commit":"{base}/files/upload_sessions/S1/commit"}}}}"#
        ))
        .create_async()
        .await;
    // 各パート PUT（複数回呼ばれる）
    let _part = server
        .mock(
            "PUT",
            Matcher::Regex(r"^/files/upload_sessions/S1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"part":{"part_id":"P","offset":0,"size":8,"sha1":"x"}}"#)
        .expect_at_least(2)
        .create_async()
        .await;
    // commit
    let commit = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/upload_sessions/S1/commit$".to_string()),
        )
        .with_status(201)
        .with_body(r#"{"entries":[{"type":"file","id":"F1","name":"big.bin"}]}"#)
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        // size_hint を閾値超に設定して chunked 経路を選ばせる（実バイトは少なくてよい）。
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F1"),
                Some(21 * 1024 * 1024),
                None,
                None,
            )
            .expect("open_write should start a session");
        writer.write_all(&[b'x'; 20]).expect("write should succeed");
        writer.flush().expect("flush should commit the session");
    })
    .await
    .expect("blocking upload task should not panic");

    commit.assert_async().await;
}

/// Box の `DELETE /files|folders/{id}` は trash 行きのため、恒久削除は宣言しない（#862）。
#[test]
fn test_does_not_declare_permanent_delete() {
    assert!(!BoxProvider::create().deletes_permanently());
}

/// Box の `DELETE` はごみ箱行きで、`POST /{kind}/{id}` が id 不変で戻す（実測 2026-10-21）ので、
/// 復元可能なごみ箱送りを宣言する（#2713）。
#[test]
fn test_declares_restorable_trash() {
    assert!(BoxProvider::create().trashes_restorably());
}

// ─── ごみ箱からの復元（#2713）────────────────────────────────────────────────

/// `untrash_one` を `box://{id}` に対して呼ぶ。
async fn untrash(url: &str, id: &str) -> Result<(), AppError> {
    let client = client();
    let provider = BoxProvider::create();
    let p = PathBuf::from(format!("box://{id}"));
    provider
        .untrash_one(&http!(client, url), &p, &p, None)
        .await
}

#[tokio::test]
async fn untrash_restores_file() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files/9")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"9"}"#)
        .expect(1)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("restore");
    m.assert_async().await;
}

/// 落ちる条件: 404 で即 gone にする実装。
#[tokio::test]
async fn untrash_falls_through_to_folder_kind() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("POST", "/files/9")
        .with_status(404)
        .create_async()
        .await;
    let folder = server
        .mock("POST", "/folders/9")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"9"}"#)
        .expect(1)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("restore folder");
    folder.assert_async().await;
}

#[tokio::test]
async fn untrash_all_kinds_404_is_path_not_found() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders", "web_links"] {
        server
            .mock("POST", format!("/{kind}/9").as_str())
            .with_status(404)
            .create_async()
            .await;
    }
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

/// 落ちる条件: `BoxError` のまま返す実装、`PathNotFound` にする実装（Undo 記録から捨てられ、
/// 戻せる項目を失う）。
#[tokio::test]
async fn untrash_name_in_use_is_already_exists_with_name() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(409)
        .with_body(r#"{"type":"error","status":409,"code":"item_name_in_use","message":"x"}"#)
        .create_async()
        .await;
    let _name = server
        .mock("GET", "/files/9/trash")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","name":"a.txt"}"#)
        .create_async()
        .await;
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(
        matches!(&err, AppError::AlreadyExists(n) if n == "a.txt"),
        "{err:?}"
    );
}

#[tokio::test]
async fn untrash_forbidden_but_active_is_ok() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(403)
        .with_body(r#"{"code":"access_denied_insufficient_permissions"}"#)
        .create_async()
        .await;
    let _get = server
        .mock("GET", "/files/9")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","item_status":"active"}"#)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("already restored");
}

#[tokio::test]
async fn untrash_forbidden_and_not_active_is_error() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(403)
        .with_body(r#"{"code":"access_denied_insufficient_permissions"}"#)
        .create_async()
        .await;
    let _get = server
        .mock("GET", "/files/9")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","item_status":"trashed"}"#)
        .create_async()
        .await;
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(matches!(err, AppError::BoxError(_)), "{err:?}");
}

/// FS 経由の通常削除は DELETE（ごみ箱行き）で、`trash == src` の材料を返す。
#[test]
fn delete_items_returns_trash_keys_for_box() {
    let mut server = Server::new();
    let m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let items = fs
        .delete_items(&[PathBuf::from("box://33")], None, None, None, None)
        .expect("delete");
    m.assert();
    assert_eq!(
        items,
        vec![crate::domain::file_system::TrashedItem {
            src: PathBuf::from("box://33"),
            trash: PathBuf::from("box://33"),
        }]
    );
}

/// 409 の 1 件は `restored` にも `gone` にも入らず（Undo 記録に残る）、もう 1 件は戻る。
#[test]
fn restore_trashed_keeps_name_conflict_out_of_restored_and_gone() {
    let mut server = Server::new();
    let _a = server
        .mock("POST", "/files/1")
        .with_status(409)
        .with_body(r#"{"code":"item_name_in_use"}"#)
        .create();
    let _a_name = server
        .mock("GET", "/files/1/trash")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"name":"a.txt"}"#)
        .create();
    let _b = server
        .mock("POST", "/files/2")
        .with_status(201)
        .with_body(r#"{"id":"2"}"#)
        .create();
    let fs = create_test_fs(&server.url());
    let item = |id: &str| crate::domain::file_system::TrashedItem {
        src: PathBuf::from(format!("box://{id}")),
        trash: PathBuf::from(format!("box://{id}")),
    };
    let (outcome, result) = fs.restore_trashed(&[item("1"), item("2")], None, None, None);
    assert_eq!(outcome.restored, vec![PathBuf::from("box://2")]);
    assert!(outcome.gone.is_empty());
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
}

// ─── 同一アカウント内 copy/move の衝突解決（#1153）──────────────────────────
//
// `supports_native_transfer()` が既定 `true` のため、この経路は共通層の
// `cross_fs_copy_items`（＝競合を尋ねる場所）を通らない。フラット id 系なので宛先の同名は
// 合成パスの `exists` では引けず、子の列挙（`find_existing`）で検出する。

/// 宛先フォルダー `0` の一覧。`a.txt` が id `9` で既に居る。
///
/// `hits` は「このモックが応答する回数」。**`expect` は `create` より前に呼ばないと効かない**
/// （後から呼んでも登録済みのモックには伝わらない）ので、回数を引数で受け取る。応答を途中で
/// 差し替えるテストは、この回数を使い切らせて次のモックへ渡す。
fn dest_listing_with_conflict(server: &mut Server, hits: usize) -> mockito::Mock {
    server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2}
            ]}"#,
        )
        .expect(hits)
        .create()
}

/// 比較材料（#801）のためのコピー元取得。Box は folder → file の順に引く。
fn source_metadata_mocks(server: &mut Server) -> (mockito::Mock, mockito::Mock) {
    let folder = server
        .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let file = server
        .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a.txt","size":9}"#)
        .create();
    (folder, file)
}

/// 上書きを選んだら、Box の copy に replace 相当が無いので**既存 id を削除してから**コピーする。
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    // 1・2 回目の列挙（衝突検出＋一時名の空き判定）にはまだ一時名が居ない。
    // 衝突検出＋一時名の空き判定で 2 回引かれる。
    let listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    // 3 回目は転送後なので一時名の実体が居る（mockito は生成順に、expect を使い切った
    // モックから次のモックへ移る）。
    let listing_after = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2},
                {"type":"file","id":"100","name":"a.txt.nextfiler-replacing","size":9,
                 "modified_at":"2001-02-03T04:05:06+09:00"}
            ]}"#,
        )
        .expect(1)
        .create();
    // 後始末の改名に日時を載せるのは、サーバー側が保たない provider だけ（#1835 / #1847）。
    // Box は `server_side_ops_preserve_modified_time()` が `true`——`content_modified_at` は
    // copy で継承され `PUT {name}` でも保たれるので、載せ直す理由が無い。**一時名の実体は
    // 日時を申告している**ので、宣言を見ずに戻す実装だとここで無駄な `PUT` が 1 本増える
    // （利用者には見えないが往復は実際に増える）。
    let restore = server
        .mock("PUT", "/files/100")
        .match_body(Matcher::Regex("content_modified_at".to_string()))
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a.txt.nextfiler-replacing",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt.nextfiler-replacing"}"#)
        .expect(1)
        .create();
    let delete = server
        .mock("DELETE", "/files/9")
        .with_status(204)
        .expect(1)
        .create();
    let rename = server
        .mock("PUT", "/files/100")
        .match_body(Matcher::Json(serde_json::json!({ "name": "a.txt" })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    // フラット id なので実名は呼び出し元が引き回す `names` から取る（#467）。
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    copy.assert();
    listing_after.assert();
    delete.assert();
    rename.assert();
    restore.assert();
    assert!(conflict.overwrote());
}

/// 大小違いの同名も衝突として検出する（レビュー指摘 P2）。
///
/// Box は同一フォルダー内の名前を大小非区別で一意にするので、既存 `Report.txt` へ
/// `report.txt` を送るのは**普通の衝突**。完全一致で照合していると「衝突なし」と読んで確認を
/// 出さないまま Box 側の 409（`item_name_in_use`）で失敗する。
#[test]
fn copy_items_detects_conflict_ignoring_case() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Report.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // スキップを選ぶ delegate。衝突として検出できていれば 1 リクエストも投げない。
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["report.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// 分音記号だけ違う同名も衝突として検出する（#1162）。
///
/// Box は名前を大小非区別に**加えてアクセント非区別**で一意にする（Box スタッフ談:
/// 「File/folder names are case-insensitive ... and accent-insensitive」）。既存 `Test.txt` へ
/// `tèst.txt` を送るのは Box にとって普通の衝突で、大小しか畳まない照合では「衝突なし」と読み、
/// 確認を出さないまま 409（`item_name_in_use`）で失敗していた。
#[test]
fn copy_items_detects_conflict_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // スキップを選ぶ delegate。衝突として検出できていれば 1 リクエストも投げない。
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// 「両方残す」の空き名判定も同じ同値規則を共有する（#1162）。
///
/// 宛先に `Test.txt` と `Test~1.txt` があるところへ `tèst.txt` を「両方残す」で送ると、
/// `tèst~1.txt` は Box から見て `Test~1.txt` と同じ名前なので空いていない。規則が共有されて
/// いれば `tèst~2.txt` まで進む。検出だけ直して空き名判定が取り残されると、確認は出るのに
/// 選んだ結果が 409 で失敗する。
#[test]
fn copy_items_keep_both_skips_names_taken_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2},
                {"type":"file","id":"11","name":"Test~1.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "tèst~2.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"tèst~2.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    copy.assert();
}

/// 「両方残す」は `resolve_duplicate_name` で決めた別名を copy の `name` に載せる。
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// **サーバー側が保つ日時のために往復を払わない**（#1835 / #1847）。
///
/// Box は `timestamp_change_support()` が `ModifiedOnly` なので、宣言だけを見る関門では往復が
/// 走ってしまう。走らせない根拠は `server_side_ops_preserve_modified_time()` のほう——
/// `content_modified_at` はコピー先へ**自動継承される**（実測 2026-08-24: `POST /copy` の body に
/// 別の日時を載せても無視され、コピー元の値が勝つ）ので、渡す値そのものが要らない。
///
/// **この 2 つの宣言は別の軸で、片方だけでは往復の有無が決まらない。** ここは後者を落とした
/// ときに落ちる唯一の FS レベルの腕である（provider レベルの契約は「本文に載せないこと」しか
/// 見られず、引いてから捨てる実装を素通しする）。
///
/// 見張るのは**取得しないこと**（`expect(0)`）。「送らないこと」だけを見ると、引いてから
/// 捨てる実装が緑のまま通る——利用者には見えないが、件数ぶんの往復は実際に増える。
#[test]
fn copy_items_spend_no_round_trip_on_a_timestamp_the_server_preserves() {
    let mut server = Server::new();
    // 衝突なし＝比較材料（#801）の取得も走らないので、コピー元を引く理由は日時しか無い。
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .create();
    let src_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
        .expect(0)
        .create();
    let src_file = server
        .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    src_folder.assert();
    src_file.assert();
    copy.assert();
}

/// **サーバー側が保つ日時のためにリネームの往復を払わない**（#1845 / #1847）。
///
/// 共通層は改名の前に現在の更新日時を引くが、それは日時を載せ直す必要があるときだけ。Box の
/// `PUT {name}` は読み側が採る `content_modified_at` を保つ（進むのは読まない `modified_at`
/// だけ。実測 2026-08-24）ので、F2 のリネームは `PUT` 1 本のままでなければならない。
///
/// Google Drive はここが逆で、`name` を載せた PATCH が `modifiedTime` を現在時刻へ進めるため
/// 引いて載せ直す（#1845）。**同じ「日時を保つ」でも、往復が要る側と要らない側がある。**
///
/// 見張るのは**取得しないこと**（`expect(0)`）。送信内容だけを見ると、引いてから捨てる実装が
/// 緑のまま通る——利用者には見えないが、リネームのたびに往復は実際に増える。
#[test]
fn rename_spends_no_round_trip_on_a_timestamp_the_server_preserves() {
    let mut server = Server::new();
    let src_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/55".to_string()))
        .expect(0)
        .create();
    let src_file = server
        .mock("GET", Matcher::Regex(r"^/files/55\?".to_string()))
        .expect(0)
        .create();
    let put = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed.txt" })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("box://55"), "renamed.txt", None)
        .expect("rename should succeed");

    src_folder.assert();
    src_file.assert();
    put.assert();
}

// ─── 更新日時（#1847）───────────────────────────────────────────────────────

/// 一覧の更新日時は `content_modified_at` から採る（#1847）。
///
/// **`modified_at` と別の時刻を返す応答でしか差が出ない。** 実アカウントでもこの 2 つは普段
/// 同値で、ずれるのはアップロード後に内容が触られた項目だけ（実測 2026-08-24: `Book.xlsx` で
/// 2 週間の差）。同値のフィクスチャで固めると、読み側がどちらを見ていても緑になる。
#[tokio::test]
async fn the_modified_time_comes_from_content_modified_at() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"a.txt",
                 "modified_at":"2026-08-08T16:11:41-07:00",
                 "content_modified_at":"2026-07-25T17:43:29-07:00"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    // 2026-07-25T17:43:29-07:00 = 2026-07-26T00:43:29Z
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_785_026_609)),
        "content_modified_at を採るべき（modified_at は読まない）"
    );
}

/// `web_link` は `content_modified_at` を持たないので `modified_at` へ落ちる（#1847）。
///
/// **これは防御的な腕ではなく到達する腕。** 実測 2026-08-24: `POST /web_links` の応答にも
/// `/folders/{id}/items` の一覧行にもこのフィールドは現れない。`to_file_item` は folder 以外を
/// `File` として通すので、フォールバックを落とすと Box のブックマークだけ更新日時が空欄になる
/// ——今出ている値が消える退行で、この 1 本だけがそれを捕まえる。
#[tokio::test]
async fn a_web_link_falls_back_to_modified_at() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"web_link","id":"7","name":"probe-link",
                 "modified_at":"2026-08-24T02:30:01-07:00"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    // 2026-08-24T02:30:01-07:00 = 2026-08-24T09:30:01Z
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_787_563_801)),
        "content_modified_at が無いので modified_at へ落ちるべき"
    );
}

/// 一覧が `web_link` に細分種別（[`ItemSubkind::Bookmark`]）を載せて返すこと（#1873）。
///
/// **`file_type` は 3 種別とも従来どおり**（folder 以外は `File`）で、追加した軸だけが増える。
/// この値が presentation まで届かないと、パスコピーが `/file/{web_link の id}`（Box 内の 404）
/// を出す——#1859 が実行経路だけ直せた理由がここ。
#[tokio::test]
async fn list_page_carries_the_web_link_subkind() {
    use crate::domain::file_system::{FileType, ItemSubkind};

    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":3,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"123","name":"memo.txt"},
                {"type":"folder","id":"456","name":"Docs"},
                {"type":"web_link","id":"48284096920","name":"Folder1 へのリンク"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    let seen: Vec<_> = items
        .iter()
        .map(|i| (i.file_type, i.subkind))
        .collect::<Vec<_>>();
    assert_eq!(
        seen,
        vec![
            (FileType::File, None),
            (FileType::Directory, None),
            (FileType::File, Some(ItemSubkind::Bookmark)),
        ],
        "web_link だけが細分種別を持ち、file_type は従来どおりであるべき"
    );
}

/// `update_modified_time` は `content_modified_at` を `PUT` し、`box://` を裸 id に正規化する。
#[tokio::test]
async fn update_modified_time_puts_content_modified_at() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should succeed");

    m.assert_async().await;
}

/// **秒未満は落として送る**（#1847）。
///
/// Box は秒未満を含む綴りを RFC 3339 と認めず、400 `not a valid rfc 3339 formatted date` を
/// 返す（実測 2026-08-24）。読み取り側が受ける値は常に秒精度なので、読んで書き戻す経路では
/// 差が出ない——効くのは、利用者が指定した値やローカルから運んだ日時（#1827）が秒未満を
/// 持っていたときで、そこだけが実機で 400 になる。
///
/// Google Drive はここが逆で、秒未満まで渡さないと契約が壊れる（#1845）。**同じ 1 つの
/// `SystemTime` を、provider ごとに丸める側と丸めない側がある。**
#[tokio::test]
async fn update_modified_time_drops_the_sub_second_part() {
    let mut server = Server::new_async().await;
    // 小数部が出ていれば完全一致に外れ、mockito が 501 を返してテストが落ちる。
    let m = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::new(981_173_106, 123_456_789),
        )
        .await
        .expect("update_modified_time should succeed");

    m.assert_async().await;
}

/// フォルダーの更新日時も変えられる。id だけでは種別が分からないので、`PUT /files/{id}` の
/// 404 を見てから `PUT /folders/{id}` へ落ちる（rename / move と同じ `update_item` 経由）。
///
/// 一括タイムスタンプ変更の選択にはフォルダーが混ざりうるので、ここが落ちると
/// `ModifiedOnly` の宣言がフォルダーに対してだけ嘘になる。
#[tokio::test]
async fn update_modified_time_falls_back_to_the_folder_endpoint() {
    let mut server = Server::new_async().await;
    let file = server
        .mock("PUT", "/files/11")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("PUT", "/folders/11")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://11"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should fall back to the folder endpoint");

    file.assert_async().await;
    folder.assert_async().await;
}

/// `web_link`（Box のブックマーク）のタイムスタンプ変更は `Unsupported`（#1847 レビュー P2）。
///
/// `timestamp_change_support()` は FS 単位でしか宣言できないので、一覧に混ざる web_link を
/// 選んでもダイアログは更新日時を有効にする。実測 2026-08-24: `PUT /files|folders/{id}` は
/// **両方 404**（`f_{id}` / `d_{id}` が見つからない）なので、そのままだと実体は在るのに
/// 「見つからない」という嘘のエラーになる。
///
/// **`/web_links/{id}` へ振り分けるのは誤り**——`content_modified_at` を載せても 200 で
/// 黙って無視され、`modified_at` はその PUT で「今」へ進む（#1828 が捨てた
/// 「成功と出るのに変わらない」の、指定と逆向きに進む版）。
#[tokio::test]
async fn update_modified_time_reports_unsupported_for_a_web_link() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders"] {
        server
            .mock("PUT", format!("/{kind}/77").as_str())
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create_async()
            .await;
    }
    // 種別の確認。**`update_item` が尽きた後にだけ引く**ので、ここが 1 回であること自体が
    // 「成功経路に往復を足していない」ことの裏返しになる。
    let probe = server
        .mock("GET", "/web_links/77")
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"wl"}"#)
        .expect(1)
        .create_async()
        .await;
    // 振り分け先として使ってはならない。当たれば「黙って無視される PUT」を送っている。
    // **#1858 で改名・移動・削除・コピーは `web_links` を 3 族目に足したので、
    // この expect(0) が「更新日時だけは 2 族のまま」（`KINDS_TIMESTAMP`）を縛る唯一の検査**。
    // ここを外すと、タイムスタンプ変更が「成功と出るのに変わらない」へ退行しても緑のままになる。
    let wrong = server
        .mock("PUT", "/web_links/77")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://77"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(crate::domain::error::AppError::Unsupported)),
        "web_link には Unsupported を返すべき: {result:?}"
    );
    probe.assert_async().await;
    wrong.assert_async().await;
}

/// **本当に存在しない id は元のエラーのまま**（#1847 レビュー P2）。
///
/// 「files でも folders でも無い」を一律 `Unsupported` へ畳むと、消えた項目・打ち間違えた id が
/// 「この操作に非対応」と報告される。`Unsupported` と言い切れるのは web_link だと**確かめられた**
/// ときだけなので、種別の確認が 404 なら元のエラーを保つ。
///
/// 元のエラーの型は断言しない——最後の族まで 404 なら `PathNotFound` になるが、それは
/// 族の並び（#1858 の `try_item_kinds`）が決めることで、この契約が頼ってよいものではない。
/// ここで見たい契約は「**非対応と言い切らないこと**」なので、そこだけを見る。
#[tokio::test]
async fn update_modified_time_keeps_the_original_error_for_a_missing_id() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders"] {
        server
            .mock("PUT", format!("/{kind}/404404").as_str())
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create_async()
            .await;
    }
    let probe = server
        .mock("GET", "/web_links/404404")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://404404"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(ref e) if !matches!(e, crate::domain::error::AppError::Unsupported)),
        "存在しない id を Unsupported へ畳んではならない: {result:?}"
    );
    probe.assert_async().await;
}

/// **種別を確かめられないときは非対応と言い切らない**（#1847 レビュー P2）。
///
/// `is_web_link` は通信そのものに失敗したら `false` を返す。そこを `true` にすると、
/// 圏外・トークン切れ・Box の障害といった**一時的な失敗が「この項目は非対応」**として
/// 報告される——利用者は再試行すれば直るものを、対応していないと受け取る。
///
/// この腕はモックサーバーでは踏めない（応答が返る限り必ずステータスが付く）ので、
/// **誰も待ち受けていないポート**へ向けて接続そのものを失敗させる。
#[tokio::test]
async fn update_modified_time_keeps_the_original_error_when_the_probe_cannot_connect() {
    // 127.0.0.1:1 は待ち受けが無く、ループバックなので即座に接続拒否になる。
    let url = "http://127.0.0.1:1".to_string();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://77"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(ref e) if !matches!(e, crate::domain::error::AppError::Unsupported)),
        "種別を確かめられないなら Unsupported へ畳んではならない: {result:?}"
    );
}

/// **成功経路には種別の確認を足さない**（#1847 レビュー P2）。
///
/// 判定は `update_item` が `PathNotFound` で終わった**後**にだけ走る。ファイルへの通常の
/// タイムスタンプ変更は `PUT /files/{id}` 1 本のままでなければならない。
#[tokio::test]
async fn update_modified_time_spends_no_probe_on_the_success_path() {
    let mut server = Server::new_async().await;
    let put = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;
    let probe = server
        .mock("GET", "/web_links/55")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should succeed");

    put.assert_async().await;
    probe.assert_async().await;
}

/// 移動の「両方残す」は親付け替えと同じ `PUT /files/{id}` に `name` を載せて 1 往復で済ませる。
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let mv = server
        .mock("PUT", "/files/10")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
            "name": "a~1.txt",
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    mv.assert();
}

/// **同じフォルダーへの転送でコピー元を消さない**（#1153）。
///
/// フラット id 系は `src.parent()` を導けないため UI 側の no-op ガード
/// （`domain::drop_target::is_redundant_transfer`）が素通りする。宛先に見つかる同名項目は
/// コピー元自身なので、上書きを選ばれても既存削除に進んではいけない（進むとコピー元が消え、
/// 続く copy も消えた id を相手に失敗する）。
#[test]
fn copy_items_into_same_folder_never_deletes_the_source() {
    let mut server = Server::new();
    // 宛先フォルダー `0` の一覧に、コピー元自身（id 10）が居る＝同じフォルダーへの転送。
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"10","name":"a.txt","size":9}
            ]}"#,
        )
        .create();
    let delete = server.mock("DELETE", "/files/10").expect(0).create();
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // 「上書き」を選ぶ delegate でも消してはいけない。
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("same-folder copy should be a silent no-op");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// 衝突が無ければ従来どおり 1 リクエストで、削除も別名も挟まない。
#[test]
fn copy_items_without_conflict_sends_plain_copy() {
    let mut server = Server::new();
    let listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// **フォルダーもサーバーサイドの copy に投げる**（#1844）。
///
/// `copies_folders()` の既定は `true` で、Box はそれを覆さない——`/folders/{id}/copy` が
/// フォルダーを受けるため。共通層に階層再現をさせるのは Google Drive だけ（`files.copy` が
/// 403 `cannotCopyFile` で拒む）で、**その置き換えがここまで及んでいないこと**を対で見張る。
///
/// 併せて**出所のメタデータを引きに行かないこと**（`expect(0)`）も見る。Box は
/// `timestamp_change_support()` が `None` なので載せる日時が無く、フォルダーかどうかの判別も
/// 要らない——宣言が両方とも既定なら往復は 1 本のままであるべきで、引いてから捨てる実装は
/// 送信内容だけを見ていても緑のまま通る。
///
/// `POST /files/{id}/copy` が 404 を返すのは file/folder 判別のフォールバック（`copy_one` が
/// files → folders の順に試す）で、ここは Box 固有の綴り。
#[test]
fn copy_items_sends_a_folder_to_the_server_side_copy() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .create();
    let metadata = server
        .mock(
            "GET",
            Matcher::Regex(r"^/(files|folders)/11(\?|$)".to_string()),
        )
        .expect(0)
        .create();
    let as_file = server
        .mock("POST", "/files/11/copy")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();
    let as_folder = server
        .mock("POST", "/folders/11/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"110","name":"docs"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://11")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("folder copy should succeed");

    metadata.assert();
    as_file.assert();
    as_folder.assert();
}

// ─── 外部オープン（#858）─────────────────────────────────────────────────────

/// 普通のファイルは **1 往復**で `/file/{id}` になる（#1859）。
///
/// 族の順がファイル先行であることを `/folders/*` と `/web_links/*` の `expect(0)` で
/// 固定する。ここを緩めると、実行のたびに当たらない族へ 1〜2 往復を先に撃つことになる。
#[test]
fn browser_url_resolves_a_file_in_one_round_trip() {
    let mut server = Server::new();
    let as_file = server
        .mock("GET", Matcher::Regex(r"^/files/123456".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"123456"}"#)
        .expect(1)
        .create();
    let as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/".to_string()))
        .with_status(200)
        .expect(0)
        .create();
    let as_web_link = server
        .mock("GET", Matcher::Regex(r"^/web_links/".to_string()))
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://123456")).unwrap(),
        "https://app.box.com/file/123456"
    );
    as_file.assert();
    as_folder.assert();
    as_web_link.assert();
}

/// **ブックマークは `/web_link/{id}`**（#1859）。
///
/// 実測 2026-08-26: `app.box.com/web_link/48284096920` は Box 側が参照先へリダイレクトし、
/// `app.box.com/folder/394572347602` に着いた。`/file/{id}` のままだと Box 内の 404 ページ
/// （「お探しのページが見つかりません。」）になる。
#[test]
fn browser_url_uses_the_web_link_route_for_a_bookmark() {
    let mut server = Server::new();
    let _as_file = server
        .mock("GET", Matcher::Regex(r"^/files/77".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let _as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/77".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let as_web_link = server
        .mock("GET", Matcher::Regex(r"^/web_links/77".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"nf-bookmark"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://77")).unwrap(),
        "https://app.box.com/web_link/77"
    );
    as_web_link.assert();
}

/// フォルダーが渡っても `/folder/{id}` になる（#1859）。
///
/// 今日の呼び出し口（`open_directly`）はディレクトリを弾くので到達しないが、**その性質は
/// 呼び出し側のもの**で、`.url` 解決（#1063）のような別経路が Box を扱い始めれば届く。
/// 以前の `is_dir: false` 決め打ちはそこで黙って `/file/{id}` を作っていた。
#[test]
fn browser_url_maps_a_folder_to_the_folder_route() {
    let mut server = Server::new();
    let _as_file = server
        .mock("GET", Matcher::Regex(r"^/files/900".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/900".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"900"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://900")).unwrap(),
        "https://app.box.com/folder/900"
    );
    as_folder.assert();
}

/// どの族にも無い id は URL を作らず `PathNotFound`（#1859）。
///
/// 以前は種別を訊かずに合成していたので、**消えた項目でも URL を返し**、ブラウザーが
/// Box の 404 を出すまで分からなかった。`web_open_uri` はこの Err を
/// `ExternalOpenUnavailable` へ正規化するので、利用者にはトーストで届く。
#[test]
fn browser_url_reports_not_found_for_an_unknown_id() {
    let mut server = Server::new();
    for kind in ["files", "folders", "web_links"] {
        server
            .mock("GET", Matcher::Regex(format!(r"^/{kind}/404404")))
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create();
    }

    let fs = create_test_fs(&server.url());
    let err = fs
        .browser_url(&PathBuf::from("box://404404"))
        .expect_err("全族 404 なら Err になるはず");
    assert!(
        matches!(err, AppError::PathNotFound(ref p) if p == "box://404404"),
        "PathNotFound(box://404404) のはずが {err:?}"
    );
}

/// Box は Office 直リンクを持たないため、実行は必ずブラウザー経路へ落ちる（#858）。
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.box.com/2.0");
    assert!(fs.document_url(&PathBuf::from("box://123456")).is_err());
}

// ─── サーバーサイド検索（#1301）──────────────────────────────────────────

/// 名前検索は `ancestor_folder_ids` に**基底の id** を、`content_types` に `name` だけを載せる。
///
/// `ancestor_folder_ids` が抜けるとアカウント全体が対象になり、フォルダーを起点に絞った
/// つもりが無関係な場所のファイルまで並ぶ。結果を見ても「たまたま無かった」と区別できない
/// ので、要求 URL 側で固定する。
#[test]
fn search_scopes_to_the_base_folder_by_name_only() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(
                // `content_modified_at`（#1847）と `created_at`（#1748）を要求していることまで
                // 縛る。mockito は `fields=` を解釈せず本文をそのまま返すので、URL 側で見ないと
                // 要求を落としても緑になる。**一覧（`ITEM_FIELDS`）とは別の定数**なので、
                // ここを縛らないと検索側だけフィールドが抜けたまま気付けない。
                r"^/search\?query=report&ancestor_folder_ids=99&content_types=name&fields=[^&]*content_modified_at[^&]*created_at"
                    .to_string(),
            ),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "22", "name": "report.txt", "size": 42,
                  "modified_at": "2026-03-04T05:06:07+00:00",
                  "content_modified_at": "2026-01-02T03:04:05+00:00",
                  "created_at": "2025-11-05T09:02:03+00:00"}
               ], "total_count": 1, "offset": 0}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("report"),
        &mut sink,
        None,
    )
    .expect("検索は成功するべき");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // 結果のパスは `box://{id}`。裸 id のままだと再帰列挙や外部オープンが繋がらない。
    assert_eq!(sink.items[0].path, PathBuf::from("box://22"));
    // 検索結果にも作成日時が載る（#1748）。「場所」列と同じく `search://` で見える。
    assert_eq!(
        sink.items[0].created,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_333_323))
    );
    assert_ne!(
        sink.items[0].created, sink.items[0].last_modified,
        "作成日時と更新日時は別々に解決すべき"
    );
    // 検索結果の更新日時も `content_modified_at` から採る（#1847）。応答は `modified_at` に
    // 別の時刻を持たせてあるので、読み側が取り違えるとここで落ちる。
    assert_eq!(
        sink.items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_323_045)),
        "content_modified_at を採るべき（modified_at は読まない）"
    );
}

/// `content:` を指定したときだけ `file_content` を対象に加える。
#[test]
fn search_adds_file_content_for_content_queries() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"content_types=name%2Cfile_content".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"entries": [], "total_count": 0, "offset": 0}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("0"),
        &SearchQuery::parse_omnibar_text("content:needle"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
}

/// `total_count` に届くまで offset を進める。1 ページで打ち切ると「見つからない」と誤読される。
#[test]
fn search_advances_the_offset_until_total_count() {
    let mut server = Server::new();
    let _p1 = server
        .mock("GET", Matcher::Regex(r"^/search\?.*offset=0$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "1", "name": "a.txt"}],
                "total_count": 2, "offset": 0}"#,
        )
        .create();
    let _p2 = server
        .mock("GET", Matcher::Regex(r"^/search\?.*offset=1$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "2", "name": "b.txt"}],
                "total_count": 2, "offset": 1}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new("0"), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
}

/// offset が 10000 を超える要求は Box が 400 で拒否するため、そこで継続カーソルを止める。
/// 止めないと、件数の多い検索が最後に必ずエラーで終わる。
///
/// **`total_count` がまだ残っていると申告している応答**で確かめる。残件が無い応答では、
/// 通常の打ち切り（`fetched >= total_count`）と区別できず上限の判定を素通りしても緑になる。
#[tokio::test]
async fn search_stops_the_cursor_before_the_offset_limit() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/search\?.*offset=10000$".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "1", "name": "a.txt"}],
                "total_count": 50000, "offset": 10000}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let (items, next) = BoxProvider
        .search_page(
            &http!(client, url),
            Path::new("0"),
            &SearchQuery::new("a"),
            Some("10000".to_string()),
        )
        .await
        .expect("search_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(
        next, None,
        "offset 上限に達したら継続カーソルを返さないべき（残件があっても）"
    );
}

/// **サーバーサイド検索の結果にも「場所」列が出る**（#1301 × #1303）。
///
/// Box の検索結果は id しか返さないので `fields=path_collection` を要求し、**起点 id より
/// 後ろの名前だけ**を繋ぐ。起点自身とその上まで含めると、利用者が見ている場所より上の階層が
/// 列に出る。起点直下（`None`）・1 段下・起点が見つからない場合、の 3 通りを並べる。
///
/// 3 つ目は**絶対所在**（#1819）。ルートの綴りは Box が返すロケール依存の名前
/// （`すべてのファイル` / `All Files`）ではなくアプリ側の `Box` へ揃え、頭は
/// [`RelativeLocation::root`] としてセグメントの外へ置く。表示だけの話ではないことは
/// [`fallback_location_is_absolute_so_keepdir_transfer_does_not_reproduce_it`] が縛る。
#[test]
fn search_results_carry_their_location_relative_to_the_base() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}},
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 3, "offset": 0}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
    let rows: Vec<(String, Option<String>)> = sink
        .items
        .iter()
        .map(|i| {
            (
                i.name.clone(),
                i.relative_dir.as_ref().map(|r| r.display().to_string()),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            // 起点自身が末尾＝起点直下。起点を含めてしまうと "Work" と出る。
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // 起点 id がチェーンに無い。相対にできないので絶対所在にし、ルートの綴りは
            // Box が返す `すべてのファイル` ではなくアプリ側の `Box` へ揃える（#1819）。
            ("elsewhere.txt".to_string(), Some("Box/Other".to_string())),
        ]
    );

    // 相対と絶対の区別まで見る。表示が合っていても `root` が `None` のままだと、
    // 階層再現コピーが宛先に `Box\Other\` を作ってしまう（#1645 / #1772）。
    let by_name = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} が結果に無い"))
    };
    let relative = by_name("nested.txt").relative_dir.as_ref().expect("所在");
    assert_eq!(relative.root(), None, "起点が見つかった側は相対所在のまま");
    let absolute = by_name("elsewhere.txt")
        .relative_dir
        .as_ref()
        .expect("所在");
    assert_eq!(
        absolute.root(),
        Some("Box"),
        "割り戻せない頭はセグメントの外"
    );
    let segments: Vec<&str> = absolute.segments().iter().map(|s| s.as_ref()).collect();
    assert_eq!(
        segments,
        vec!["Other"],
        "ルートはセグメントに残さない（残すと宛先に作られる）"
    );
}

/// **サーバーサイド検索の結果が所在の正規ロケーションを運ぶ**（#1947）。
///
/// Box はフラット id なので、行（`box://{id}`）からは祖先を辿れない。自動付与ルールの場所の
/// 限定（#1455）はこの値で判定するため、名前の列とは別に `id:name` の対を運ぶ必要がある。
/// `path_collection` はルートから直接の親までなので、チェーンがそのまま所在フォルダーを指す。
///
/// **頭の綴りは `Box` へ揃える。** 場所の限定とは接頭辞一致で突き合わせるので、ロケール依存の
/// `すべてのファイル` が混ざると 1 件も一致しない。起点がチェーンに無い側（#1819）でも
/// ロケーションは組める——「場所」列が相対か絶対かとは別の軸である。
#[test]
fn search_results_carry_the_canonical_location_of_their_folder() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}},
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 3, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let location_of = |name: &str| -> Option<String> {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} が結果に無い"))
            .relative_dir
            .as_ref()
            .and_then(|r| r.location())
            .map(|l| l.to_canonical_url())
    };
    let expected = |segments: &[(&str, &str)]| -> Option<String> {
        Some(
            VirtualPath::Box {
                segments: segments
                    .iter()
                    .map(|(id, name)| (id.to_string(), name.to_string()))
                    .collect(),
            }
            .to_canonical_url(),
        )
    };

    assert_eq!(
        location_of("nested.txt"),
        expected(&[("0", "Box"), ("99", "Work"), ("100", "2024"), ("101", "Q1")]),
        "所在フォルダーそのものを指す（項目自身の id は含まない）"
    );
    assert_eq!(
        location_of("elsewhere.txt"),
        expected(&[("0", "Box"), ("500", "Other")]),
        "起点がチェーンに無くてもロケーションは組める"
    );
    assert_eq!(
        location_of("direct.txt"),
        None,
        "起点直下は所在そのものが `None`（証人は基点から組まれる）"
    );
}

/// **サーバーサイド検索でも、基点より深い「場所」の限定が効く**（#1947）。
///
/// 走査（`SearchFileSystem::walk`）側は
/// `search_filesystem.rs` の `a_location_scoped_rule_matches_below_a_shallower_search_base` が
/// 同じことを縛っているが、**所在を載せる口が別**——あちらは `RelativeLocation::child`、
/// こちらは [`search_relative_dir`] の `with_location`。値だけを assert する形にすると、
/// 片方の口だけを壊す変更（消費側が `child` 由来しか信じなくなる等）が素通りする。
/// だから producer（Box の検索応答）から `TagCondition`（`tag:` の絞り込み）まで通す。
///
/// 基点は `Work`、限定はその 1 段下の `2024`。`nested.txt` は `2024/Q1` にあるので一致し、
/// 基点直下の `direct.txt` は限定の外なので落ちる——基点で代表していた頃は前者も落ちていた。
#[test]
fn a_location_scoped_rule_matches_below_a_shallower_server_search_base() {
    use crate::application::tag_manager::TagManager;
    use crate::application::tag_rule::TagRule;
    use crate::domain::file_system::collect_directory;
    use crate::domain::tag::{TagColor, TagStore};
    use crate::infrastructure::search_filesystem::SearchFileSystem;
    use std::sync::Arc;

    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}}
               ], "total_count": 2, "offset": 0}"#,
        )
        .create();

    let segments = |pairs: &[(&str, &str)]| VirtualPath::Box {
        segments: pairs
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect(),
    };
    // 検索の基点。`to_fs_path()` は裸の id（`99`）になる。
    let base = segments(&[("0", "Box"), ("99", "Work")]);
    // 限定は基点より 1 段深い。利用者が「場所」欄へ貼るのと同じ正規 URL の形。
    let under = segments(&[("0", "Box"), ("99", "Work"), ("100", "2024")]).to_canonical_url();

    let store = TagManager::new();
    let id = store.create("重要", TagColor::Red).id;
    store.set_rules(vec![TagRule::new(id, "", &under, true)]);

    let search_fs = SearchFileSystem::with_server_search(
        Arc::new(create_test_fs(&server.url())),
        base,
        SearchQuery::parse_omnibar_text("tag:重要"),
    )
    .with_tag_store(Some(Arc::new(store) as Arc<dyn TagStore>));

    let names: Vec<String> =
        collect_directory(&search_fs, Path::new("search://box%3A%2F%2F99?q=x"))
            .expect("検索が成功する")
            .iter()
            .map(|i| i.name.clone())
            .collect();
    assert_eq!(
        names,
        vec!["nested.txt"],
        "基点で代表していると 0 件（基点 `Work` は限定 `2024` の配下ではない）"
    );
}

/// アカウントのルートまで揃わないチェーンからは**ロケーションを組まない**（#1947 × #1821）。
///
/// ごみ箱（id `1`）を頭に持つチェーンから `box://0:Box/…` を組むと、**自己整合するのに
/// 実在しない場所**を指す値になり、受け取り側の照合では気付けない（#1778）。場所の限定は
/// そこで基点で代表する側へ倒れる——確かめられないものを除外する、いつもの倒し方。
#[test]
fn search_location_is_not_built_from_a_chain_that_misses_the_account_root() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "trashed.txt",
                  "path_collection": {"total_count": 1, "entries": [
                    {"id": "1", "name": "ごみ箱"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let rel = sink
        .items
        .first()
        .expect("1 件返る")
        .relative_dir
        .as_ref()
        .expect("所在は載る（#1819）");
    assert!(
        rel.location().is_none(),
        "ルートまで揃わないチェーンからロケーションを組んではならない"
    );
}

/// **フォールバックの所在は表示専用**で、階層再現コピー（#1645）の配置には使わない（#1819）。
///
/// 起点がチェーンに無いときに組む所在は「ルートから始まる絶対パス」なので、これを宛先の下へ
/// 再現すると `dest\Box\Other\` という無意味なフォルダーが実際に作られる。腕の誤りが表示だけ
/// でないことを、`TransferSource` を通した実際の配置で縛る——`RelativeLocation::new` へ戻すと
/// ここが落ちる。
#[test]
fn fallback_location_is_absolute_so_keepdir_transfer_does_not_reproduce_it() {
    use crate::domain::file_system::TransferSource;
    use std::sync::Arc;

    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("1 件返る");
    let rel = item.relative_dir.as_ref().expect("所在が載る");
    assert_eq!(rel.display(), "Box/Other");

    let fs: Arc<dyn crate::domain::file_system::FileSystem> =
        Arc::new(create_test_fs(&server.url()));
    let source = TransferSource::all_from(vec![item.path.clone()], vec![item.name.clone()], &fs)
        .pop()
        .expect("1 件")
        .with_rel_dir(Some(rel));
    assert!(
        source.rel_dir.is_empty(),
        "絶対所在は宛先の下に再現しない（{:?} が切られようとしている）",
        source.rel_dir
    );
}

/// **擬似ルートの名前を `Box` へ書き換えない**（#1821）。
///
/// 検索の絶対所在の頭は表示専用（[`RelativeLocation::root`]・`placement_segments` が落とす）
/// なので、ここでは Box が返した名前をそのまま置く。ごみ箱（id `1`）はアカウントのルート
/// （id `0`）ではないので `Box` へ揃える相手が無く、揃えるとごみ箱の項目が「Box 直下にある」
/// と読める嘘になる。`None`（＝所在は起点そのもの）へ倒せないのは #1819 と同じ理由。
///
/// この腕はごみ箱を列挙する経路がまだ無いため実行時には到達しない（`search_page` は
/// `trash_content` を送らない）。将来ごみ箱の閲覧を足したときに綴りが割れないよう、
/// 契約としてここで縛る。
#[test]
fn search_location_keeps_box_own_name_for_pseudo_roots_other_than_the_account_root() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "trashed.txt",
                  "path_collection": {"total_count": 1, "entries": [
                    {"id": "1", "name": "ごみ箱"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("1 件返る");
    let rel = item
        .relative_dir
        .as_ref()
        .expect("所在が載る（空欄へは倒さない）");
    assert_eq!(
        rel.display(),
        "ごみ箱",
        "アカウントのルート以外の擬似ルートは Box の綴りのまま出す"
    );
    assert_eq!(
        rel.root(),
        Some("ごみ箱"),
        "割り戻せない頭はセグメントの外（＝階層再現コピーが宛先に作らない）"
    );
    assert!(
        rel.segments().is_empty(),
        "頭より下が無いので列は空（{:?}）",
        rel.segments()
    );
}

/// 名前を持たない頭でも**絶対所在のまま**保つ（#1821）。
///
/// `BoxParent::name` は `#[serde(default)]` なので、応答が欠ければ空文字になる。空文字を
/// [`RelativeLocation::absolute`] へ渡すと `root` が `None` になり——つまり**相対所在へ落ち**、
/// 頭より下が無ければ所在ごと `None`（＝「所在は検索起点そのもの」）に化ける。起点の配下に
/// ない項目にそれを返すのは、綴りが違うより悪い（#1819）。
#[test]
fn search_location_falls_back_to_the_id_when_the_head_has_no_name() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "orphan.txt",
                  "path_collection": {"total_count": 1, "entries": [{"id": "1"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("1 件返る");
    let rel = item
        .relative_dir
        .as_ref()
        .expect("所在は `None`（＝起点そのもの）へ倒さない");
    assert_eq!(
        rel.root(),
        Some("1"),
        "名乗れない頭は id で代替してでも絶対所在のまま保つ"
    );
}

/// 能力宣言の境界。送る語が無い条件と空フォルダー条件は引き受けず、再帰走査へ譲る。
#[test]
fn search_capability_requires_a_needle() {
    let fs = create_test_fs("https://api.box.com/2.0");
    let base = Path::new("box://99");
    assert!(fs.supports_search(base, &SearchQuery::new("report")));
    assert!(fs.supports_search(base, &SearchQuery::parse_omnibar_text("content:needle")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("x empty:folders")));
}

// ─── #1858 `web_link`（ブックマーク）へ操作を届かせる ──────────────────────────
//
// Box の id は種別を持たず、エンドポイントは `files` / `folders` / `web_links` の 3 族に
// 分かれる。アプリが受け取るのは `box://{id}` だけなので当たるまで順に試すしかない。
// 以下は **web_link に届くこと**と、**その 3 族目を足してもファイル・フォルダーの往復が
// 増えないこと**を対で縛る。片方だけだと、族の並びを入れ替える変異が素通りする。

/// 「その族には無い」応答。本体は読まれない（404 は種別の振り分けにしか使わない）。
const ITEM_NOT_FOUND: &str = r#"{"type":"error","status":404,"code":"not_found"}"#;

/// 404 を返す腕のモック。1 回だけ当たることまで縛る。
async fn missing_item_mock(server: &mut Server, method: &str, path: &str) -> mockito::Mock {
    server
        .mock(method, path)
        // 取得は `?fields=`、フォルダーの削除は `?recursive=true` を伴う。既定の照合は
        // クエリ無しにしか当たらないので、族の振り分けだけを見るここでは問わない。
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body(ITEM_NOT_FOUND)
        .expect(1)
        .create_async()
        .await
}

/// 取得は `folders` → `files` → `web_links`（#1858）。
///
/// 実測 2026-08-24: `GET /web_links/{id}` は `fields=` に `size` と `content_modified_at` を
/// 含めても**返さない**。`BoxEntry` の既定（0 / `None`）で吸収でき、更新日時は `modified_at`
/// へ落ちる（#1847）——**応答の綴りをそのまま使うことがこの経路の前提**なので、ここでは
/// 実測どおり両フィールドを欠いた本体を返させる。
#[tokio::test]
async fn get_metadata_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let folder = missing_item_mock(&mut server, "GET", "/folders/77").await;
    let file = missing_item_mock(&mut server, "GET", "/files/77").await;
    let link = server
        .mock("GET", "/web_links/77")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(
            r#"{"type":"web_link","id":"77","etag":"0","name":"bookmark",
                "modified_at":"2026-08-24T02:30:01-07:00",
                "created_at":"2026-08-24T02:30:01-07:00"}"#,
        )
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://77"))
        .await
        .expect("web_link のメタデータは引けるべき");

    assert_eq!(item.name, "bookmark");
    assert_eq!(
        item.file_type,
        FileType::File,
        "folder 以外は File として通す（一覧と同じ扱い）"
    );
    assert_eq!(item.size, 0, "web_link は size を返さないので既定 0");
    // 2026-08-24T02:30:01-07:00 = 2026-08-24T09:30:01Z
    assert_eq!(
        item.last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_787_563_801)),
        "content_modified_at が無いので modified_at へ落ちるべき（#1847）"
    );
    folder.assert_async().await;
    file.assert_async().await;
    link.assert_async().await;
}

/// 改名は `files` → `folders` → `web_links`（#1858）。実測 2026-08-24: `PUT /web_links/{id}` に
/// `name` を載せると 200。
#[tokio::test]
async fn rename_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "PUT", "/files/77").await;
    let folder = missing_item_mock(&mut server, "PUT", "/folders/77").await;
    let link = server
        .mock("PUT", "/web_links/77")
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed" })))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"renamed"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://77"), "renamed", None)
        .await
        .expect("web_link は改名できるべき");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// 移動も同じチェーン。**別名での移動**（#801 の「両方残す」）が送る `{parent, name}` の
/// 1 往復まで含めて web_link に届く（実測 2026-08-24: `parent` 単独でもこの形でも 200）。
#[tokio::test]
async fn move_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "PUT", "/files/77").await;
    let folder = missing_item_mock(&mut server, "PUT", "/folders/77").await;
    let link = server
        .mock("PUT", "/web_links/77")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "42" },
            "name": "moved",
        })))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"moved"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("box://77"),
            Path::new("box://42"),
            Some("moved"),
            None,
        )
        .await
        .expect("web_link は移動できるべき");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// 削除も同じチェーン。**`?recursive=true` はフォルダーの腕にだけ付く**——配下を持たない
/// 種別へ引きずらない。実測 2026-08-24: `DELETE /web_links/{id}` は 204 で、その後
/// `GET /web_links/{id}/trash` が `item_status:"trashed"` と 30 日後の `purged_at` を返す
/// ＝ files / folders と同じくごみ箱経由なので `deletes_permanently()` は false のままでよい。
#[tokio::test]
async fn delete_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "DELETE", "/files/77").await;
    let folder = server
        .mock("DELETE", "/folders/77")
        .match_query(Matcher::UrlEncoded("recursive".into(), "true".into()))
        .with_status(404)
        .with_body(ITEM_NOT_FOUND)
        .expect(1)
        .create_async()
        .await;
    // クエリが無いことまで見る。`?recursive=true` を引きずるとここは当たらず、
    // 「最後の族まで 404」で `PathNotFound` になって落ちる。
    let link = server
        .mock("DELETE", "/web_links/77")
        .match_query(Matcher::Missing)
        .with_status(204)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://77"))
        .await
        .expect("web_link は削除できるべき");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// コピーも同じチェーン。実測 2026-08-24: `POST /web_links/{id}/copy` に `{parent, name}` で 201。
///
/// この 1 本で**コピー・上書きの一時名・複製**の 3 経路が塞がる（#1844 が数えた口はすべて
/// `copy_one` へ合流する）。
#[tokio::test]
async fn copy_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "POST", "/files/77/copy").await;
    let folder = missing_item_mock(&mut server, "POST", "/folders/77/copy").await;
    let link = server
        .mock("POST", "/web_links/77/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "42" },
            "name": "copy",
        })))
        .with_status(201)
        .with_body(r#"{"type":"web_link","id":"88","name":"copy"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .copy_one(
            &http!(client, url),
            Path::new("box://77"),
            Path::new("box://42"),
            Some("copy"),
            None,
        )
        .await
        .expect("web_link はコピーできるべき");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// **3 族目を足してもファイル・フォルダーの往復は増えない**（#1858）。
///
/// `web_links` は必ず最後に試す。族の並びを入れ替える変異はここでしか捕まらない——上の
/// 「届く」テスト群は web_link を先に試しても緑のままになる。
#[tokio::test]
async fn ordinary_items_never_reach_the_web_link_endpoints() {
    let mut server = Server::new_async().await;
    // 取得はフォルダー先行、更新・削除・コピーはファイル先行。いずれも 1 往復で終わる。
    let get = server
        .mock("GET", "/folders/12")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"12","name":"d"}"#)
        .expect(1)
        .create_async()
        .await;
    let put = server
        .mock("PUT", "/files/10")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"renamed"}"#)
        .expect(1)
        .create_async()
        .await;
    let del = server
        .mock("DELETE", "/files/10")
        .with_status(204)
        .expect(1)
        .create_async()
        .await;
    let cp = server
        .mock("POST", "/files/10/copy")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"99","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;
    // 1 度でも当たれば、稀な種別のために普通の項目が往復を払っている。
    let probes = vec![
        server
            .mock("GET", "/web_links/12")
            .match_query(Matcher::Any)
            .expect(0)
            .create_async()
            .await,
        server
            .mock("PUT", "/web_links/10")
            .expect(0)
            .create_async()
            .await,
        server
            .mock("DELETE", "/web_links/10")
            .expect(0)
            .create_async()
            .await,
        server
            .mock("POST", "/web_links/10/copy")
            .expect(0)
            .create_async()
            .await,
    ];

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let http = http!(client, url);
    provider
        .get_metadata(&http, Path::new("box://12"))
        .await
        .expect("フォルダーのメタデータ");
    provider
        .rename(&http, Path::new("box://10"), "renamed", None)
        .await
        .expect("ファイルの改名");
    provider
        .delete_one(&http, Path::new("box://10"))
        .await
        .expect("ファイルの削除");
    provider
        .copy_one(
            &http,
            Path::new("box://10"),
            Path::new("box://42"),
            None,
            None,
        )
        .await
        .expect("ファイルのコピー");

    get.assert_async().await;
    put.assert_async().await;
    del.assert_async().await;
    cp.assert_async().await;
    for p in probes {
        p.assert_async().await;
    }
}

/// **最後の族まで 404 なら `PathNotFound`**（#1858）。
///
/// 以前は最終腕が `check_box_response` を通り、Box の生 JSON を載せた `BoxError` になっていた
/// ——「消えた項目」と「Box 側の異常」が同じ顔をする。継続の判定を**残りがあるかどうか**で
/// 行うようにしたので、末尾の `PathNotFound` が実体を持つ。族の先頭名を決め打ちする形
/// （3 族に増える前の綴り）へ戻すと、`folders` の 404 が握り潰されずに `BoxError` へ化ける。
#[tokio::test]
async fn a_missing_id_reports_path_not_found_after_every_kind() {
    let mut server = Server::new_async().await;
    let mut mocks = Vec::new();
    for kind in ["files", "folders", "web_links"] {
        mocks.push(missing_item_mock(&mut server, "DELETE", &format!("/{kind}/404404")).await);
    }

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .delete_one(&http!(client, url), Path::new("box://404404"))
        .await
        .expect_err("どの族にも無い id は失敗するべき");

    assert!(
        matches!(err, crate::domain::error::AppError::PathNotFound(ref p) if p == "box://404404"),
        "3 族すべて 404 なら `box://{{id}}` を載せた PathNotFound: {err:?}"
    );
    for m in mocks {
        m.assert_async().await;
    }
}

// ─── create_file: 排他的作成（#2627）────────────────────────────────────────

/// 409 `item_name_in_use`（同名が既にある）は `AlreadyExists`。
#[tokio::test]
async fn create_file_maps_item_name_in_use_to_already_exists() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(409)
        .with_body(r#"{"type":"error","status":409,"code":"item_name_in_use","message":"Item with the same name already exists"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let err = BoxProvider::create()
        .create_file(&http!(client, url), Path::new("0"), "a.txt")
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::AlreadyExists(ref n) if n == "a.txt"),
        "{err:?}"
    );
}

/// 別の 409 コードは `AlreadyExists` にしない（本文に文字列が含まれるだけでは写さない）。
#[tokio::test]
async fn create_file_does_not_map_other_409_to_already_exists() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(409)
        .with_body(
            r#"{"type":"error","status":409,"code":"conflict","message":"x item_name_in_use x"}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let err = BoxProvider::create()
        .create_file(&http!(client, url), Path::new("0"), "a.txt")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::BoxError(_)), "{err:?}");
}

#[test]
fn box_declares_exclusive_create() {
    assert!(BoxProvider::create().supports_exclusive_create());
}
