//! Dropbox ファイルシステム（`RestCloudFileSystem<DropboxProvider>`）のテスト。
//!
//! - 純粋関数（`models.rs` のパス変換・JSON パース・`FileItem` 変換）はサーバー不要。
//! - api/reader/writer レイヤは `mockito` でモックサーバーを立て、`with_base_url` /
//!   `provider_mut().content_base_url` で api / content 両ホストをそこへ向けて検証する。
//!   （api の `/files/list_folder` 等と content の `/files/upload` 等はパスが衝突しない
//!   ため、単一のモックサーバー URL で両方を賄える。）

use super::models::{DropboxEntry, ListFolderResponse, path_display_to_url, url_to_api_path};
use super::{DropboxFileSystem, DropboxProvider, header_safe_json};
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileSystem, FileType, SearchableFileSystem, TrashedItem, VecSink, WebOpenableFileSystem,
    WritableFileSystem, collect_directory,
};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate, OverwriteChoice};
use crate::domain::virtual_path::SearchQuery;
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

// ─── テスト用スキャフォールド ─────────────────────────────────────────────────

/// api / content 両方を `url`（モックサーバー）へ向けた Dropbox FS を作る。
fn create_test_fs(url: &str) -> DropboxFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::Dropbox);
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
        url_to_api_path("https://www.dropbox.com/home/Work/Projects").unwrap(),
        "/Work/Projects"
    );
}

#[test]
fn url_to_api_path_root_is_empty() {
    // ルート（home そのもの）は空文字＝Dropbox API のルート指定。
    assert_eq!(url_to_api_path("https://www.dropbox.com/home").unwrap(), "");
}

/// `/home` を剥がせない URL は**空文字列（＝ルート指定）へ畳まず**エラーにする（#1800）。
///
/// 畳んでいた頃は、共有リンクを貼るとエラーも警告も出さずに `files/list_folder` が
/// **アカウントのルート**を列挙し、実機ではルートを開いたのと区別が付かなかった。
///
/// #1806 で入口は共有リンクも `VirtualPath::Dropbox` として受けるようになったが、それは
/// 列挙の入口（`resolve_sharing_url`）が**正規パスへ差し替えてから**ここへ渡す形なので、
/// この関数の契約は変わらない——共有リンクをそのまま渡されたらエラーである。**同じ握り潰しを
/// 二度と作らない**ためにここで型として塞ぐ。
#[test]
fn url_to_api_path_rejects_urls_outside_home() {
    for url in [
        // 共有リンク（現行形式・フォルダー共有・旧形式）。
        "https://www.dropbox.com/scl/fi/abc123/report.xlsx",
        "https://www.dropbox.com/scl/fo/def456/AAA",
        "https://www.dropbox.com/s/xyz789/notes.txt",
        // dropbox.com 上の任意のページ。
        "https://www.dropbox.com/login",
        "https://www.dropbox.com/",
        "https://www.dropbox.com",
        // `/home` の**隣**。境界を見ないと `work/x` という先頭スラッシュ無しの API パスになる。
        "https://www.dropbox.com/homework/x",
        // そもそも Dropbox ですらない。
        "https://example.com/home/Work",
    ] {
        assert!(
            matches!(url_to_api_path(url), Err(AppError::UnsupportedUrl(u)) if u == url),
            "`/home` 配下でない URL はルート指定へ畳まずエラーにすること: {url}"
        );
    }
}

#[test]
fn url_to_api_path_normalizes_backslashes() {
    // Windows の PathBuf::join が挿入し得る "\\" を "/" に正規化する。
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home\\Work\\a.txt").unwrap(),
        "/Work/a.txt"
    );
}

/// 末尾スラッシュ付きのルート（`…/home/`）は入口が `…/home` へ潰すので、ここへは届かない。
///
/// 届いたとしても API パスは `/` になり、Dropbox はルートを**空文字列でしか**受けないので
/// `path/malformed_path` で失敗する。潰す場所は 1 つ（`from_string`）だという境界をここに
/// 書き残す。
#[test]
fn url_to_api_path_does_not_canonicalize_the_trailing_slash_root() {
    use crate::domain::virtual_path::VirtualPath;

    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home/").to_canonical_url(),
        "https://www.dropbox.com/home",
        "ルートの綴りは入口で 1 つへ潰す"
    );
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/").unwrap(),
        "/"
    );
}

#[test]
fn url_to_api_path_decodes_percent_encoding() {
    // path_display_to_url がエンコードしたセグメントを元に戻す。
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt").unwrap(),
        "/日本語.txt"
    );
}

/// クエリ付きの URL を貼り付けても、FS 境界に届くパスは既にクエリ抜きになっている（#1788）。
///
/// クエリを落とすのは `VirtualPath::from_string` の 1 点で、ここはその不変条件が実際に効いて
/// いることを FS 側から確かめる。落とす前は API へ `/Work?role=personal` を送り、ブラウザーへ
/// 渡す URL も `?` が 2 個ある形（`…/home?preview=Work?role=personal`）に壊れていた。
#[test]
fn query_bearing_url_reaches_the_filesystem_without_its_query() {
    use crate::domain::virtual_path::VirtualPath;

    let stored = VirtualPath::from_string("https://www.dropbox.com/home/Work?role=personal")
        .to_canonical_url();
    assert_eq!(url_to_api_path(&stored).unwrap(), "/Work");

    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs.browser_url(&PathBuf::from(stored)).unwrap();
    assert_eq!(url, "https://www.dropbox.com/home?preview=Work");
    assert_eq!(url.matches('?').count(), 1, "生の `?` は 1 個だけ: {url}");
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
    assert_eq!(url_to_api_path(&url).unwrap(), original);
}

// ─── item_name（実名＝進捗ダイアログ表示名かつ衝突検出のキー, #765 / #1153）──

#[test]
fn item_name_prefers_supplied_names() {
    // presentation 層が引き回す人間可読名（`FileItem.name`, #467）を優先する。
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    let names = vec!["My File.txt".to_string()];
    assert_eq!(p.item_name(&path, Some(&names), 0), "My File.txt");
}

#[test]
fn item_name_decodes_url_encoded_fallback() {
    // names 無し経路: `file_name()` は URL エンコード済み ("My%20File.txt") を返すため、
    // デコードして実名（"My File.txt"）へ戻す（#765）。
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    assert_eq!(p.item_name(&path, None, 0), "My File.txt");
}

#[test]
fn item_name_decodes_non_ascii_fallback() {
    // 非 ASCII セグメントも `path_display_to_url` でエンコードされるためデコードする。
    let p = DropboxProvider::create();
    let path = home_url("%E6%97%A5%E6%9C%AC%E8%AA%9E.txt");
    assert_eq!(p.item_name(&path, None, 0), "日本語.txt");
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

// ─── 共有リンクの解決（#1806, mockito）─────────────────────────────────────

/// フォルダーの共有リンク（現行形式）。`rlkey` はリンクの一部なので綴りに含める。
const FOLDER_SHARING_URL: &str = "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0";
/// ファイルの共有リンク（旧形式）。
const FILE_SHARING_URL: &str = "https://www.dropbox.com/s/xyz789/report.xlsx?dl=0";

/// フォルダーの共有リンクは**正規パスの列挙へ差し替わる**（#1806）。
///
/// 差し替えてしまえば以降は普通の項目とまったく同じ経路——子のパスも `join` / `parent` も
/// ダウンロードも、共有リンク専用の第 2 のパス空間を持たずに成立する。
///
/// **大小は `path_display` 側が正。** 1 往復目が返す `path_lower` をそのまま項目 URL にすると
/// `…/home/work/aaa` になり、通常ナビゲーションが作る `…/home/Work/AAA` と**別の値**になる。
/// タブ合流（#1712）・履歴の重複排除・現在パスとの一致判定はいずれも値の等価で見ているので、
/// 揃って外れる。2 往復目（`files/get_metadata`）はそのために払っている。
#[test]
fn sharing_link_listing_resolves_to_the_canonical_path() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "url": FOLDER_SHARING_URL }),
        ))
        .with_status(200)
        // `path_lower` は小文字化されている（Dropbox の仕様）。
        .with_body(r#"{".tag":"folder","id":"id:abc","name":"AAA","path_lower":"/work/aaa"}"#)
        .expect(1)
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "id:abc" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"AAA","path_display":"/Work/AAA"}"#)
        .expect(1)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        // 列挙は**解決後の API パス**へ行く。共有リンクのまま送ると `url_to_api_path` が
        // 剥がせずエラーになる（#1800 でルート指定へ畳むのをやめた）。
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/Work/AAA" }),
        ))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"a.txt","path_display":"/Work/AAA/a.txt","size":3}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    // 解決前はキャッシュが空なので差し替え材料も無い（`SharingUrlResolver` は no-op）。
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        None
    );

    let items = collect_directory(&fs, Path::new(FOLDER_SHARING_URL)).expect("list should succeed");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].path,
        PathBuf::from("https://www.dropbox.com/home/Work/AAA/a.txt"),
        "子は正規のパス空間に乗ること"
    );

    // 列挙が埋めたキャッシュを `SharingUrlResolver` が読み、タブのパスが正規 URL へ変わる。
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home/Work/AAA")),
        "`path_lower` の小文字ではなく `path_display` の綴りであること"
    );
}

/// ファイルの共有リンクは**親フォルダー**へ解決する（#1806）。
///
/// ファイル自身のパスを返しても `files/list_folder` が `not_folder` で落ちるだけで、利用者は
/// 何も見られない——それでは「この URL は開けません」で止まる #1800 の状態と変わらない。
/// 親フォルダーを開けば目的のファイルはその一覧の中にあり、アドレスバーとパンくずも解決先を
/// 表示するので、どこが開いたのかは隠れない。
#[test]
fn sharing_link_to_a_file_resolves_to_its_parent_folder() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        .with_body(
            r#"{".tag":"file","id":"id:f1","name":"report.xlsx","path_lower":"/work/report.xlsx"}"#,
        )
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"report.xlsx","path_display":"/Work/report.xlsx"}"#)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/Work" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"report.xlsx","path_display":"/Work/report.xlsx","size":9}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, Path::new(FILE_SHARING_URL)).expect("list should succeed");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "report.xlsx");
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FILE_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home/Work"))
    );
}

/// ルート直下のファイルの共有リンクはルートへ落ちる（#1806）。
///
/// 親を素で `rsplit('/')` すると空文字列になり、`path_display_to_url("")` が `…/home` を返す
/// ——Dropbox API のルート指定は空文字列なので、そこまで揃って初めて列挙が成立する。
#[test]
fn sharing_link_to_a_file_at_the_root_resolves_to_the_root() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","id":"id:f2","name":"a.txt","path_lower":"/a.txt"}"#)
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt"}"#)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "" })))
        .with_status(200)
        .with_body(r#"{"entries":[],"cursor":"","has_more":false}"#)
        .create();

    let fs = create_test_fs(&server.url());
    collect_directory(&fs, Path::new(FILE_SHARING_URL)).expect("list should succeed");
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FILE_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home"))
    );
}

/// 他人が作った共有リンクは**そうと分かるエラー**で止める（#1806）。
///
/// `path_lower` は「リンク先が自分の Dropbox にあり、かつリンクの作成者も自分」のときだけ
/// 返る。欠けていれば自分のパス空間に居場所が無いので、翻訳先がそもそも存在しない。
/// [`AppError::UnsupportedUrl`]（「この URL は開けません」）と分けるのは、**URL の綴りは
/// 正しい**から——打ち直しても直らないので、案内すべきことが違う。
///
/// **2 往復目は起きない。** `id` があっても `files/get_metadata` は自分の項目しか引けず、
/// 投げれば 409 が返るだけで往復が 1 つ無駄になる。
#[test]
fn sharing_link_outside_the_account_is_reported_as_such() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        // 他人のリンクでも `id` と `name` は返る。分岐の材料は `path_lower` の有無だけ。
        .with_body(r#"{".tag":"folder","id":"id:zzz","name":"Shared"}"#)
        .expect(1)
        .create();
    let no_get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"Shared","path_display":"/Shared"}"#)
        .expect(0)
        .create();
    let no_list = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(r#"{"entries":[],"cursor":"","has_more":false}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let err = collect_directory(&fs, Path::new(FOLDER_SHARING_URL)).expect_err("should fail");
    assert!(
        matches!(&err, AppError::SharingLinkNotInAccount(u) if u == FOLDER_SHARING_URL),
        "共有リンクの URL つきで「自分のアカウントに無い」と言うこと: {err:?}"
    );
    no_get.assert();
    no_list.assert();
    // 失敗した以上キャッシュは埋まらない。共有リンクのままの値が残るが、`parent()` /
    // `join()` がそれを不透明な locator として扱うので壊れない（#1796 / #1808）。
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        None
    );
}

/// **共有リンクの基点ではサーバー検索を引き受けない**（#1806）。
///
/// `search_v2` の `options.path` は `url_to_api_path` を通した API パスを要求するが、共有リンクは
/// それで剥がせない。走査へ譲れば、走査が呼ぶ列挙の側で解決が効いて正規パスの配下が普通に
/// 検索される（Graph 双子の `search_capability_declines_sharing_link_bases` と同じ整理）。
///
/// **対照が要る**——「常に偽」にする変異は共有リンクだけ見ていても通ってしまう。
#[test]
fn search_capability_declines_sharing_link_bases() {
    // 往復は起きない（能力宣言は純粋な判定）。ベース URL は使われない。
    let fs = create_test_fs("http://127.0.0.1:1");
    let query = SearchQuery::new("report");
    for url in [FOLDER_SHARING_URL, FILE_SHARING_URL] {
        assert!(
            !fs.supports_search(Path::new(url), &query),
            "共有リンクの基点は引き受けない: {url}"
        );
    }
    assert!(
        fs.supports_search(&home_url("Work"), &query),
        "通常の場所は従来どおり引き受ける"
    );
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

#[test]
fn try_exists_is_false_on_409_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(!fs.try_exists(&home_url("missing.txt")).unwrap());
}

/// 409 でも `path/not_found` 以外（閲覧制限のある実在ファイル等）は「無い」ではない（#2139）。
/// ステータスだけで畳むと `Ok(false)` になり、タグ掃除がそのキーを恒久削除する。
#[test]
fn try_exists_keeps_a_409_that_is_not_path_not_found_as_an_error() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/locked.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/restricted_content/..","error":{".tag":"path","path":{".tag":"restricted_content"}}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let result = fs.try_exists(&home_url("locked.txt"));
    assert!(
        matches!(&result, Err(AppError::DropboxError(msg)) if msg.contains("restricted_content")),
        "{result:?}"
    );
}

#[test]
fn try_exists_propagates_a_500_and_exists_folds_it() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(500)
        .with_body("internal server error")
        .create();

    let fs = create_test_fs(&server.url());
    let result = fs.try_exists(&home_url("a.txt"));
    assert!(
        matches!(result, Err(AppError::DropboxError(_))),
        "{result:?}"
    );
    assert!(!fs.exists(&home_url("a.txt")));
}

// ─── 書き込み系メタ操作（create_dir/create_file/rename/delete/copy/move）─────

#[test]
fn create_dir_joins_the_parent_and_the_name() {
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
        .create_dir(&home_url(""), "NewFolder", None)
        .expect("create_dir should succeed");
    // 階層パスベースなので、作成パスは親と名前を連結したもの（#1855）。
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
        .create_file(&home_url("Work"), "a.txt", None)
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
    let probe = no_conflict_probe(&mut server, "/Dest/a.txt");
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
    probe.assert();
}

/// 集中複写 / 集中移動（#1479）の宛先名は、**衝突検出にも `to_path` にも同じ綴りで載る**。
///
/// 探す先を出所の名前のままにすると、置く名前とは別の項目の有無を尋ねることになり、宛先に
/// 既にある同名を見落とす。逆に `to_path` へ載せ忘れると、確認だけ畳んだ名前で行って実際は
/// 出所の名前で置くことになり、別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が
/// 防ぐはずのものが起きる。**2 つの綴りが揃っていること**がここの主題。
#[test]
fn copy_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/2024_a.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/2024_a.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"2024_a.txt","path_display":"/Dest/2024_a.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    m.assert();
    probe.assert();
}

/// 移動も同じ（#1479）。**コピーだけ直して移動を忘れる**のが対の動詞で最もありがちな落とし方。
#[test]
fn move_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/2024_a.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/2024_a.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"2024_a.txt","path_display":"/Dest/2024_a.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/a.txt")],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");

    m.assert();
    probe.assert();
}

#[test]
fn move_items_calls_move_v2() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/a.txt");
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
    probe.assert();
}

// ─── 同一アカウント内 copy/move の衝突解決（#1153）──────────────────────────
//
// `supports_native_transfer()` が既定 `true` のため、この経路は共通層の
// `cross_fs_copy_items`（＝競合を尋ねる場所）を通らない。宛先の同名検出から
// `ConflictResolver` の結論の反映まで FS の責務になる。

/// 宛先に同名が無いことを表す衝突検出の 1 往復（`get_metadata` が 409 = path/not_found）。
fn no_conflict_probe(server: &mut Server, api_path: &str) -> mockito::Mock {
    server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": api_path })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..."}"#)
        .expect(1)
        .create()
}

/// 宛先フォルダーの列挙（一意名・一時名の空き判定に使う）。
fn dest_listing(server: &mut Server, names: &[&str]) -> mockito::Mock {
    let entries = names
        .iter()
        .map(|n| {
            format!(
                r#"{{".tag":"file","name":"{}","path_display":"/Dest/{}"}}"#,
                n, n
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/Dest" })))
        .with_status(200)
        .with_body(format!(
            r#"{{"entries":[{}],"cursor":"c","has_more":false}}"#,
            entries
        ))
        .create()
}

/// 宛先に同名（ファイル）があることを表す衝突検出の 1 往復。
fn conflict_probe(server: &mut Server, api_path: &str, size: u64) -> mockito::Mock {
    let name = api_path.rsplit('/').next().unwrap_or_default().to_string();
    server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": api_path })))
        .with_status(200)
        .with_body(format!(
            r#"{{".tag":"file","name":"{}","path_display":"{}","size":{},"server_modified":"2026-01-01T00:00:00Z"}}"#,
            name, api_path, size
        ))
        .create()
}

/// 上書きは「一時名で転送 → 既存を削除 → 目的の名前へ改名」の順で行う。
///
/// Dropbox の copy_v2 / move_v2 に replace 相当が無いための 3 手だが、**削除は転送が成功して
/// から**であることが要点（レビュー指摘 P1）。
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    let dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    // 比較材料（#801）のためコピー元も 1 度だけ取りに行く。
    let src_probe = conflict_probe(&mut server, "/Src/a.txt", 9).expect(1);
    // 一時名の空きを見るための宛先の列挙。
    let _listing = dest_listing(&mut server, &["a.txt"]);
    // ① 一時名で転送する（この時点では既存にまだ手を触れていない）。
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "to_path": "/Dest/a.txt.nextfiler-replacing",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt.nextfiler-replacing"}}"#)
        .expect(1)
        .create();
    // ② 置けたことを一時名で引き直す。
    let placed = conflict_probe(&mut server, "/Dest/a.txt.nextfiler-replacing", 9).expect(1);
    // ③ ここで初めて既存を消す。
    let delete = server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/Dest/a.txt" })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .expect(1)
        .create();
    // ④ 一時名を目的の名前へ直す。
    let rename = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Dest/a.txt.nextfiler-replacing",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    dest_probe.assert();
    src_probe.assert();
    copy.assert();
    placed.assert();
    delete.assert();
    rename.assert();
    assert!(
        conflict.overwrote(),
        "上書きしたので Undo 対象から外す記録が立つ（#560）"
    );
}

/// **転送に失敗したら既存を消さない**（レビュー指摘 P1）。
///
/// 先に消す実装だと、認証切れ・通信障害・quota で転送が落ちたときに既存だけが失われる。
/// 上書きの承認は「転送に失敗したら消えてよい」の承認ではない。
#[test]
fn copy_items_overwrite_keeps_existing_when_transfer_fails() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _listing = dest_listing(&mut server, &["a.txt"]);
    // 一時名への転送が失敗する（quota 超過などの想定）。
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(507)
        .with_body(r#"{"error_summary":"insufficient_space/..."}"#)
        .expect(1)
        .create();
    let delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_err(), "転送の失敗はそのままエラーとして返る");
    copy.assert();
    delete.assert();
}

/// 「スキップ」を選んだら 1 リクエストも投げない。
#[test]
fn copy_items_skip_leaves_destination_untouched() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// コピー後の検証（#1387）の「未検証」の材料は、**実際に送った項目だけ**。衝突でスキップした
/// 項目まで入れると、運んでいないものが問題の行になる。
///
/// 全件を入れる変異で落ちる（`a.txt` がスキップされても `server_copied` に載る）。
#[test]
fn copied_items_exclude_skipped_conflicts() {
    let mut server = Server::new();
    // a.txt は宛先に居る＝スキップ。b.txt は居ない＝送る。
    let _a_dest = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _a_src = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _b_dest = no_conflict_probe(&mut server, "/Dest/b.txt");
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/b.txt",
            "to_path": "/Dest/b.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"b.txt","path_display":"/Dest/b.txt"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (outcome, res) = fs.copy_items_partial(
        &[home_url("Src/a.txt"), home_url("Src/b.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
        true,
    );

    assert!(res.is_ok(), "{res:?}");
    copy.assert();
    assert_eq!(outcome.server_copied, Some(vec![home_url("Src/b.txt")]));
}

/// 「キャンセル」は操作全体を `OperationCancelled` で止める。
#[test]
fn copy_items_cancel_aborts_operation() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "{:?}",
        res
    );
    copy.assert();
}

/// 「両方残す」は `resolve_duplicate_name` で決めた別名（`a.txt` → `a~1.txt`）へコピーする。
/// 空き名の判定は宛先フォルダーを 1 度だけ列挙して行う。
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let listing = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "path": "/Dest",
        })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}],"cursor":"c","has_more":false}"#,
        )
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a~1.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a~1.txt","path_display":"/Dest/a~1.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    listing.assert();
    copy.assert();
    assert!(
        !conflict.overwrote(),
        "既存を残したので上書き記録は立たない（Undo 対象から外さない）"
    );
}

/// 移動の「両方残す」も 1 往復。`move_v2` の `to_path` に別名を載せる（移動＋改名を分けない）。
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _listing = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}],"cursor":"c","has_more":false}"#,
        )
        .create();
    let mv = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a~1.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a~1.txt","path_display":"/Dest/a~1.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.move_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    mv.assert();
}

/// フォルダー同士の上書きは投げる前に止める（既存フォルダーの中身ごと消してしまうため、
/// Explorer / クロス FS コピーの「マージ」とは結果が別物になる・#1102 / #1124 と同じ判断）。
#[test]
fn copy_items_overwrite_folder_is_rejected_before_sending() {
    let mut server = Server::new();
    let _dest_probe = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/Dest/sub" })))
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"sub","path_display":"/Dest/sub"}"#)
        .create();
    let _src_probe = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/Src/sub" })))
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"sub","path_display":"/Src/sub"}"#)
        .create();
    let delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.copy_items(
        &[home_url("Src/sub")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "sub"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    delete.assert();
    copy.assert();
}

/// 衝突検出のパス組み立ては、FS 境界のパス規約どおり**セグメントをエンコードしてから**繋ぐ。
///
/// 実名に `%` 由来の並びを含むと差が出る（`50%20off.txt` を素で繋ぐと `get_metadata` 側の
/// デコードで `50 off.txt` に化け、宛先の同名を取り違える・#765 と同じ罠）。
#[test]
fn copy_items_encodes_the_name_when_probing_for_conflicts() {
    let mut server = Server::new();
    let probe = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({
            "path": "/Dest/50%20off.txt",
        })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..."}"#)
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"50%20off.txt","path_display":"/Dest/50%20off.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let names = vec!["50%20off.txt".to_string()];
    fs.copy_items(
        &[home_url("Src/50%2520off.txt")],
        Some(&names),
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    probe.assert();
    copy.assert();
}

/// 「すべて上書き」が確定した後（`needs_conflict_info()` が偽）は、比較材料のためのコピー元取得を省く。
/// 省かないと多数選択の一括コピーで件数ぶんの往復をそのまま無駄に払う。
#[test]
fn copy_items_skips_comparison_metadata_when_not_asking() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let src_probe = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/Src/a.txt" })))
        .with_status(200)
        .expect(0)
        .create();
    let _listing = dest_listing(&mut server, &["a.txt"]);
    let _placed = conflict_probe(&mut server, "/Dest/a.txt.nextfiler-replacing", 9);
    let _delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();
    let _rename = server
        .mock("POST", "/files/move_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt.nextfiler-replacing"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    // `preapproved` は「上書きを事前承認済み」＝以後尋ねない状態（#940）。
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::preapproved(&noop);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    src_probe.assert();
    copy.assert();
}

// ─── 宛先名の URL デコード（#1161）──────────────────────────────────────────
//
// FS 境界の Dropbox パスは各セグメントが `path_display_to_url` でエンコード済み
// （`My File.txt` → `My%20File.txt`）だが、`copy_v2` / `move_v2` の `from_path` / `to_path` は
// デコード済みの API パスで送る契約。`src.file_name()` をそのまま繋ぐと `to_path` だけが
// エンコードされたままになり、宛先に `My%20File.txt` という名前のファイルが作られる。
// 進捗表示名で同じ罠を踏んだ #765 と同型。

#[test]
fn copy_items_decodes_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/My File.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        // 空白は境界のパスでは "%20"。宛先も実名（"My File.txt"）でなければならない。
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/My File.txt",
            "to_path": "/Dest/My File.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"My File.txt","path_display":"/Dest/My File.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/My%20File.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn copy_items_decodes_non_ascii_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/日本語.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/日本語.txt",
            "to_path": "/Dest/日本語.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"日本語.txt","path_display":"/Dest/日本語.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn move_items_decodes_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/My File.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/My File.txt",
            "to_path": "/Dest/My File.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"My File.txt","path_display":"/Dest/My File.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/My%20File.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn move_items_decodes_non_ascii_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/日本語.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/日本語.txt",
            "to_path": "/Dest/日本語.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"日本語.txt","path_display":"/Dest/日本語.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");
    m.assert();
    probe.assert();
}

/// 別名（`new_name`）が渡る経路は**デコードを挟まずそのまま使う**（#1161）。
///
/// `duplicate_item` / 「両方残す」で渡る別名は既に実名なので、ここで一緒にデコードすると
/// `%` を含む正当なファイル名が壊れる。別名側には**デコードすると別物になる** `%20` を、
/// 元パス側には `%25`（＝実名の `%`）を置き、「宛先は素通し・元パスはデコード」の
/// 両方が同時に成り立つことを見る。
#[test]
fn duplicate_item_uses_supplied_name_verbatim() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            // 元パスの "%25" は実名の "%" へ戻る。
            "from_path": "/Work/100%.txt",
            // 別名の "%20" は空白へ戻さない（"Q1%20FY24.txt" という名前のファイルは作れる）。
            "to_path": "/Work/Q1%20FY24.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"Q1%20FY24.txt","path_display":"/Work/Q1%20FY24.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    fs.duplicate_item(
        &home_url("Work/100%25.txt"),
        &home_url("Ignored"),
        "Q1%20FY24.txt",
        None,
        None,
    )
    .1
    .expect("duplicate should succeed");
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
        None,
    )
    .1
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

/// Dropbox の `delete_v2` はごみ箱行きで、ファイルは ID、フォルダーは削除前に控えた配下を鍵に戻せる
/// （#2751）ので、復元可能なごみ箱送りを宣言する（#2713）。
#[test]
fn test_declares_restorable_trash() {
    assert!(DropboxProvider::create().trashes_restorably());
}

// ─── ごみ箱からの復元（#2713）────────────────────────────────────────────────

fn mock_delete(server: &mut Server, path: &str, body: &str) -> mockito::Mock {
    server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": path })))
        .with_status(200)
        .with_body(body)
        .create()
}

/// ファイルの削除は応答の `id` を鍵（`trash`）にし、元の URL を `src` に残す。
#[test]
fn trash_one_file_returns_id_key() {
    let mut server = Server::new();
    let _d = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","rev":"015","name":"a.txt"}}"#,
    );
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete");
    assert_eq!(
        trashed,
        vec![TrashedItem {
            src: home_url("a.txt"),
            trash: PathBuf::from("id:AXa"),
        }]
    );
}

// ─── フォルダーのごみ箱送りと復元（#2751）──────────────────────────────────

/// `list_folder {recursive}` の起点 `path` へ返す 1 ページ。
fn mock_tree(server: &mut Server, path: &str, entries: serde_json::Value) -> mockito::Mock {
    server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": path, "recursive": true }),
        ))
        .with_status(200)
        .with_body(
            serde_json::json!({ "entries": entries, "cursor": "c", "has_more": false }).to_string(),
        )
        .create()
}

fn tree_entry(tag: &str, lower: &str, name: &str, id: &str, rev: &str) -> serde_json::Value {
    serde_json::json!({ ".tag": tag, "path_lower": lower, "name": name, "id": id, "rev": rev })
}

/// `/d` = { a.txt（id:A / rev 1）, E/（空）}
fn d_tree() -> serde_json::Value {
    serde_json::json!([
        tree_entry("folder", "/d", "d", "id:D", ""),
        tree_entry("file", "/d/a.txt", "a.txt", "id:A", "1"),
        tree_entry("folder", "/d/e", "E", "id:E", ""),
    ])
}

fn d_key() -> PathBuf {
    super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![super::folder_trash::ManifestFile {
            rel: "a.txt".into(),
            id: "id:A".into(),
            rev: "1".into(),
        }],
        empty_dirs: vec!["E".into()],
    }
    .encode()
}

const FOLDER_DELETED: &str = r#"{"metadata":{".tag":"folder","id":"id:D","name":"d"}}"#;
const NOT_FOLDER_409: &str = r#"{"error_summary":"path/not_folder/..","error":{".tag":"path"}}"#;

/// フォルダーは削除の**前に**配下を控え、その控えを鍵にする。
/// 落ちる条件: 控えない（取り消せない記録のまま）／空のフォルダーが控えに載らない。
#[test]
fn trash_one_folder_records_manifest_key() {
    let mut server = Server::new();
    let _t = mock_tree(&mut server, "/d", d_tree());
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("d")], None, None, None, None)
        .expect("delete");
    assert_eq!(
        trashed,
        vec![TrashedItem {
            src: home_url("d"),
            trash: d_key(),
        }]
    );
}

/// ファイルの削除は列挙が `not_folder` を返すだけで、鍵は今までどおり id。
/// 落ちる条件: `not_folder` を列挙の失敗として扱い削除まで止める／鍵が変わる。
#[test]
fn trash_one_file_probes_not_folder_and_returns_id_key() {
    let mut server = Server::new();
    let probe = mock_post(&mut server, "/files/list_folder", 409, NOT_FOLDER_409, 1);
    let _d = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","name":"a.txt"}}"#,
    );
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete");
    probe.assert();
    assert_eq!(trashed[0].trash, PathBuf::from("id:AXa"));
}

/// 往復の数が上限を超えるフォルダーは控えない（材料なしの削除のまま）。削除そのものは行う。
/// 落ちる条件: 上限を超えても控える／削除を止める。
#[test]
fn trash_one_folder_over_limit_returns_none() {
    let mut server = Server::new();
    let mut entries = vec![tree_entry("folder", "/d", "d", "id:D", "")];
    for i in 0..=super::folder_trash::MAX_RESTORE_UNITS {
        entries.push(tree_entry(
            "file",
            &format!("/d/f{i}"),
            &format!("f{i}"),
            &format!("id:{i}"),
            "1",
        ));
    }
    let _t = mock_tree(&mut server, "/d", serde_json::Value::Array(entries));
    let delete = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.delete_items_partial(&[home_url("d")], None, None, None, None);
    result.expect("delete");
    delete.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![home_url("d")]);
}

/// 列挙に失敗しても削除は行い、そのフォルダーは鍵なし（取り消せない記録）にする。
/// 落ちる条件: 列挙の失敗で削除まで止める。
#[test]
fn trash_one_listing_failure_still_deletes() {
    let mut server = Server::new();
    let _t = mock_post(&mut server, "/files/list_folder", 500, "oops", 1);
    let delete = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.delete_items_partial(&[home_url("d")], None, None, None, None);
    result.expect("delete");
    delete.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![home_url("d")]);
}

/// ファイル 1 件＋控えの取れたフォルダー 1 件の削除は、両方が材料に載る（取り消せる）。
/// 落ちる条件: フォルダーを含む削除が今までどおり取り消せない。
#[test]
fn delete_items_with_folder_has_material() {
    let mut server = Server::new();
    let _probe = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/a.txt" }),
        ))
        .with_status(409)
        .with_body(NOT_FOLDER_409)
        .create();
    let _t = mock_tree(&mut server, "/d", d_tree());
    let _f = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","name":"a.txt"}}"#,
    );
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let paths = [home_url("a.txt"), home_url("d")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    result.expect("delete");
    assert_eq!(
        outcome
            .trashed
            .iter()
            .map(|t| t.trash.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("id:AXa"), d_key()]
    );
}

fn restore_folder(
    fs: &DropboxFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("d"),
            trash: d_key(),
        }],
        None,
        None,
        None,
    )
}

fn mock_restore(
    server: &mut Server,
    path: &str,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": path, "rev": "1" }),
        ))
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

fn mock_mkdir(server: &mut Server, path: &str, expect: usize) -> mockito::Mock {
    server
        .mock("POST", "/files/create_folder_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": path })))
        .with_status(200)
        .with_body(r#"{"metadata":{"name":"E","id":"id:NEW"}}"#)
        .expect(expect)
        .create()
}

/// 元の場所が空いていれば、控えた rev でファイルを戻し、空のフォルダーを作り直す。
/// 落ちる条件: rev を取り違える／空のフォルダーが戻らない／実績が鍵で返らない。
#[test]
fn untrash_folder_restores_files_by_recorded_rev_and_recreates_empty_dirs() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("restore");
    restore.assert();
    mkdir.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// 元の場所に利用者のファイルを含む同名フォルダーがあれば何も呼ばない
/// （`files/restore` はその中へ合流し、同名なら黙って上書きする。実測）。
/// 落ちる条件: 利用者のフォルダーへ合流・上書きする。
#[test]
fn untrash_folder_with_foreign_file_is_conflict_without_restore() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/a.txt", "a.txt", "id:OTHER", "9"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    restore.assert();
    mkdir.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// 途中まで戻した続き（生きているのは控えの id だけ）なら、足りない分だけ戻す。
/// 落ちる条件: 戻し済みのファイルを再び restore する（実測で複製や上書きの元になる）。
#[test]
fn untrash_folder_resumes_restoring_only_missing() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/a.txt", "a.txt", "id:A", "2"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("resume");
    restore.assert();
    mkdir.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// `in_progress`（受け付けたが未完了）は失敗にせず、同じ id で生きるまで待つ。restore は呼び直さない。
/// 落ちる条件: `in_progress` を失敗扱いにする／呼び直して複製を作る。
#[test]
fn untrash_folder_in_progress_waits_until_live() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"in_progress/","error":{".tag":"in_progress"}}"#,
        1,
    );
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:A"}"#,
        1,
    );
    let _mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("restored after in_progress");
    restore.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// 待ちきれなければエラーで止め、記録は残す（gone にしない）。restore は呼び直さない。
/// 落ちる条件: 打ち切りで gone にして記録を捨てる／呼び直す。
#[test]
fn untrash_folder_in_progress_times_out_and_stops() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"in_progress/","error":{".tag":"in_progress"}}"#,
        1,
    );
    let _meta = server
        .mock("POST", "/files/get_metadata")
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create();
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    restore.assert();
    mkdir.assert();
    assert!(matches!(result, Err(AppError::DropboxError(_))));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// 全ファイルがもう戻せなければ gone。空の器だけ作り直さない。
/// 落ちる条件: 記録が Undo の先頭に居座る／空のフォルダーだけ作る。
#[test]
fn untrash_folder_all_gone_is_path_not_found() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let _restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"invalid_revision/..","error":{}}"#,
        1,
    );
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    mkdir.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![d_key()]);
}

fn restore_key(
    fs: &DropboxFileSystem,
    key: PathBuf,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("d"),
            trash: key,
        }],
        None,
        None,
        None,
    )
}

/// 元の場所にファイルが居座っていれば何も呼ばない。落ちる条件: ファイルの下へ戻そうとする。
#[test]
fn untrash_folder_over_a_file_is_conflict() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOLDER_409, 1);
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (_, result) = restore_folder(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
}

/// 中身の無いフォルダーの控えは空で、戻すときは起点自身を作り直す。
/// 落ちる条件: 何も作らずに成功を返す（空のフォルダーが戻らない）。
#[test]
fn untrash_empty_folder_recreates_the_folder_itself() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let mkdir = mock_mkdir(&mut server, "/d", 1);
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key.clone());
    result.expect("restore");
    mkdir.assert();
    assert_eq!(outcome.restored, vec![key]);
}

/// 空のフォルダーの位置にファイルが居座っていれば `AlreadyExists`。
/// 落ちる条件: `path/conflict/file` をフォルダーの既存と同じく成功扱いにする。
#[test]
fn untrash_folder_empty_dir_blocked_by_a_file_is_conflict() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let _restore = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let _mkdir = mock_post(
        &mut server,
        "/files/create_folder_v2",
        409,
        r#"{"error_summary":"path/conflict/file/..","error":{".tag":"path"}}"#,
        1,
    );
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "E"));
    assert!(outcome.restored.is_empty());
}

/// 一部のファイルだけもう戻せないときは、残りを戻して成功（失った分は Dropbox のごみ箱にも無い）。
/// 落ちる条件: 1 件の欠けで全体を gone にして、戻せた分の記録まで捨てる／途中で止める。
#[test]
fn untrash_folder_partly_gone_restores_the_rest() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restored = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let _gone = server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/d/b.txt", "rev": "2" }),
        ))
        .with_status(409)
        .with_body(r#"{"error_summary":"invalid_revision/..","error":{}}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![
            super::folder_trash::ManifestFile {
                rel: "a.txt".into(),
                id: "id:A".into(),
                rev: "1".into(),
            },
            super::folder_trash::ManifestFile {
                rel: "b.txt".into(),
                id: "id:B".into(),
                rev: "2".into(),
            },
        ],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key.clone());
    result.expect("partly restored");
    restored.assert();
    assert_eq!(outcome.restored, vec![key]);
}

/// 控えを取る列挙は `has_more` なら続きを読む。落ちる条件: 1 ページ目だけで控える（配下が欠ける）。
#[test]
fn trash_one_folder_reads_every_page() {
    let mut server = Server::new();
    let _p1 = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(
            serde_json::json!({
                "entries": [
                    tree_entry("folder", "/d", "d", "id:D", ""),
                    tree_entry("file", "/d/a.txt", "a.txt", "id:A", "1"),
                ],
                "cursor": "c1",
                "has_more": true,
            })
            .to_string(),
        )
        .create();
    let p2 = server
        .mock("POST", "/files/list_folder/continue")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "c1" })))
        .with_status(200)
        .with_body(
            serde_json::json!({
                "entries": [tree_entry("folder", "/d/e", "E", "id:E", "")],
                "cursor": "c2",
                "has_more": false,
            })
            .to_string(),
        )
        .expect(1)
        .create();
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("d")], None, None, None, None)
        .expect("delete");
    p2.assert();
    assert_eq!(trashed[0].trash, d_key());
}

/// 控えの id でも、控えと別の場所に居れば（利用者が改名した）戻さない。
/// 落ちる条件: id だけで「戻し済み」と読み、改名された利用者の `b.txt` を id:B の restore で上書きする
/// （PR#2786 P2）。
#[test]
fn untrash_folder_with_manifest_id_at_another_place_is_conflict() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/b.txt", "b.txt", "id:A", "1"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![
            super::folder_trash::ManifestFile {
                rel: "a.txt".into(),
                id: "id:A".into(),
                rev: "1".into(),
            },
            super::folder_trash::ManifestFile {
                rel: "b.txt".into(),
                id: "id:B".into(),
                rev: "2".into(),
            },
        ],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
    assert!(outcome.restored.is_empty());
}

/// 空のフォルダー 2 件をまとめて戻し、片方だけ衝突したとき、実績は戻せた方の鍵だけ。
/// 落ちる条件: 両者が同じ鍵になり、衝突した方まで「戻した」と報告される
/// （履歴が丸ごと Redo 側へ移り、`Y` が利用者の項目を消す。PR#2786 P1）。
#[test]
fn restoring_two_empty_folders_reports_only_the_one_restored() {
    let mut server = Server::new();
    let _d = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/d" })))
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create();
    let _e = mock_tree(
        &mut server,
        "/e",
        serde_json::json!([
            tree_entry("folder", "/e", "e", "id:NEWE", ""),
            tree_entry("file", "/e/user.txt", "user.txt", "id:USER", "9"),
        ]),
    );
    let mkdir = mock_mkdir(&mut server, "/d", 1);
    let empty = |origin: &str| {
        super::folder_trash::FolderManifest {
            origin: origin.into(),
            files: vec![],
            empty_dirs: vec![],
        }
        .encode()
    };
    let (kd, ke) = (empty("id:D"), empty("id:E"));
    assert_ne!(kd, ke);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.restore_trashed(
        &[
            TrashedItem {
                src: home_url("d"),
                trash: kd.clone(),
            },
            TrashedItem {
                src: home_url("e"),
                trash: ke,
            },
        ],
        None,
        None,
        None,
    );
    mkdir.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "e"));
    assert_eq!(outcome.restored, vec![kd]);
}

/// フォルダーの中の往復の合間で取消を見る（1 項目に何分もかかりうるため）。
/// 落ちる条件: 取消を見ずに restore を呼び続ける。
#[tokio::test]
async fn untrash_folder_stops_on_cancel() {
    use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
    use std::sync::atomic::AtomicBool;
    let mut server = Server::new_async().await;
    let _live = server
        .mock("POST", "/files/list_folder")
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create_async()
        .await;
    let restore = server
        .mock("POST", "/files/restore")
        .expect(0)
        .create_async()
        .await;
    let client = crate::infrastructure::http_client::new_client();
    let url = server.url();
    let http = CloudHttp {
        client: &client,
        base_url: &url,
        token: "dummy_token",
    };
    let cancel = AtomicBool::new(true);
    let result = DropboxProvider::create()
        .untrash_one(&http, &home_url("d"), &d_key(), Some(&cancel))
        .await;
    restore.assert_async().await;
    assert!(matches!(result, Err(AppError::OperationCancelled)));
}

fn restore_item(
    fs: &DropboxFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("a.txt"),
            trash: PathBuf::from("id:AXa"),
        }],
        None,
        None,
        None,
    )
}

fn mock_post(
    server: &mut Server,
    endpoint: &str,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", endpoint)
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

const NOT_FOUND_409: &str = r#"{"error_summary":"path/not_found/..","error":{".tag":"path"}}"#;

#[test]
fn untrash_restores_deleted_file() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/a.txt", "include_deleted": true }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"deleted","name":"a.txt"}"#)
        .create();
    let _revs = server
        .mock("POST", "/files/list_revisions")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "id:AXa", "mode": "id" }),
        ))
        .with_status(200)
        .with_body(r#"{"entries":[{"rev":"015abc"}]}"#)
        .create();
    let restore = server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/a.txt", "rev": "015abc" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"file","id":"id:AXa"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    restore.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from("id:AXa")]);
}

/// 元のパスに別の項目が生きているなら `files/restore` を呼ばない（呼ぶと黙って上書きする）。
/// 落ちる条件: 上書きしてしまう実装。
#[test]
fn untrash_live_other_item_is_conflict_without_restore() {
    let mut server = Server::new();
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:OTHER","name":"a.txt"}"#,
        1,
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

#[test]
fn untrash_live_same_id_is_ok_without_restore() {
    let mut server = Server::new();
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:AXa","name":"a.txt"}"#,
        1,
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    result.expect("already restored");
    restore.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from("id:AXa")]);
}

#[test]
fn untrash_revisions_not_found_is_path_not_found() {
    let mut server = Server::new();
    let _meta = mock_post(&mut server, "/files/get_metadata", 409, NOT_FOUND_409, 1);
    let _revs = mock_post(&mut server, "/files/list_revisions", 409, NOT_FOUND_409, 1);
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from("id:AXa")]);
}

#[test]
fn untrash_restore_invalid_revision_is_path_not_found() {
    let mut server = Server::new();
    let _meta = mock_post(&mut server, "/files/get_metadata", 409, NOT_FOUND_409, 1);
    let _revs = mock_post(
        &mut server,
        "/files/list_revisions",
        200,
        r#"{"entries":[{"rev":"015abc"}]}"#,
        1,
    );
    let _restore = mock_post(
        &mut server,
        "/files/restore",
        409,
        r#"{"error_summary":"invalid_revision/..","error":{}}"#,
        1,
    );
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from("id:AXa")]);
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

/// Dropbox は Office 直リンクを持たないため、実行は必ずブラウザー経路へ落ちる（#858）。
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    assert!(
        fs.document_url(&PathBuf::from("https://www.dropbox.com/home/q4.xlsx"))
            .is_err()
    );
}

// ─── サーバーサイド検索（#1301）──────────────────────────────────────────

/// 名前検索は `files/search_v2` へ、**基底を `options.path` に載せ**、`filename_only` を
/// 立てて送る。
///
/// `options.path` が抜けるとドライブ全体が対象になり、フォルダーを起点に絞ったつもりが
/// 無関係な場所のファイルまで並ぶ。結果を見ても「たまたま無かった」と区別できないため、
/// 要求ボディで固定する。
#[test]
fn search_sends_the_base_folder_and_filename_only() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/search_v2")
        .match_body(Matcher::Json(serde_json::json!({
            "query": "report",
            "options": {
                "path": "/Work",
                "max_results": 200,
                "file_status": "active",
                "filename_only": true,
            },
        })))
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "report.txt",
                    "path_display": "/Work/Sub/report.txt", "size": 12,
                    "server_modified": "2026-01-02T03:04:05Z"}}}
               ], "has_more": false}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        &home_url("Work"),
        &SearchQuery::new("report"),
        &mut sink,
        None,
    )
    .expect("検索は成功するべき");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // 結果のパスは Web URL 形式。ここが API パスのままだと、開くことも列挙することもできない。
    assert_eq!(sink.items[0].path, home_url("Work/Sub/report.txt"));
    assert_eq!(sink.items[0].size, 12);
}

/// `content:` を指定したときだけ `filename_only` を落とす（＝本文も索引対象にする）。
#[test]
fn search_enables_full_text_for_content_queries() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/search_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "query": "needle",
            "options": { "filename_only": false },
        })))
        .with_status(200)
        .with_body(r#"{"matches": [], "has_more": false}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        &home_url(""),
        &SearchQuery::parse_omnibar_text("content:needle"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
}

/// `has_more` の間は `search/continue_v2` でカーソルを進める。カーソルを無視すると
/// 1 ページ目だけで打ち切られ、「見つからない」と誤読される。
#[test]
fn search_follows_the_continuation_cursor() {
    let mut server = Server::new();
    let _p1 = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "a.txt", "path_display": "/a.txt"}}}
               ], "has_more": true, "cursor": "CUR"}"#,
        )
        .create();
    let _p2 = server
        .mock("POST", "/files/search/continue_v2")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "CUR" })))
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "b.txt", "path_display": "/b.txt"}}}
               ], "has_more": false}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url(""), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
}

/// 実体を持たない一致（`.tag` が `metadata` 以外）は捨てる。
#[test]
fn search_skips_matches_without_metadata() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "deleted"}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "ok.txt", "path_display": "/ok.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url(""), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// **サーバーサイド検索の結果にも「場所」列が出る**（#1301 × #1303）。
///
/// 所在は `path_display` の親部分から起点ぶんを落として組む。起点直下（`None`）・1 段下・
/// 起点の外、の 3 通りを並べる。1 つだけだと「常に親の名前を出す」実装でも緑になる。
#[test]
fn search_results_carry_their_location_relative_to_the_base() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "direct.txt",
                    "path_display": "/Work/direct.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "nested.txt",
                    "path_display": "/Work/2024/Q1/nested.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "outside.txt",
                    "path_display": "/Workshop/outside.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url("Work"), &SearchQuery::new("txt"), &mut sink, None)
        .unwrap();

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
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // `/Work` は `/Workshop` の接頭辞。境界を見ずに切ると `shop` になる。
            ("outside.txt".to_string(), Some("Workshop".to_string())),
        ]
    );
}

/// **起点と `path_display` の大小がずれても所在は相対化される**（#1301 のレビュー指摘）。
///
/// 起点はアドレス入力や保存済みパス由来、`path_display` はサーバーの表示表記由来なので、
/// 同じフォルダーでも大小が食い違う。Dropbox は `name_equivalence()` が `IgnoreCase`。
/// 大小区別で比べていると所在が `Sub` ではなく `Work/Sub` になる。
#[test]
fn search_locations_ignore_case_differences_between_base_and_response() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "direct.txt",
                    "path_display": "/Work/direct.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "nested.txt",
                    "path_display": "/Work/Sub/nested.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    // 起点は小文字。応答は `Work`。
    fs.search(&home_url("work"), &SearchQuery::new("txt"), &mut sink, None)
        .unwrap();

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
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("Sub".to_string())),
        ]
    );
}

/// 表示名は出せないと表明する（#1791）。
///
/// Dropbox の境界パスは各セグメントがパーセントエンコードされた URL なので、そこから取った
/// 名前は表示に使えない（トレイト既定の `Path::file_name()` は
/// `%E6%97%A5%E6%9C%AC%E8%AA%9E` をそのまま返し、タブがその綴りになっていた）。実名を持つ
/// ドメイン側（`VirtualPath::file_name()`）へ呼び出し元を落とすため、ここは `None`。
#[test]
fn display_name_is_not_taken_from_the_encoded_boundary_path() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    assert_eq!(
        fs.get_display_name(&home_url("%E6%97%A5%E6%9C%AC%E8%AA%9E")),
        None
    );
    assert_eq!(fs.get_display_name(&home_url("My%20Work")), None);
    assert_eq!(fs.get_display_name(&home_url("")), None);
}

/// 能力宣言の境界。送る語が無い条件と空フォルダー条件は引き受けず、再帰走査へ譲る。
#[test]
fn search_capability_requires_a_needle() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let base = home_url("Work");
    assert!(fs.supports_search(&base, &SearchQuery::new("report")));
    assert!(fs.supports_search(&base, &SearchQuery::parse_omnibar_text("content:needle")));
    assert!(!fs.supports_search(&base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(&base, &SearchQuery::parse_omnibar_text("x empty:folders")));
}

/// タイムスタンプ変更の宣言と実装が対であること（#1846）。
///
/// Dropbox は id ベースの契約ハーネスには乗らないが、この 1 本だけはケース記述を要さないので
/// Box / Google Drive と同じものを通す。Dropbox API v2 に更新日時を設定する手段は無いので、
/// 宣言は `None`・実装は既定の `Err(Unsupported)` の側で対になる。
#[tokio::test]
async fn timestamp_declaration_matches_implementation() {
    crate::infrastructure::rest_cloud_test_support::assert_timestamp_declaration_matches_implementation::<
        DropboxProvider,
    >("Dropbox", &home_url("a.txt"))
    .await;
}

// ─── create_file: 排他的作成（#2627）────────────────────────────────────────

/// `strict_conflict: true` が載ること。無いと、同一内容（空）の既存に 200 で既存のメタデータが
/// 返り、他者の空ファイルを自分が作った物として扱ってしまう（実測 2026-10-13）。
#[test]
fn create_file_sends_strict_conflict() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""strict_conflict":true"#.to_string()),
        )
        .with_status(200)
        .with_body(r#"{"name":"a.txt","path_display":"/Work/a.txt","size":0}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.create_file(&home_url("Work"), "a.txt", None)
        .expect("create_file should succeed");
    m.assert();
}

#[test]
fn create_file_maps_path_conflict_to_already_exists() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        .with_status(409)
        .with_body(r#"{"error_summary":"path/conflict/file/..","error":{".tag":"path"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .create_file(&home_url("Work"), "a.txt", None)
        .unwrap_err();
    assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
}

/// `path/not_found` など別の 409 は `AlreadyExists` にしない。
#[test]
fn create_file_does_not_map_other_409_to_already_exists() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..","error":{".tag":"path"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .create_file(&home_url("Work"), "a.txt", None)
        .unwrap_err();
    assert!(matches!(err, AppError::DropboxError(_)), "{err:?}");
}

#[test]
fn declares_exclusive_create() {
    let server = Server::new();
    assert!(create_test_fs(&server.url()).supports_exclusive_create());
}
