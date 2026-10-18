//! [`filesystem`](super) の単体テスト（mockito のモックサーバーに対して実行）。
//!
//! 重点は 3 つ:
//!
//! 1. **フラットなキー空間を階層に見せる写像**（`CommonPrefixes` ＝ フォルダー、
//!    フォルダーマーカーを中身として出さない）。
//! 2. **衝突解決**。S3 には「既存なら失敗する」書き込みが無いので、事前確認を怠ると
//!    既存を無確認で壊す（#1153）。
//! 3. **バケット境界のガード**。ルート直下の作成・削除はバケット操作になるため、
//!    生の API エラーではなく理由の分かるエラーで止める。

use super::*;
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::infrastructure::s3_filesystem::client::S3Endpoint;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;

fn fs_for(server: &mockito::Server) -> S3FileSystem {
    let url = url::Url::parse(&server.url()).unwrap();
    let client = S3Client::new(
        S3Endpoint {
            host: url.host_str().unwrap().to_string(),
            port: url.port().unwrap(),
            secure: false,
            path_style: true,
        },
        SigningCredentials {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "us-east-1".to_string(),
        },
    )
    .unwrap();
    S3FileSystem::new(Arc::new(client), "minio.local".to_string())
}

/// 「このプレフィックスの配下には何も無い」を返す一覧モック。
///
/// `expand_source` は**オブジェクトとフォルダーの同名衝突を検出するため常に一覧も引く**ので、
/// ファイルを対象にするテストにも空の一覧応答が要る。
fn mock_empty_listing(server: &mut mockito::Server, bucket: &str) -> mockito::Mock {
    server
        .mock("GET", format!("/{bucket}").as_str())
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create()
}

fn list(fs: &S3FileSystem, path: &str) -> Vec<FileItem> {
    let mut sink = VecSink::default();
    fs.list_directory(Path::new(path), &mut sink, None).unwrap();
    sink.items
}

/// 常に指定の選択を返す競合 UI。
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

// ─── 一覧 ────────────────────────────────────────────────────────────

#[test]
fn test_list_root_shows_buckets_as_folders() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListAllMyBucketsResult><Buckets>\
             <Bucket><Name>zeta</Name></Bucket>\
             <Bucket><Name>alpha</Name></Bucket>\
             </Buckets></ListAllMyBucketsResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/");
    assert_eq!(items.len(), 2);
    assert!(
        items.iter().all(|i| i.is_dir()),
        "バケットはフォルダーに見せる"
    );
    // 名前順に整える（S3 の返却順に依存しない）。
    assert_eq!(items[0].name, "alpha");
    assert_eq!(items[1].name, "zeta");
    // 子のパスは `/バケット`。
    assert_eq!(items[0].path.to_string_lossy(), "/alpha");
}

#[test]
fn test_list_folder_maps_common_prefixes_to_folders() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Prefix>photos/</Prefix>\
             <CommonPrefixes><Prefix>photos/2026/</Prefix></CommonPrefixes>\
             <Contents><Key>photos/a.jpg</Key><Size>10</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/b/photos");
    assert_eq!(items.len(), 2);
    // フォルダー優先。
    assert_eq!(items[0].name, "2026");
    assert!(items[0].is_dir());
    assert_eq!(items[0].path.to_string_lossy(), "/b/photos/2026");
    assert_eq!(items[1].name, "a.jpg");
    assert!(!items[1].is_dir());
    assert_eq!(items[1].size, 10);
}

/// **フォルダーマーカーを中身として出さない。** 出すと、フォルダーを開くたびに
/// 自分自身が子として並び、際限なく潜れてしまう。
#[test]
fn test_list_hides_the_folder_marker_object() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Prefix>photos/</Prefix>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>10</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/b/photos");
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["a.jpg"],
        "フォルダーマーカーは中身に出さない"
    );
}

/// 一覧はページを跨いで全件返すこと（`IsTruncated` の続きを取りに行く）。
#[test]
fn test_list_follows_continuation_token() {
    let mut server = mockito::Server::new();
    let _page1 = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Missing)
        .with_status(200)
        .create();
    let _first = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "list-type".into(),
            "2".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>true</IsTruncated>\
             <NextContinuationToken>T2</NextContinuationToken>\
             <Contents><Key>a.txt</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let _second = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "continuation-token".into(),
            "T2".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>b.txt</Key><Size>2</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let names: Vec<String> = list(&fs, "/b").into_iter().map(|i| i.name).collect();
    assert!(
        names.contains(&"a.txt".to_string()),
        "1 ページ目: {names:?}"
    );
    assert!(
        names.contains(&"b.txt".to_string()),
        "2 ページ目: {names:?}"
    );
}

// ─── get_item ────────────────────────────────────────────────────────

#[test]
fn test_get_item_file() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "42")
        .create();

    let fs = fs_for(&server);
    let item = fs.get_item(Path::new("/b/a.txt")).unwrap();
    assert_eq!(item.name, "a.txt");
    assert!(!item.is_dir());
    assert_eq!(item.size, 42);
}

/// マーカーの無い**暗黙フォルダー**もフォルダーとして解決できること。
#[test]
fn test_get_item_implicit_folder() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "photos/".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let item = fs.get_item(Path::new("/b/photos")).unwrap();
    assert!(item.is_dir(), "配下にキーがあればフォルダー");
    assert_eq!(item.name, "photos");
}

#[test]
fn test_get_item_missing_is_path_not_found() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/nope").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();

    let fs = fs_for(&server);
    let err = fs.get_item(Path::new("/b/nope")).unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    assert!(!fs.exists(Path::new("/b/nope")));
}

/// `try_exists` は `HeadObject` の 404（→ 空の一覧で「無い」を確定）を `Ok(false)` に写す
/// （#2139）。
#[test]
fn test_try_exists_reports_404_as_false() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/nope").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();

    let fs = fs_for(&server);
    assert!(!fs.try_exists(Path::new("/b/nope")).unwrap());
}

/// 権限・通信・署名の失敗は「無い」に畳まない（#2139）。`dest_exists` が「無い」と読むと
/// 無確認の上書きへ進むため、`PathNotFound` ではないことまで確かめる。
#[test]
fn test_try_exists_propagates_403_and_exists_folds_it() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/secret").with_status(403).create();

    let fs = fs_for(&server);
    let err = fs.try_exists(Path::new("/b/secret")).unwrap_err();
    assert!(!matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    assert!(!fs.exists(Path::new("/b/secret")));
}

// ─── 作成 ────────────────────────────────────────────────────────────

/// フォルダー作成は `key/` の 0 バイトマーカーを置く。
///
/// **親がバケットそのもの（キーが空）でも通る**（#1855）。フルパスを受けていたころは
/// `S3Location::Object` 決め打ちで弾いており、親を受けるようになった今その判定を写すと
/// バケット直下の作成を誤って拒む。判定は `create_file` と同じ「バケットがあるか」。
#[test]
fn test_create_dir_puts_a_marker_object() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b"), "photos", None)
        .unwrap();
    // 返すのは末尾 `/` の無い通常のパス（子を join する親になる）。
    assert_eq!(created.to_string_lossy(), "/b/photos");
    put.assert();
}

/// 既存のキーの下へ作るときは、親のキーへ名前を足す（#1855）。
///
/// 親のキーを落とす実装だとマーカーが `2026/` になってバケット直下へ現れるので、`PUT` の
/// URL を見れば必ず落ちる。
#[test]
fn test_create_dir_under_a_key_appends_to_the_parent_key() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/2026/")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b/photos"), "2026", None)
        .unwrap();
    assert_eq!(created.to_string_lossy(), "/b/photos/2026");
    put.assert();
}

/// 名前が空なら**何も PUT しない**（#1871）。
///
/// 関門は [`WritableFileSystem::create_dir`] 側の 1 本だが、S3 で測るのは**素通しの被害が
/// ここだけ黙るから**である。`join_key("", "")` は空キーになり、マーカーが `/` ＝ **`/` と
/// いう名前のオブジェクトを実際に置く**。エラーの種類より先に「往復がゼロ」を固定する。
#[test]
fn test_create_dir_with_an_empty_name_puts_nothing_at_the_bucket_root() {
    let mut server = mockito::Server::new();
    let never = server.mock("PUT", mockito::Matcher::Any).expect(0).create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b"), "", None)
        .unwrap_err();
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "InvalidPath で返ること: {err:?}"
    );
    never.assert();
}

/// キーの下でも同じ（#1871）。素通しするとマーカーが `photos/` ＝ **親自身のキー**になり、
/// 何も増えないのに成功として報告される。
#[test]
fn test_create_dir_with_an_empty_name_does_not_rewrite_the_parent_marker() {
    let mut server = mockito::Server::new();
    let never = server.mock("PUT", mockito::Matcher::Any).expect(0).create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b/photos"), "", None)
        .unwrap_err();
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "InvalidPath で返ること: {err:?}"
    );
    never.assert();
}

#[test]
fn test_create_file_puts_an_empty_object() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/New%20File.txt")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_file(Path::new("/b/photos"), "New File.txt", None)
        .unwrap();
    assert_eq!(created.to_string_lossy(), "/b/photos/New File.txt");
    put.assert();
}

// ─── バケット境界のガード ────────────────────────────────────────────

/// ルート直下のフォルダー作成は**バケット作成**なので、理由の分かるエラーで止める。
#[test]
fn test_create_dir_at_root_is_rejected_with_a_reason() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/"), "new-bucket", None)
        .unwrap_err();
    assert!(err.to_string().contains("bucket"), "got {err}");
}

/// バケットそのものの削除も同様に止める（誤操作でバケットが消えない）。
#[test]
fn test_delete_bucket_is_rejected_with_a_reason() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/my-bucket")], None, None, None, None)
        .unwrap_err();
    assert!(err.to_string().contains("bucket"), "got {err}");
}

// ─── 削除 ────────────────────────────────────────────────────────────

#[test]
fn test_delete_file_sends_one_delete() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let delete = server
        .mock("DELETE", "/b/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    fs.as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/a.txt")], None, None, None, None)
        .unwrap();
    delete.assert();
}

/// **フォルダー削除は配下のキーを 1 件ずつ消す**（S3 に再帰削除は無い）。
#[test]
fn test_delete_folder_removes_every_key_under_the_prefix() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             <Contents><Key>photos/2026/b.jpg</Key><Size>2</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    // マーカー（`photos/`）はプレフィックス列挙に含まれるので **1 回だけ** DELETE される。
    // 列挙とは別に消しに行くと同じキーへ 2 回飛ぶ（実装当初そうなっていた）。
    let d_marker = server
        .mock("DELETE", "/b/photos/")
        .with_status(204)
        .expect(1)
        .create();
    let d_a = server
        .mock("DELETE", "/b/photos/a.jpg")
        .with_status(204)
        .expect(1)
        .create();
    let d_b = server
        .mock("DELETE", "/b/photos/2026/b.jpg")
        .with_status(204)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    fs.as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/photos")], None, None, None, None)
        .unwrap();

    d_a.assert();
    d_b.assert();
    d_marker.assert();
}

/// 削除はごみ箱を経由しない → `TrashedItem` は返さない（Undo 対象外）。
#[test]
fn test_delete_reports_no_trashed_items() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _delete = server.mock("DELETE", "/b/a.txt").with_status(204).create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let trashed = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/a.txt")], None, None, None, None)
        .unwrap();
    assert!(trashed.is_empty());
    assert!(fs.as_writable().unwrap().supports_permanent_delete());
}

/// S3 は削除が恒久でごみ箱が無いので、仮想ごみ箱の対象になる（#1434）。
#[test]
fn test_supports_virtual_trash() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    assert!(
        fs.as_writable()
            .unwrap()
            .supports_virtual_trash(&PathBuf::from("/b/a.txt"))
    );
}

// ─── remove_empty_dir（#2029）────────────────────────────────────────

/// 配下がマーカー自身だけ（＝空フォルダー）なら、マーカーだけを `DELETE` して `Removed`。
#[test]
fn test_remove_empty_dir_deletes_only_the_marker() {
    let mut server = mockito::Server::new();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server
        .mock("DELETE", "/b/photos/")
        .with_status(204)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let outcome = fs
        .as_writable()
        .unwrap()
        .remove_empty_dir(Path::new("/b/photos"))
        .expect("空のフォルダーは消せること");
    assert_eq!(
        outcome,
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    delete.assert();
}

/// 配下にマーカー以外のキーがあれば `Err` を返し、`DELETE` は送らない。
#[test]
fn test_remove_empty_dir_refuses_a_prefix_with_children() {
    let mut server = mockito::Server::new();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server.mock("DELETE", "/b/photos/").expect(0).create();

    let fs = fs_for(&server);
    let result = fs
        .as_writable()
        .unwrap()
        .remove_empty_dir(Path::new("/b/photos"));
    assert!(result.is_err(), "空でないフォルダーを消せてはならない");
    delete.assert();
}

// ─── 衝突解決 ────────────────────────────────────────────────────────

/// 宛先に同名が無ければ確認せずコピーする。
#[test]
fn test_copy_without_conflict_does_not_ask() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // 宛先は存在しない（HEAD 404 → 一覧も空）。
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(404)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// 集中複写 / 集中移動（#1479）の宛先名は、**存在確認のキーにも `CopyObject` のキーにも
/// 同じ綴りで載る**。
///
/// S3 の `CopyObject` は**無条件に上書きする**ので、確認と実際に書くキーが割れると取り返しが
/// つかない——出所の名前で確認して畳んだ名前で書けば既存を無確認で壊し、逆なら畳んだ名前で
/// 確認して出所の名前で書くことになり、この機能が防ぐはずの衝突がそのまま起きる。
#[test]
fn test_copy_probes_and_writes_the_given_dest_name() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // **畳んだ名前で確認する**。出所の名前（`a.txt`）で確認する実装ならこの mock が 0 回になる。
    let probe = server
        .mock("HEAD", "/b/dst/2024_a.txt")
        .with_status(404)
        .expect(1)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/2024_a.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            Some(&[Some("2024_a.txt".to_string())]),
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    probe.assert();
    copy.assert();
}

/// **宛先が既存なら必ず尋ねる。** `Skip` を選んだらコピーを 1 本も投げないこと
/// （S3 の `CopyObject` は無条件に上書きするため、投げた時点で既存が消える）。
#[test]
fn test_copy_conflict_skip_does_not_touch_the_destination() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(0)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// `Overwrite` を選んだらそのまま上書きする。
#[test]
fn test_copy_conflict_overwrite_copies_over() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// `Cancel` は転送全体を中止する。
#[test]
fn test_copy_conflict_cancel_stops_the_operation() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
}

/// #2066: 複製も中止の旗を見る。旗が立っていれば `OperationCancelled` で終わり、
/// **キーを 1 つも複製しない**（`CopyObject` の PUT が 0 回）。
///
/// 旗を先に立てて渡すので、展開（HEAD / 一覧）は済んでもコピーのループの先頭で止まる。
/// `duplicate_item` に旗を配線していない実装は PUT を 1 回打って `Ok` を返す。
#[test]
fn test_duplicate_stops_when_the_cancel_flag_is_raised() {
    use std::sync::atomic::AtomicBool;

    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // 宛先は存在しない（HEAD 404 → 一覧も空）。
    let _dest_head = server.mock("HEAD", "/b/a~1.txt").with_status(404).create();
    let _empty = mock_empty_listing(&mut server, "b");
    let copy = server
        .mock("PUT", "/b/a~1.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let cancel = AtomicBool::new(true);
    let (made, res) = fs.as_writable().unwrap().duplicate_item(
        Path::new("/b/a.txt"),
        Path::new("/b"),
        "a~1.txt",
        None,
        Some(&cancel),
    );
    let err = res.unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert_eq!(made, None, "1 件も運んでいないので何も作っていない");
    copy.assert();
}

// ─── object と同名 prefix の共存 ─────────────────────────────────────

/// **S3 では `foo` オブジェクトと `foo/bar.txt` が共存できる。**
///
/// 親を一覧するとファイル `foo` とフォルダー `foo` の両方が出るが、FS 境界のパスは
/// どちらも `/b/foo` で区別が付かない。「オブジェクトを優先」で畳むと、フォルダーを
/// 削除したつもりで**ファイルの方が消える**。破壊的操作の入口で止めること。
#[test]
fn test_object_colliding_with_a_prefix_is_rejected_instead_of_guessing() {
    let mut server = mockito::Server::new();
    // `foo` はオブジェクトとして存在する。
    let _head = server
        .mock("HEAD", "/b/foo")
        .with_status(200)
        .with_header("Content-Length", "3")
        .create();
    // 同時に `foo/` 配下にもキーがある。
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>foo/bar.txt</Key><Size>7</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    // どちらの実体も触ってはならない。
    let delete_object = server
        .mock("DELETE", "/b/foo")
        .with_status(204)
        .expect(0)
        .create();
    let delete_child = server
        .mock("DELETE", "/b/foo/bar.txt")
        .with_status(204)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/foo")], None, None, None, None)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("both an object and a folder prefix"),
        "曖昧であることを伝える文面にする: {err}"
    );

    delete_object.assert();
    delete_child.assert();
}

// ─── 存在確認のエラーを潰さない ──────────────────────────────────────

/// **「確認できなかった」を「存在しない」に潰さない。**
///
/// 宛先の確認が 403 で失敗したのに「無い」と読むと、S3 の無条件 `CopyObject` が
/// 既存の宛先を無確認で壊す。転送そのものを止めること。
#[test]
fn test_destination_probe_failure_stops_the_transfer() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _src_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "a.txt/".into(),
        ))
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    // 宛先の確認が権限エラーで失敗する。
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(403)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>nope</Message></Error>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(
        matches!(err, AppError::PermissionDenied(_)),
        "確認できなかった理由がそのまま出ること: {err:?}"
    );

    copy.assert();
}

// ─── 自己・自己配下への転送 ──────────────────────────────────────────

/// **同じ場所への移動は実体を失う。** move は「コピーしてから消す」ので、宛先が転送元と
/// 同じキーになると自分自身をコピーしてから消すことになる（#1153 でフラット ID 系に
/// 同型のデータ損失があった）。UI 側の no-op ガードに頼らず FS でも止める。
#[test]
fn test_move_onto_itself_is_rejected_before_deleting() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/dir/a.txt")
        .with_status(200)
        .with_header("Content-Length", "5")
        .create();
    // コピーも削除も**投げてはならない**。
    let copy = server
        .mock("PUT", "/b/dir/a.txt")
        .with_status(200)
        .expect(0)
        .create();
    let delete = server
        .mock("DELETE", "/b/dir/a.txt")
        .with_status(204)
        .expect(0)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .move_items(
            &[PathBuf::from("/b/dir/a.txt")],
            None,
            None,
            Path::new("/b/dir"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("onto itself"), "got {err}");

    copy.assert();
    delete.assert();
}

/// フォルダーを自分の配下へ移すと、先に集めたキー一覧の外へ複製が生まれたうえで
/// 元が消え、木が壊れる。投げる前に止める。
#[test]
fn test_move_a_folder_into_its_own_descendant_is_rejected() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server
        .mock("DELETE", "/b/photos/a.jpg")
        .with_status(204)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .move_items(
            &[PathBuf::from("/b/photos")],
            None,
            None,
            Path::new("/b/photos/2026"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("into itself"), "got {err}");

    delete.assert();
}

/// 別バケットの同名キーは**自己ではない**ので通ること（ガードを効かせすぎない）。
#[test]
fn test_same_key_in_another_bucket_is_not_self() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/src/dir/a.txt")
        .with_status(200)
        .with_header("Content-Length", "5")
        .create();
    let _dest_head = server
        .mock("HEAD", "/dst/dir/a.txt")
        .with_status(404)
        .create();
    let _dest_list = server
        .mock("GET", "/dst")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/dst/dir/a.txt")
        .match_header("x-amz-copy-source", "/src/dir/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "src");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/src/dir/a.txt")],
            None,
            None,
            Path::new("/dst/dir"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

// ─── 読み書き ────────────────────────────────────────────────────────

#[test]
fn test_open_read_on_a_bucket_is_rejected() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    assert!(fs.open_read(Path::new("/b")).is_err());
    assert!(fs.open_read(Path::new("/")).is_err());
}

#[test]
fn test_name_equivalence_is_exact() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    // S3 のキーは大小を区別する。粗く畳むと別物が衝突と読まれる（#1162）。
    assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
}

#[test]
fn test_timestamps_cannot_be_set() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let writable = fs.as_writable().unwrap();
    assert_eq!(writable.timestamp_change_support(), TimestampSupport::None);
    assert!(
        writable
            .update_timestamps(Path::new("/b/a.txt"), None, None, None, None)
            .is_err()
    );
}

/// コピー後の検証（#1387）の「未検証」の材料は、**実際に送った項目だけ**。衝突でスキップした
/// 項目まで入れると、運んでいないものが問題の行になる。
///
/// 全件を入れる変異で落ちる（`a.txt` がスキップされても `server_copied` に載る）。
#[test]
fn copied_items_exclude_skipped_conflicts() {
    let mut server = mockito::Server::new();
    // a.txt は宛先に居る＝スキップ。b.txt は居ない＝送る。
    let _a_src = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _a_dest = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let _b_src = server
        .mock("HEAD", "/b/b.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _b_dest = server
        .mock("HEAD", "/b/dst/b.txt")
        .with_status(404)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");
    let copy = server
        .mock("PUT", "/b/dst/b.txt")
        .match_header("x-amz-copy-source", "/b/b.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcome, res) = fs.as_writable().unwrap().copy_items_partial(
        &[PathBuf::from("/b/a.txt"), PathBuf::from("/b/b.txt")],
        None,
        None,
        Path::new("/b/dst"),
        None,
        &mut conflict,
        None,
        None,
        true,
    );

    assert!(res.is_ok(), "{res:?}");
    copy.assert();
    assert_eq!(outcome.server_copied, Some(vec![PathBuf::from("/b/b.txt")]));
}

/// #2627: `create_file` は条件付き PUT（`If-None-Match: *`）なので排他的作成を宣言する。
#[tokio::test]
async fn s3_declares_exclusive_create() {
    let server = mockito::Server::new_async().await;
    let fs = fs_for(&server);
    assert!(fs.supports_exclusive_create());
}

/// `item_location` を `s3_filesystem::endpoint_profile` に通すと、クライアントを作った identity
/// （host / port / アクセスキー ID / secure）と一致する。`S3SchemeProvider::resolve` が引くキーと
/// 同じ。https と http の両方。
#[test]
fn item_location_matches_resolver_identity() {
    use crate::infrastructure::s3_filesystem::endpoint_profile;
    for secure in [false, true] {
        let client = S3Client::new(
            S3Endpoint {
                host: "s3.example.com".to_string(),
                port: 9000,
                secure,
                path_style: true,
            },
            SigningCredentials {
                access_key_id: "AKIAEXAMPLE".to_string(),
                secret_access_key: "secret".to_string(),
                region: "us-east-1".to_string(),
            },
        )
        .unwrap();
        let fs = S3FileSystem::new(Arc::new(client), "label".to_string());
        let loc = fs.item_location(Path::new("/bucket/dir/a.txt")).unwrap();
        let VirtualPath::S3 {
            host,
            port,
            user,
            path,
            secure: loc_secure,
        } = loc
        else {
            panic!("S3 は VirtualPath::S3");
        };
        assert_eq!(
            endpoint_profile(&host, port, &user, loc_secure),
            endpoint_profile("s3.example.com", 9000, "AKIAEXAMPLE", secure)
        );
        assert_eq!(path, "/bucket/dir/a.txt");
    }
}
