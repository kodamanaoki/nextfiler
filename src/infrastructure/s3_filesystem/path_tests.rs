//! Unit tests of [`path`](super).
//!
//! In decomposing `/bucket/key`, **mixing up the boundary between the bucket and the key would
//! operate on a different bucket** (for example reading `/a/b` as `bucket=a/b` instead of
//! `bucket=a, key=b`), so the boundary cases are pinned.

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
    // Even without a leading `/` it is treated as the root (a violation of the calling convention,
    // but it is not silently turned into something else).
    assert_eq!(parse_location_str("//"), S3Location::Root);
}

#[test]
fn test_parse_bucket() {
    assert_eq!(parse_location_str("/my-bucket"), bucket("my-bucket"));
    // Even with a trailing `/` (the form pointing at it as a folder) it is the bucket itself.
    assert_eq!(parse_location_str("/my-bucket/"), bucket("my-bucket"));
}

#[test]
fn test_parse_object() {
    assert_eq!(parse_location_str("/b/a.txt"), obj("b", "a.txt"));
    assert_eq!(
        parse_location_str("/b/photos/2026/a.jpg"),
        obj("b", "photos/2026/a.jpg")
    );
    // A trailing `/` is not included in the key (the form pointing at it as a folder).
    assert_eq!(parse_location_str("/b/photos/"), obj("b", "photos"));
}

/// No matter how many `/` the key contains, the bucket is **only the first segment**.
#[test]
fn test_bucket_is_only_the_first_segment() {
    let location = parse_location_str("/b/x/y/z");
    assert_eq!(location.bucket(), Some("b"));
    assert_eq!(location.key(), "x/y/z");
}

#[test]
fn test_listing_prefix() {
    assert_eq!(parse_location_str("/").listing_prefix(), "");
    // Directly under a bucket there is no prefix.
    assert_eq!(parse_location_str("/b").listing_prefix(), "");
    // A folder has a trailing `/` (paired with `delimiter=/` it becomes "only what is directly
    // under").
    assert_eq!(parse_location_str("/b/photos").listing_prefix(), "photos/");
    assert_eq!(
        parse_location_str("/b/photos/2026").listing_prefix(),
        "photos/2026/"
    );
    // The trailing `/` must not be doubled (`photos//` would point at a different key space).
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
        let rebuilt = to_fs_path(location.bucket().unwrap(), location.key());
        assert_eq!(rebuilt, raw, "round trip failed for {raw}");
    }
}

#[test]
fn test_key_base_name() {
    assert_eq!(key_base_name("a.txt"), "a.txt");
    assert_eq!(key_base_name("x/y/a.txt"), "a.txt");
    // The name can be taken even from a folder marker (trailing `/`).
    assert_eq!(key_base_name("x/y/"), "y");
    assert_eq!(key_base_name(""), "");
}

#[test]
fn test_prefix_display_name() {
    // `CommonPrefixes` are returned with a trailing `/`.
    assert_eq!(prefix_display_name("photos/"), "photos");
    assert_eq!(prefix_display_name("photos/2026/"), "2026");
}

#[test]
fn test_join_key() {
    assert_eq!(join_key("", "a.txt"), "a.txt");
    assert_eq!(join_key("photos", "a.txt"), "photos/a.txt");
    // Even if the parent has a trailing `/`, it is not doubled.
    assert_eq!(join_key("photos/", "a.txt"), "photos/a.txt");
}

/// Creating or deleting a bucket is stopped with an error whose reason is clear (not a raw API
/// error).
#[test]
fn test_reject_bucket_level_mentions_buckets() {
    let err = reject_bucket_level();
    let text = err.to_string();
    let expected = ErrorDetail::key("error-detail-s3-no-bucket-ops").to_string();
    assert!(text.contains(&expected), "got {text}");
    assert!(
        matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::Unsupported),
        "got {err:?}"
    );
}

/// A `%` or a space contained in the key is kept as it is (encoding is the responsibility of the
/// signature / URL side, and touching it here would cause double encoding).
#[test]
fn test_keys_are_not_encoded_here() {
    let location = parse_location_str("/b/100% done/My Doc.txt");
    assert_eq!(location.key(), "100% done/My Doc.txt");
    assert_eq!(location.display_name(), "My Doc.txt");
}
