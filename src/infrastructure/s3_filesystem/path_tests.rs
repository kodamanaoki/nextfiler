//! [`path`](super) の単体テスト。
//!
//! `/バケット/キー` の分解は、**バケットとキーの境界を取り違えると別のバケットを
//! 操作してしまう**（`/a/b` を `bucket=a, key=b` でなく `bucket=a/b` と読む等）ため、
//! 境界ケースを固定しておく。

use super::*;

fn obj(bucket: &str, key: &str) -> S3Location {
    S3Location::Object {
        bucket: bucket.to_string(),
        key: key.to_string(),
    }
}

fn bucket(name: &str) -> S3Location {
    S3Location::Bucket {
        bucket: name.to_string(),
    }
}

#[test]
fn test_parse_root() {
    assert_eq!(parse_location_str("/"), S3Location::Root);
    assert_eq!(parse_location_str(""), S3Location::Root);
    // 先頭 `/` が無くてもルート扱い（呼び出し規約違反だが黙って別物にはしない）。
    assert_eq!(parse_location_str("//"), S3Location::Root);
}

#[test]
fn test_parse_bucket() {
    assert_eq!(parse_location_str("/my-bucket"), bucket("my-bucket"));
    // 末尾 `/`（フォルダーとして指した形）でもバケット自身。
    assert_eq!(parse_location_str("/my-bucket/"), bucket("my-bucket"));
}

#[test]
fn test_parse_object() {
    assert_eq!(parse_location_str("/b/a.txt"), obj("b", "a.txt"));
    assert_eq!(
        parse_location_str("/b/photos/2026/a.jpg"),
        obj("b", "photos/2026/a.jpg")
    );
    // 末尾 `/` はキーに含めない（フォルダーとして指した形）。
    assert_eq!(parse_location_str("/b/photos/"), obj("b", "photos"));
}

/// キーに `/` がいくつ含まれても、バケットは**最初のセグメントだけ**。
#[test]
fn test_bucket_is_only_the_first_segment() {
    let location = parse_location_str("/b/x/y/z");
    assert_eq!(location.bucket(), Some("b"));
    assert_eq!(location.key(), "x/y/z");
}

#[test]
fn test_listing_prefix() {
    assert_eq!(parse_location_str("/").listing_prefix(), "");
    // バケット直下はプレフィックス無し。
    assert_eq!(parse_location_str("/b").listing_prefix(), "");
    // フォルダーは末尾 `/` 付き（`delimiter=/` と組で「直下だけ」になる）。
    assert_eq!(parse_location_str("/b/photos").listing_prefix(), "photos/");
    assert_eq!(
        parse_location_str("/b/photos/2026").listing_prefix(),
        "photos/2026/"
    );
    // 末尾 `/` が二重にならないこと（`photos//` は別のキー空間を指してしまう）。
    assert_eq!(parse_location_str("/b/photos/").listing_prefix(), "photos/");
}

#[test]
fn test_display_name() {
    assert_eq!(parse_location_str("/").display_name(), "");
    assert_eq!(parse_location_str("/my-bucket").display_name(), "my-bucket");
    assert_eq!(parse_location_str("/b/a/b/c.txt").display_name(), "c.txt");
}

#[test]
fn test_to_fs_path_roundtrip() {
    for raw in ["/b", "/b/a.txt", "/b/x/y/z"] {
        let location = parse_location_str(raw);
        let rebuilt = to_fs_path(
            location.bucket().unwrap(),
            location.key(),
        );
        assert_eq!(rebuilt, raw, "round trip failed for {raw}");
    }
}

#[test]
fn test_key_base_name() {
    assert_eq!(key_base_name("a.txt"), "a.txt");
    assert_eq!(key_base_name("x/y/a.txt"), "a.txt");
    // フォルダーマーカー（末尾 `/`）でも名前が取れる。
    assert_eq!(key_base_name("x/y/"), "y");
    assert_eq!(key_base_name(""), "");
}

#[test]
fn test_prefix_display_name() {
    // `CommonPrefixes` は末尾 `/` 付きで返る。
    assert_eq!(prefix_display_name("photos/"), "photos");
    assert_eq!(prefix_display_name("photos/2026/"), "2026");
}

#[test]
fn test_join_key() {
    assert_eq!(join_key("", "a.txt"), "a.txt");
    assert_eq!(join_key("photos", "a.txt"), "photos/a.txt");
    // 親の末尾 `/` があっても二重にしない。
    assert_eq!(join_key("photos/", "a.txt"), "photos/a.txt");
}

/// バケットの作成・削除は理由の分かるエラーで止める（生の API エラーにしない）。
#[test]
fn test_reject_bucket_level_mentions_buckets() {
    let err = reject_bucket_level("create folder");
    let text = err.to_string();
    assert!(text.contains("bucket"), "got {text}");
    assert!(text.contains("create folder"), "got {text}");
}

/// キーに含まれる `%` や空白がそのまま保たれること（エンコードは署名・URL 側の責務で、
/// ここで触ると二重エンコードになる）。
#[test]
fn test_keys_are_not_encoded_here() {
    let location = parse_location_str("/b/100% done/My Doc.txt");
    assert_eq!(location.key(), "100% done/My Doc.txt");
    assert_eq!(location.display_name(), "My Doc.txt");
}
