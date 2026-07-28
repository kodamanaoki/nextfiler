//! Dropbox ファイルシステム（`RestCloudFileSystem<DropboxProvider>`）のテスト。
//!
//! - 純粋関数（`models.rs` のパス変換・JSON パース・`FileItem` 変換）はサーバー不要。
//! - api/reader/writer レイヤは `mockito` でモックサーバーを立て、`with_base_url` /
//!   `provider_mut().content_base_url` で api / content 両ホストをそこへ向けて検証する。
//!   （api の `/files/list_folder` 等と content の `/files/upload` 等はパスが衝突しない
//!   ため、単一のモックサーバー URL で両方を賄える。）

use super::models::{DropboxEntry, ListFolderResponse, path_display_to_url, url_to_api_path};
use super::{DropboxFileSystem, DropboxProvider, header_safe_json};
use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileSystem, FileType, WebOpenableFileSystem, WritableFileSystem, collect_directory,
};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use mockito::{Matcher, Server};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

// ─── テスト用スキャフォールド ─────────────────────────────────────────────────

struct DummyProvider;
impl AuthTokenProvider for DummyProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "dummy_token".to_string(),
            refresh_token: None,
            expires_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Err(AppError::AuthenticationError("Not supported".to_string()))
    }
}

struct DummyStorage;
impl TokenStorage for DummyStorage {
    fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
        Ok(())
    }
    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        Ok(None)
    }
    fn clear(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// api / content 両方を `url`（モックサーバー）へ向けた Dropbox FS を作る。
fn create_test_fs(url: &str) -> DropboxFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            // Dropbox はパブリッククライアント＋PKCE のため client_secret を持たない（#613）。
            client_secret: None,
            tenant_id: String::new(),
            scopes: vec![],
            service_type: ServiceType::Dropbox,
        },
    ));
    auth_service.start_login(None).unwrap();
    let mut fs = DropboxFileSystem::new(auth_service).with_base_url(url);
    // content API（アップロード/ダウンロード）も同じモックサーバーへ向ける。
    fs.provider_mut().content_base_url = url.to_string();
    fs
}

/// Dropbox の Web URL 形式パスを組み立てる（`https://www.dropbox.com/home/...`）。
fn home_url(rel: &str) -> PathBuf {
    if rel.is_empty() {
        PathBuf::from("https://www.dropbox.com/home")
    } else {
        PathBuf::from(format!("https://www.dropbox.com/home/{}", rel))
    }
}

// ─── header_safe_json（Dropbox-API-Arg 用 ASCII エスケープ）───────────────────

#[test]
fn header_safe_json_keeps_ascii_unchanged() {
    let v = serde_json::json!({ "path": "/Work/Reports/Q1.txt", "mode": "add" });
    let s = header_safe_json(&v);
    assert!(s.is_ascii());
    // ASCII のみなので serde_json の出力と一致する
    assert_eq!(s, v.to_string());
}

#[test]
fn header_safe_json_escapes_non_ascii() {
    let v = serde_json::json!({ "path": "/日本語.txt" });
    let s = header_safe_json(&v);
    // すべて ASCII に変換され、reqwest の HeaderValue に載せられる
    assert!(s.is_ascii(), "output must be ASCII-only, got: {}", s);
    // 「日」= U+65E5 が 日 にエスケープされる
    assert!(s.contains("\\u65e5"), "got: {}", s);
    assert!(!s.contains('日'));
    // 構造とパスの ASCII 部分は保持される
    assert!(s.contains("\"path\""));
    assert!(s.contains(".txt"));
}

#[test]
fn header_safe_json_escapes_non_bmp_as_surrogate_pair() {
    // 絵文字 😀 = U+1F600 はサロゲートペア 😀 になる
    let v = serde_json::json!({ "path": "/😀.txt" });
    let s = header_safe_json(&v);
    assert!(s.is_ascii());
    assert!(s.contains("\\ud83d\\ude00"), "got: {}", s);
}

// ─── パス変換（models.rs, サーバー不要）─────────────────────────────────────

#[test]
fn url_to_api_path_strips_home_prefix() {
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/Work/Projects"),
        "/Work/Projects"
    );
}

#[test]
fn url_to_api_path_root_is_empty() {
    // ルート（home そのもの）は空文字＝Dropbox API のルート指定。
    assert_eq!(url_to_api_path("https://www.dropbox.com/home"), "");
}

#[test]
fn url_to_api_path_normalizes_backslashes() {
    // Windows の PathBuf::join が挿入し得る "\\" を "/" に正規化する。
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home\\Work\\a.txt"),
        "/Work/a.txt"
    );
}

#[test]
fn url_to_api_path_decodes_percent_encoding() {
    // path_display_to_url がエンコードしたセグメントを元に戻す。
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"),
        "/日本語.txt"
    );
}

#[test]
fn path_display_to_url_encodes_segments() {
    assert_eq!(
        path_display_to_url("/Work/Reports/Q1.txt"),
        "https://www.dropbox.com/home/Work/Reports/Q1.txt"
    );
    // 非 ASCII セグメントは URL エンコードされる
    assert_eq!(
        path_display_to_url("/日本語.txt"),
        "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"
    );
}

#[test]
fn path_display_to_url_root_returns_home() {
    // 空 / ルートは home URL に戻る。
    assert_eq!(path_display_to_url("/"), "https://www.dropbox.com/home");
}

#[test]
fn url_api_path_round_trips() {
    let original = "/Work/日本語/Q1 Report.txt";
    let url = path_display_to_url(original);
    assert_eq!(url_to_api_path(&url), original);
}

// ─── progress_name（進捗ダイアログ表示名, #765）──────────────────────────────

#[test]
fn progress_name_prefers_supplied_names() {
    // presentation 層が引き回す人間可読名（`FileItem.name`, #467）を優先する。
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    let names = vec!["My File.txt".to_string()];
    assert_eq!(p.progress_name(&path, Some(&names), 0), "My File.txt");
}

#[test]
fn progress_name_decodes_url_encoded_fallback() {
    // names 無し経路: `file_name()` は URL エンコード済み ("My%20File.txt") を返すため、
    // デコードして実名（"My File.txt"）へ戻す（#765）。
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    assert_eq!(p.progress_name(&path, None, 0), "My File.txt");
}

#[test]
fn progress_name_decodes_non_ascii_fallback() {
    // 非 ASCII セグメントも `path_display_to_url` でエンコードされるためデコードする。
    let p = DropboxProvider::create();
    let path = home_url("%E6%97%A5%E6%9C%AC%E8%AA%9E.txt");
    assert_eq!(p.progress_name(&path, None, 0), "日本語.txt");
}

// ─── DropboxEntry → FileItem / JSON パース（models.rs）───────────────────────

#[test]
fn dropbox_entry_maps_file_fields() {
    let entry: DropboxEntry = serde_json::from_str(
        r#"{".tag":"file","name":"memo.txt","path_display":"/Work/memo.txt","size":42,"server_modified":"2024-01-02T03:04:05Z"}"#,
    )
    .expect("file entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
    assert_eq!(item.size, 42);
    assert_eq!(
        item.path,
        PathBuf::from("https://www.dropbox.com/home/Work/memo.txt")
    );
    assert!(item.last_modified.is_some(), "server_modified should parse");
}

#[test]
fn dropbox_entry_maps_folder_type() {
    let entry: DropboxEntry =
        serde_json::from_str(r#"{".tag":"folder","name":"docs","path_display":"/docs"}"#)
            .expect("folder entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.file_type, FileType::Directory);
    // size 省略時は default(0)
    assert_eq!(item.size, 0);
    assert!(item.last_modified.is_none());
}

#[test]
fn dropbox_entry_without_path_display_falls_back_to_home() {
    let entry: DropboxEntry =
        serde_json::from_str(r#"{".tag":"file","name":"x.txt"}"#).expect("entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.path, PathBuf::from("https://www.dropbox.com/home"));
}

#[test]
fn list_folder_response_parses_pagination_fields() {
    let resp: ListFolderResponse = serde_json::from_str(
        r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"CUR","has_more":true}"#,
    )
    .expect("list_folder response should parse");
    assert_eq!(resp.entries.len(), 1);
    assert_eq!(resp.cursor, "CUR");
    assert!(resp.has_more);
}

// ─── 一覧（list_folder / continue, mockito）─────────────────────────────────

#[test]
fn list_directory_maps_entries_and_sorts_folders_first() {
    let mut server = Server::new();
    // ファイルが先、フォルダーが後の順で返しても finalize_listing でフォルダー優先になる。
    let _m = server
        .mock("POST", "/files/list_folder")
        // ルート列挙は API パス "" ＋ 非再帰を送る契約。
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "", "recursive": false }),
        ))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"memo.txt","path_display":"/memo.txt","size":42},
                {".tag":"folder","name":"docs","path_display":"/docs"}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, &home_url("")).expect("list should succeed");

    assert_eq!(items.len(), 2);
    // フォルダー優先
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].size, 42);
}

#[test]
fn list_directory_paginates_with_continue_cursor() {
    let mut server = Server::new();
    // 1 ページ目: has_more=true でカーソルを返す。
    let _p0 = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"CUR","has_more":true}"#,
        )
        .create();
    // 2 ページ目: continue は 1 ページ目のカーソル "CUR" を転送する契約。
    let _p1 = server
        .mock("POST", "/files/list_folder/continue")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "CUR" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"b.txt","path_display":"/b.txt"}],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, &home_url("")).expect("pagination should collect all pages");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a.txt");
    assert_eq!(items[1].name, "b.txt");
}

// ─── exists / get_item / エラーマッピング（get_metadata, mockito）────────────

#[test]
fn get_item_returns_file_item() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/Work/memo.txt" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"memo.txt","path_display":"/Work/memo.txt","size":7}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_item(&home_url("Work/memo.txt"))
        .expect("get_item should succeed");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
    assert_eq!(item.size, 7);
}

#[test]
fn get_item_maps_409_to_path_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .get_item(&home_url("missing.txt"))
        .expect_err("409 should map to PathNotFound");
    assert!(
        matches!(err, AppError::PathNotFound(_)),
        "expected PathNotFound, got {err:?}"
    );
}

#[test]
fn get_item_maps_401_to_unauthorized() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(401)
        .with_body(r#"{"error_summary":"expired_access_token/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .get_item(&home_url("a.txt"))
        .expect_err("401 should map to Unauthorized");
    assert!(
        matches!(err, AppError::Unauthorized),
        "expected Unauthorized, got {err:?}"
    );
}

#[test]
fn exists_true_on_metadata_hit() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(fs.exists(&home_url("a.txt")));
}

#[test]
fn exists_false_on_409() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(!fs.exists(&home_url("missing.txt")));
}

// ─── 書き込み系メタ操作（create_dir/create_file/rename/delete/copy/move）─────

#[test]
fn create_dir_returns_input_path() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/create_folder_v2")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/NewFolder", "autorename": false }),
        ))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"folder","name":"NewFolder","path_display":"/NewFolder"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let created = fs
        .create_dir(&home_url("NewFolder"), None)
        .expect("create_dir should succeed");
    // 階層パスベースのため作成パスは入力パスそのもの。
    assert_eq!(created, home_url("NewFolder"));
}

#[test]
fn create_file_returns_path_from_response() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        // 空ファイル作成は親 "/Work" ＋ base_name から "/Work/a.txt" を組み、mode=add で送る。
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/Work/a\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"add""#.to_string()),
            ]),
        )
        // #1080: 長さ 0 のボディにも `Content-Length: 0` を明示する。reqwest は長さ 0 の
        // ボディに長さヘッダーも chunked も付けず、長さを要求するサーバーは 411 で拒否する
        // （Graph の前段 IIS が実際にそうだった＝#1077）。ヘッダーが欠けるとこの mock に
        // 一致せず create_file が Err になる＝回帰を検出できる。
        .match_header("content-length", "0")
        .with_status(200)
        // 実機の POST /2/files/upload 応答（FileMetadata 単体）には ".tag" が付かない。
        // #764 回帰: ".tag" 欠如でも create_file がデシリアライズに成功すること。
        .with_body(r#"{"name":"a.txt","path_display":"/Work/a.txt","size":0}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let created = fs
        .create_file(&home_url("Work"), "a.txt")
        .expect("create_file should succeed");
    assert_eq!(created, home_url("Work/a.txt"));
}

#[test]
fn rename_calls_move_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/move_v2")
        // from_path/to_path の取り違えを検知する（同一親配下で名前だけ差し替える契約）。
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Work/old.txt",
            "to_path": "/Work/new.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"new.txt","path_display":"/Work/new.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(&home_url("Work/old.txt"), "new.txt", None)
        .expect("rename should succeed");
    m.assert();
}

#[test]
fn delete_items_calls_delete_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete should succeed");
    // クラウドはごみ箱パスを捕捉できないため空 Vec（Undo 対象外）。
    assert!(trashed.is_empty());
    m.assert();
}

#[test]
fn copy_items_calls_copy_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/copy_v2")
        // src はそのまま、宛先は dest_parent 配下に元ファイル名を付ける契約。
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let dests = fs
        .copy_items(
            &[home_url("Src/a.txt")],
            None,
            &home_url("Dest"),
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy should succeed");
    assert!(dests.is_empty());
    m.assert();
}

#[test]
fn move_items_calls_move_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let dests = fs
        .move_items(
            &[home_url("Src/a.txt")],
            None,
            &home_url("Dest"),
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("move should succeed");
    assert!(dests.is_empty());
    m.assert();
}

#[test]
fn duplicate_item_copies_into_src_parent() {
    let mut server = Server::new();
    // duplicate_parent は src.parent() を使うため copy 先は /Work。
    let m = server
        .mock("POST", "/files/copy_v2")
        // 複製先は src.parent()="/Work" 配下 ＋ new_name。dest_dir="/Ignored" は使われない。
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Work/a.txt",
            "to_path": "/Work/a copy.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a copy.txt","path_display":"/Work/a copy.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    // dest_dir は階層パス provider では無視され src.parent() が採用される。
    fs.duplicate_item(
        &home_url("Work/a.txt"),
        &home_url("Ignored"),
        "a copy.txt",
        None,
    )
    .expect("duplicate should succeed");
    m.assert();
}

// ─── ダウンロード（reader, content API）─────────────────────────────────────

#[test]
fn open_read_streams_download_body() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/download")
        // ダウンロード対象パスは Dropbox-API-Arg ヘッダーで渡す契約。
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""path":"/Work/a\.txt""#.to_string()),
        )
        .with_status(200)
        .with_body("hello dropbox")
        .create();

    let fs = create_test_fs(&server.url());
    let mut reader = fs
        .open_read(&home_url("Work/a.txt"))
        .expect("open_read should succeed");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello dropbox");
    m.assert();
}

// ─── アップロード（writer, content API）──────────────────────────────────────

/// 小さいファイル（< 4MB）はセッションを開かず simple upload で送る。
///
/// `DropboxWriter` の flush は自前の current-thread ランタイムを `block_on` するため、
/// 既存ランタイムのない通常の `#[test]`（＋ 同期版 `Server`）で実行する。
#[test]
fn open_write_small_uses_simple_upload() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        // simple upload は宛先 path ＋ mode=overwrite を Dropbox-API-Arg で渡す。
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/a\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"overwrite""#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt","size":5}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("a.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    writer.write_all(b"hello").expect("write should succeed");
    writer.flush().expect("flush should upload");
    drop(writer);

    m.assert();
}

/// 0 バイトのファイルでも simple upload を 1 回だけ送る（#1080）。
///
/// Dropbox は書き込み前の実体作成を要求しない（`requires_create_before_write` が false）ため、
/// ここで送らないと 0 バイトのファイルをコピーしても Dropbox 側にファイルが作られないまま
/// 成功扱いになる。`flush` は `Drop` からも呼ばれるので、`expect(1)` で 2 度目の空ボディ
/// 上書きが起きないことも併せて確認する。
#[test]
fn open_write_empty_file_uploads_once() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/empty\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"overwrite""#.to_string()),
            ]),
        )
        // 長さ 0 のボディでも長さを明示する（reqwest は付けない）。
        .match_header("content-length", "0")
        .expect(1)
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"empty.txt","path_display":"/empty.txt","size":0}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("empty.txt"), Some(0), None, None)
        .expect("open_write should succeed");
    // 1 バイトも書かずに flush する（0 バイトのファイルをコピーしたときの経路）。
    writer.flush().expect("flush should upload an empty file");
    drop(writer);

    m.assert();
}

/// 1 バイトも書かれず明示的な `flush()` も経ていない writer は、`Drop` で何も送らない（#1080）。
///
/// `cross_fs_copy_items` は writer を作った直後・最初の `write` の前にキャンセル判定と
/// `reader.read()` を行うため、そこで中断すると未使用の writer が `Drop` される。ここで空ボディを
/// 送ると `mode: overwrite` なので、**既存ファイルへの上書きコピーを中断しただけで宛先が
/// 0 バイトになる**。空ファイルの確定を許すのは明示的な `flush()` だけ。
#[test]
fn open_write_unused_writer_sends_nothing_on_drop() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .expect(0)
        .with_status(200)
        .create();

    let fs = create_test_fs(&server.url());
    let writer = fs
        .open_write(&home_url("victim.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    // 書き込みも flush もせずに捨てる（キャンセル／読み取り失敗で中断した経路）。
    drop(writer);

    m.assert();
}

/// アップロードが失敗しても `Drop` が空ボディを送り直さない（#1080）。
///
/// `flush` は `Drop` からも呼ばれる。「1 度でも送ったか」を**成功時だけ**立てると、
/// 転送が失敗したあとに `Drop` の 2 度目の `flush` が空ボディを送り、失敗したはずの
/// 宛先に 0 バイトのファイルができてしまう。送信は 1 回だけであることを `expect(1)` で
/// 検証する（2 度目が飛ぶと受信 2 件で `assert` が落ちる）。
#[test]
fn open_write_failure_does_not_resend_empty_body_on_drop() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .expect(1)
        .with_status(500)
        .with_body("upstream error")
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("fail.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    writer.write_all(b"hello").expect("write should buffer");
    writer.flush().expect_err("flush should surface the 500");
    drop(writer);

    m.assert();
}

/// 4MB を超えるデータは Upload Session（start → append_v2 → finish）へ切り替える。
///
/// 5MB を 2 回書くと、1 回目で start、2 回目で append_v2、flush で finish が呼ばれる。
#[test]
fn open_write_large_uses_upload_session() {
    let mut server = Server::new();
    let start = server
        .mock("POST", "/files/upload_session/start")
        // セッション開始は close=false（追記継続）を送る。
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""close":false"#.to_string()),
        )
        .with_status(200)
        .with_body(r#"{"session_id":"SID"}"#)
        .create();
    // 2 チャンク目の追記は start で得た session_id と、直前までにアップロード済みの
    // オフセット（1 チャンク分 = 4194304）を cursor に載せる契約。
    let append = server
        .mock("POST", "/files/upload_session/append_v2")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""session_id":"SID""#.to_string()),
                Matcher::Regex(r#""offset":4194304"#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body("")
        .create();
    // finish は累積オフセット（2 チャンク = 8388608）と commit 先 path を送る。
    let finish = server
        .mock("POST", "/files/upload_session/finish")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""session_id":"SID""#.to_string()),
                Matcher::Regex(r#""offset":8388608"#.to_string()),
                Matcher::Regex(r#""path":"/big\.bin""#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"big.bin","path_display":"/big.bin"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("big.bin"), Some(10 * 1024 * 1024), None, None)
        .expect("open_write should succeed");
    let chunk = vec![b'x'; 5 * 1024 * 1024];
    writer
        .write_all(&chunk)
        .expect("first write should succeed");
    writer
        .write_all(&chunk)
        .expect("second write should succeed");
    writer.flush().expect("flush should finish the session");
    drop(writer);

    start.assert();
    append.assert();
    finish.assert();
}

/// Dropbox の `files/delete_v2` は trash 行きのため、恒久削除は宣言しない（#862）。
#[test]
fn test_does_not_declare_permanent_delete() {
    assert!(!DropboxProvider::create().deletes_permanently());
}

// ─── 外部オープン（#858）─────────────────────────────────────────────────────

/// Dropbox Web はフォルダーを開いて 1 件をプレビューする作りなので、項目 URL を
/// `…/home/{親}?preview={名前}` へ整える。API 往復は不要。
#[test]
fn browser_url_points_at_the_file_preview() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs
        .browser_url(&PathBuf::from(
            "https://www.dropbox.com/home/Work/Reports/q4.xlsx",
        ))
        .unwrap();
    assert_eq!(
        url,
        "https://www.dropbox.com/home/Work/Reports?preview=q4.xlsx"
    );
}

/// ルート直下のファイルでも親は `…/home` になり、形が崩れない。
#[test]
fn browser_url_handles_root_level_file() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs
        .browser_url(&PathBuf::from("https://www.dropbox.com/home/q4.xlsx"))
        .unwrap();
    assert_eq!(url, "https://www.dropbox.com/home?preview=q4.xlsx");
}

/// Dropbox は Office 直リンクを持たないため、実行は必ずブラウザ経路へ落ちる（#858）。
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    assert!(
        fs.document_url(&PathBuf::from("https://www.dropbox.com/home/q4.xlsx"))
            .is_err()
    );
}
