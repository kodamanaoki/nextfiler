//! Tests of `path`. The tree is built not from the plain-text attributes of `RawNode` but from bare
//! nodes with "no name, no key", so that no unencrypted `MegaNode` is needed (the boundary path
//! looks only at handles).

use super::*;
use crate::infrastructure::mega_filesystem::client::{MegaSession, RawFetch, RawNode};

fn tree() -> MegaTree {
    let node = |h: &str, p: &str, t: i64| RawNode {
        h: h.to_string(),
        p: p.to_string(),
        t,
        ..Default::default()
    };
    let session = MegaSession {
        sid: String::new(),
        master_key: [0; 16],
        user_handle: String::new(),
        rsa: None,
        session_key: None,
    };
    MegaTree::from_fetch(
        RawFetch {
            nodes: vec![
                node("ROOT0000", "", 2),
                node("RUBBISH0", "", 4),
                node("DIR00001", "ROOT0000", 1),
                node("DIR00002", "DIR00001", 1),
                node("FILE0001", "DIR00002", 0),
                node("OTHERDIR", "ROOT0000", 1),
                node("TRASHDIR", "RUBBISH0", 1),
            ],
            sn: String::new(),
        },
        &session,
    )
}

fn p(text: &str) -> PathBuf {
    PathBuf::from(text)
}

#[test]
fn parse_boundary_accepts_handle_chains() {
    assert_eq!(parse_boundary(&p("/")).unwrap(), Vec::<String>::new());
    assert_eq!(parse_boundary(&p("")).unwrap(), Vec::<String>::new());
    assert_eq!(
        parse_boundary(&p("/DIR00001/DIR00002")).unwrap(),
        vec!["DIR00001".to_string(), "DIR00002".to_string()]
    );
    // Leading, trailing and repeated separators are ignored.
    assert_eq!(
        parse_boundary(&p("DIR00001//DIR-_002/")).unwrap(),
        vec!["DIR00001".to_string(), "DIR-_002".to_string()]
    );
    // The Windows separator.
    assert_eq!(
        parse_boundary(&p(r"\DIR00001\DIR00002")).unwrap(),
        vec!["DIR00001".to_string(), "DIR00002".to_string()]
    );
}

#[test]
fn parse_boundary_rejects_bad_segments() {
    for bad in [
        "/short",              // too short
        "/DIR000012",          // too long
        "/DIR0000+",           // character kind (the `+` of standard base64)
        "/DIR0000 ",           // whitespace
        "/日本語日本語日本語", // non-ASCII
        "/DIR00001/..",
        "/DIR00001/.",
        "/../DIR00001",
        "/DIR00001/名前",
    ] {
        assert!(
            matches!(parse_boundary(&p(bad)), Err(AppError::InvalidPath(_))),
            "{bad:?}"
        );
    }
}

#[test]
fn boundary_roundtrips_and_children_are_appended() {
    assert_eq!(boundary_from_chain(&[]), p("/"));
    let chain = vec!["DIR00001".to_string(), "DIR00002".to_string()];
    let path = boundary_from_chain(&chain);
    assert_eq!(path, p("/DIR00001/DIR00002"));
    assert_eq!(parse_boundary(&path).unwrap(), chain);
    assert_eq!(
        child_boundary(&path, "FILE0001"),
        p("/DIR00001/DIR00002/FILE0001")
    );
    assert_eq!(child_boundary(&p("/"), "DIR00001"), p("/DIR00001"));
    assert_eq!(
        child_boundary(&p(r"\DIR00001"), "DIR00002"),
        p("/DIR00001/DIR00002")
    );
}

#[test]
fn resolve_root_and_chains() {
    let tree = tree();
    assert_eq!(resolve(&tree, &p("/")).unwrap().handle, "ROOT0000");
    assert_eq!(
        resolve(&tree, &p("/DIR00001/DIR00002/FILE0001"))
            .unwrap()
            .handle,
        "FILE0001"
    );
    assert_eq!(
        resolve(&tree, &p(r"\DIR00001\DIR00002")).unwrap().handle,
        "DIR00002"
    );
}

#[test]
fn resolve_rejects_chains_whose_parentage_is_off() {
    let tree = tree();
    for bad in [
        "/NOSUCH00",
        "/DIR00002",          // not directly under the root
        "/OTHERDIR/DIR00002", // a different parent
        "/DIR00001/FILE0001", // skipped a level
        "/DIR00002/DIR00001", // reverse order
        "/RUBBISH0",          // the trash is not under the Cloud Drive
        "/RUBBISH0/TRASHDIR",
        "/ROOT0000", // the root itself is not directly under the root
    ] {
        assert!(
            matches!(resolve(&tree, &p(bad)), Err(AppError::PathNotFound(_))),
            "{bad:?}"
        );
    }
    // A malformed shape is InvalidPath.
    assert!(matches!(
        resolve(&tree, &p("/..")),
        Err(AppError::InvalidPath(_))
    ));
}

#[test]
fn resolve_for_write_existing_handle() {
    let tree = tree();
    match resolve_for_write(&tree, &p("/DIR00001/DIR00002/FILE0001")).unwrap() {
        WriteTarget::Existing(node) => assert_eq!(node.handle, "FILE0001"),
        other => panic!("expected Existing: {other:?}"),
    }
    // A folder itself and the root itself are also existing.
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "DIR00001"
    ));
    assert!(matches!(
        resolve_for_write(&tree, &p("/")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "ROOT0000"
    ));
}

#[test]
fn resolve_for_write_new_name() {
    let tree = tree();
    let new_name = |path: &str| match resolve_for_write(&tree, &p(path)).unwrap() {
        WriteTarget::New { parent, name } => (parent.handle.clone(), name),
        other => panic!("expected New: {other:?}"),
    };
    assert_eq!(
        new_name("/DIR00001/DIR00002/新しい ファイル.txt"),
        ("DIR00002".to_string(), "新しい ファイル.txt".to_string())
    );
    assert_eq!(
        new_name("/new file (1).txt"),
        ("ROOT0000".to_string(), "new file (1).txt".to_string())
    );
    // Even 8 alphanumeric characters count as a name if the parent has no child with that handle.
    assert_eq!(
        new_name("/DIR00001/abcd1234"),
        ("DIR00001".to_string(), "abcd1234".to_string())
    );
    // The handle of a child of another parent is also a name if it is not a child of this parent.
    assert_eq!(
        new_name("/DIR00001/OTHERDIR"),
        ("DIR00001".to_string(), "OTHERDIR".to_string())
    );
    // The `\` separator.
    assert_eq!(
        new_name(r"\DIR00001\memo.txt"),
        ("DIR00001".to_string(), "memo.txt".to_string())
    );
}

#[test]
fn resolve_for_write_rejects_bad_parent_chain() {
    let tree = tree();
    // The parent's chain is off (verified strictly).
    for bad in [
        "/NOSUCH00/a.txt",
        "/DIR00002/a.txt",
        "/OTHERDIR/DIR00002/a.txt",
    ] {
        assert!(
            matches!(
                resolve_for_write(&tree, &p(bad)),
                Err(AppError::PathNotFound(_))
            ),
            "{bad:?}"
        );
    }
    // The parent's segment does not have the shape of a handle.
    assert!(matches!(
        resolve_for_write(&tree, &p("/名前/a.txt")),
        Err(AppError::InvalidPath(_))
    ));
    // The parent is a file.
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/DIR00002/FILE0001/a.txt")),
        Err(AppError::InvalidPath(_))
    ));
}

#[test]
fn resolve_for_write_rejects_dot_names() {
    let tree = tree();
    for bad in ["/DIR00001/.", "/DIR00001/..", "/.", "/.."] {
        assert!(
            matches!(
                resolve_for_write(&tree, &p(bad)),
                Err(AppError::InvalidPath(_))
            ),
            "{bad:?}"
        );
    }
}

// ─── The last segment: names and old handles (PR#2754 review P2) ─────────────────

/// A tree with names. `docs`(DIR00001) has two `a.txt` (FILE0001, FILE0002) and `IMG_0001` (a name
/// shaped like a handle), and `other`(DIR00002) has `moved.txt`.
fn named_tree() -> MegaTree {
    use crate::infrastructure::mega_filesystem::test_support as ts;
    let mut nodes = ts::base_nodes();
    nodes.extend([
        ts::folder("DIR00001", "ROOT0000", "docs"),
        ts::folder("DIR00002", "ROOT0000", "other"),
        ts::file("FILE0001", "DIR00001", "a.txt", 1),
        ts::file("FILE0002", "DIR00001", "a.txt", 2),
        ts::file("FILE0003", "DIR00001", "IMG_0001", 3),
        ts::file("NEWOTHER", "DIR00002", "moved.txt", 4),
        ts::file("NEWHERE1", "DIR00001", "new.txt", 5),
    ]);
    MegaTree::from_fetch(
        RawFetch {
            nodes: nodes.iter().filter_map(RawNode::from_value).collect(),
            sn: String::new(),
        },
        &ts::session(),
    )
}

#[test]
fn resolve_last_segment_by_name() {
    let tree = named_tree();
    // An exact match of the name. If several have the same name, the first (in fetch order).
    assert_eq!(
        resolve(&tree, &p("/DIR00001/a.txt")).unwrap().handle,
        "FILE0001"
    );
    // A name shaped like a handle is also looked up by name if it does not exist as a handle.
    assert_eq!(
        resolve(&tree, &p("/DIR00001/IMG_0001")).unwrap().handle,
        "FILE0003"
    );
    // A name that does not exist, or one that differs in case, is PathNotFound.
    for bad in ["/DIR00001/none.txt", "/DIR00001/A.TXT", "/DIR00002/a.txt"] {
        assert!(
            matches!(resolve(&tree, &p(bad)), Err(AppError::PathNotFound(_))),
            "{bad:?}"
        );
    }
    // If an earlier segment is a name, it is InvalidPath as before.
    assert!(matches!(
        resolve(&tree, &p("/docs/a.txt")),
        Err(AppError::InvalidPath(_))
    ));
}

/// An old handle counts as there while its successor is a child of the same parent. Fails when: only
/// the exact handle is looked at.
#[test]
fn is_there_accepts_the_successor_of_an_overwritten_handle() {
    let mut tree = tree();
    let path = p("/DIR00001/DIR00002/OLDFILE1");
    assert!(!is_there(&tree, &path));
    tree.record_successor("OLDFILE1", "FILE0001");
    assert!(is_there(&tree, &path));
    assert!(!is_there(&tree, &p("/DIR00001/OLDFILE1")), "another parent");
}

#[test]
fn resolve_follows_successor_of_overwritten_handle() {
    let mut tree = named_tree();
    // FILE0001 → NEWHERE1 (the same parent).
    tree.record_successor("FILE0001", "NEWHERE1");
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0001")).unwrap().handle,
        "FILE0001",
        "if it is itself a child of the parent, it takes precedence over the successor"
    );
    tree.remove_subtree("FILE0001");
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0001")).unwrap().handle,
        "NEWHERE1"
    );

    // A two-step chain: FILE0002 → MIDDLE00 (no longer exists) → NEWHERE1.
    tree.record_successor("FILE0002", "MIDDLE00");
    tree.record_successor("MIDDLE00", "NEWHERE1");
    tree.remove_subtree("FILE0002");
    assert_eq!(tree.successor_of("FILE0002"), Some("NEWHERE1"));
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0002")).unwrap().handle,
        "NEWHERE1"
    );

    // If the successor is a child of another parent it does not resolve (it does not exist as a name
    // either, so PathNotFound).
    tree.record_successor("GONE0001", "NEWOTHER");
    assert!(matches!(
        resolve(&tree, &p("/DIR00001/GONE0001")),
        Err(AppError::PathNotFound(_))
    ));
    assert_eq!(
        resolve(&tree, &p("/DIR00002/GONE0001")).unwrap().handle,
        "NEWOTHER"
    );

    // It stops even with a cycle.
    tree.record_successor("LOOP0001", "LOOP0002");
    tree.record_successor("LOOP0002", "LOOP0001");
    assert!(tree.successor_of("LOOP0001").is_some());
    assert!(resolve(&tree, &p("/DIR00001/LOOP0001")).is_err());
}

#[test]
fn resolve_for_write_existing_name_is_existing() {
    let mut tree = named_tree();
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/a.txt")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "FILE0001"
    ));
    // An old handle also resolves to the successor's existing node.
    tree.record_successor("OLDHANDL", "NEWHERE1");
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/OLDHANDL")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "NEWHERE1"
    ));
}

#[test]
fn resolve_for_write_unknown_handle_shaped_name_is_new() {
    let tree = named_tree();
    // Even 8 alphanumeric characters are new as a name if they are not in the successor table.
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/IMG_0002")).unwrap(),
        WriteTarget::New { name, .. } if name == "IMG_0002"
    ));
    // An existing name (shaped like a handle) is existing.
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/IMG_0001")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "FILE0003"
    ));
}
