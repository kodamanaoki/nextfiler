//! Unit tests of [`path`](super).
//!
//! Confusing the boundary between the repo_id and the path inside the library would operate on a
//! different library, so it is pinned.

use super::*;

fn item(repo: &str, path: &str) -> SeafileLocation {
    SeafileLocation::Item {
        repo_id: repo.to_string(),
        path: path.to_string(),
    }
}

fn library(repo: &str) -> SeafileLocation {
    SeafileLocation::Library {
        repo_id: repo.to_string(),
    }
}

#[test]
fn test_parse_root() {
    assert_eq!(parse_location_str("/"), SeafileLocation::Root);
    assert_eq!(parse_location_str(""), SeafileLocation::Root);
    assert_eq!(parse_location_str("//"), SeafileLocation::Root);
}

#[test]
fn test_parse_library() {
    assert_eq!(parse_location_str("/r1"), library("r1"));
    assert_eq!(parse_location_str("/r1/"), library("r1"));
}

#[test]
fn test_parse_item_keeps_absolute_inner_path() {
    assert_eq!(parse_location_str("/r1/a.txt"), item("r1", "/a.txt"));
    assert_eq!(parse_location_str("/r1/a/b.txt"), item("r1", "/a/b.txt"));
    // A trailing `/` that points at it as a folder is dropped.
    assert_eq!(parse_location_str("/r1/a/"), item("r1", "/a"));
    assert_eq!(
        parse_location_str("/r1/日本語 (1)/x&y.txt"),
        item("r1", "/日本語 (1)/x&y.txt")
    );
}

#[test]
fn test_parse_location_normalizes_backslashes() {
    assert_eq!(
        parse_location(Path::new("\\r1\\a\\b.txt")),
        item("r1", "/a/b.txt")
    );
}

#[test]
fn test_accessors() {
    assert_eq!(SeafileLocation::Root.repo_id(), None);
    assert_eq!(library("r1").repo_id(), Some("r1"));
    assert_eq!(item("r1", "/a").repo_id(), Some("r1"));
    assert_eq!(library("r1").inner_path(), "/");
    assert_eq!(item("r1", "/a/b").inner_path(), "/a/b");
}

#[test]
fn test_to_fs_path_round_trips_with_parse() {
    for raw in ["/r1", "/r1/a", "/r1/a/b c.txt", "/r1/日本語/x"] {
        let loc = parse_location_str(raw);
        let rebuilt = to_fs_path(loc.repo_id().unwrap(), loc.inner_path());
        assert_eq!(rebuilt, raw);
    }
    assert_eq!(to_fs_path("r1", "/"), "/r1");
    assert_eq!(to_fs_path("r1", ""), "/r1");
    assert_eq!(to_fs_path("r1", "/a/"), "/r1/a");
}

#[test]
fn test_join_inner() {
    assert_eq!(join_inner("/", "a"), "/a");
    assert_eq!(join_inner("", "a"), "/a");
    assert_eq!(join_inner("/a", "b"), "/a/b");
    assert_eq!(join_inner("/a/", "b"), "/a/b");
}

#[test]
fn test_parent_and_name() {
    assert_eq!(parent_and_name("/a/b"), ("/a".to_string(), "b".to_string()));
    assert_eq!(parent_and_name("/b"), ("/".to_string(), "b".to_string()));
    assert_eq!(
        parent_and_name("/a/b/c.txt"),
        ("/a/b".to_string(), "c.txt".to_string())
    );
    assert_eq!(
        parent_and_name("/a/b/"),
        ("/a".to_string(), "b".to_string())
    );
    assert_eq!(parent_and_name("/"), ("/".to_string(), String::new()));
}

#[test]
fn test_reject_library_level_is_unsupported_with_reason() {
    let expected = ErrorDetail::key("error-detail-seafile-no-library-ops").to_string();
    match reject_library_level() {
        AppError::Io(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
            assert_eq!(e.to_string(), expected);
        }
        other => panic!("expected Io(Unsupported), got {other:?}"),
    }
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a canonical URL was passed")]
fn test_parse_location_rejects_canonical_url() {
    parse_location(Path::new("seafile://alice@host/r1/a"));
}
