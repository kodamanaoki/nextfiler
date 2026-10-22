//! `path` のテスト。ツリーは `RawNode` の平文属性ではなく、暗号化なしの `MegaNode` が要らないよう
//! 「名前なし・鍵なし」の素のノードで組む（境界パスはハンドルしか見ない）。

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
    // 先頭・末尾・連続の区切りは無視する。
    assert_eq!(
        parse_boundary(&p("DIR00001//DIR-_002/")).unwrap(),
        vec!["DIR00001".to_string(), "DIR-_002".to_string()]
    );
    // Windows の区切り。
    assert_eq!(
        parse_boundary(&p(r"\DIR00001\DIR00002")).unwrap(),
        vec!["DIR00001".to_string(), "DIR00002".to_string()]
    );
}

#[test]
fn parse_boundary_rejects_bad_segments() {
    for bad in [
        "/short",              // 長さ不足
        "/DIR000012",          // 長さ超過
        "/DIR0000+",           // 文字種（標準 base64 の `+`）
        "/DIR0000 ",           // 空白
        "/日本語日本語日本語", // 非 ASCII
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
        "/DIR00002",          // ルート直下ではない
        "/OTHERDIR/DIR00002", // 親が違う
        "/DIR00001/FILE0001", // 段を飛ばした
        "/DIR00002/DIR00001", // 逆順
        "/RUBBISH0",          // ごみ箱は Cloud Drive の配下ではない
        "/RUBBISH0/TRASHDIR",
        "/ROOT0000", // ルート自身はルート直下にいない
    ] {
        assert!(
            matches!(resolve(&tree, &p(bad)), Err(AppError::PathNotFound(_))),
            "{bad:?}"
        );
    }
    // 形が不正なら InvalidPath。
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
        other => panic!("Existing を期待: {other:?}"),
    }
    // フォルダー自身・ルート自身も既存。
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
        other => panic!("New を期待: {other:?}"),
    };
    assert_eq!(
        new_name("/DIR00001/DIR00002/新しい ファイル.txt"),
        ("DIR00002".to_string(), "新しい ファイル.txt".to_string())
    );
    assert_eq!(
        new_name("/new file (1).txt"),
        ("ROOT0000".to_string(), "new file (1).txt".to_string())
    );
    // 8 文字の英数字でも、親の子にそのハンドルが無ければ名前扱い。
    assert_eq!(
        new_name("/DIR00001/abcd1234"),
        ("DIR00001".to_string(), "abcd1234".to_string())
    );
    // 別の親の子のハンドルも、この親の子でなければ名前。
    assert_eq!(
        new_name("/DIR00001/OTHERDIR"),
        ("DIR00001".to_string(), "OTHERDIR".to_string())
    );
    // `\` 区切り。
    assert_eq!(
        new_name(r"\DIR00001\memo.txt"),
        ("DIR00001".to_string(), "memo.txt".to_string())
    );
}

#[test]
fn resolve_for_write_rejects_bad_parent_chain() {
    let tree = tree();
    // 親の連鎖がずれている（厳密に検証する）。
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
    // 親の区間がハンドルの形でない。
    assert!(matches!(
        resolve_for_write(&tree, &p("/名前/a.txt")),
        Err(AppError::InvalidPath(_))
    ));
    // 親がファイル。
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

// ─── 最後の区間: 名前・旧ハンドル（PR#2754 レビュー P2） ─────────────────

/// 名前つきのツリー。`docs`(DIR00001) に `a.txt` が 2 つ（FILE0001・FILE0002）と `IMG_0001`
/// （ハンドルの形をした名前）、`other`(DIR00002) に `moved.txt`。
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
    // 名前の完全一致。同名が複数なら先頭（取得順）。
    assert_eq!(
        resolve(&tree, &p("/DIR00001/a.txt")).unwrap().handle,
        "FILE0001"
    );
    // ハンドルの形をした名前も、ハンドルとして無ければ名前で引く。
    assert_eq!(
        resolve(&tree, &p("/DIR00001/IMG_0001")).unwrap().handle,
        "FILE0003"
    );
    // 無い名前・大小違いは PathNotFound。
    for bad in ["/DIR00001/none.txt", "/DIR00001/A.TXT", "/DIR00002/a.txt"] {
        assert!(
            matches!(resolve(&tree, &p(bad)), Err(AppError::PathNotFound(_))),
            "{bad:?}"
        );
    }
    // 前の区間が名前なら従来どおり InvalidPath。
    assert!(matches!(
        resolve(&tree, &p("/docs/a.txt")),
        Err(AppError::InvalidPath(_))
    ));
}

#[test]
fn resolve_follows_successor_of_overwritten_handle() {
    let mut tree = named_tree();
    // FILE0001 → NEWHERE1（同じ親）。
    tree.record_successor("FILE0001", "NEWHERE1");
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0001")).unwrap().handle,
        "FILE0001",
        "自身が親の子に居るなら後継より優先"
    );
    tree.remove_subtree("FILE0001");
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0001")).unwrap().handle,
        "NEWHERE1"
    );

    // 連鎖 2 段: FILE0002 → MIDDLE00（もう無い）→ NEWHERE1。
    tree.record_successor("FILE0002", "MIDDLE00");
    tree.record_successor("MIDDLE00", "NEWHERE1");
    tree.remove_subtree("FILE0002");
    assert_eq!(tree.successor_of("FILE0002"), Some("NEWHERE1"));
    assert_eq!(
        resolve(&tree, &p("/DIR00001/FILE0002")).unwrap().handle,
        "NEWHERE1"
    );

    // 後継が別の親の子なら解かない（名前としても無いので PathNotFound）。
    tree.record_successor("GONE0001", "NEWOTHER");
    assert!(matches!(
        resolve(&tree, &p("/DIR00001/GONE0001")),
        Err(AppError::PathNotFound(_))
    ));
    assert_eq!(
        resolve(&tree, &p("/DIR00002/GONE0001")).unwrap().handle,
        "NEWOTHER"
    );

    // 循環しても止まる。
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
    // 旧ハンドルも後継の既存に解ける。
    tree.record_successor("OLDHANDL", "NEWHERE1");
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/OLDHANDL")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "NEWHERE1"
    ));
}

#[test]
fn resolve_for_write_unknown_handle_shaped_name_is_new() {
    let tree = named_tree();
    // 8 文字の英数字でも、後継の表に無ければ名前として新規。
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/IMG_0002")).unwrap(),
        WriteTarget::New { name, .. } if name == "IMG_0002"
    ));
    // 既存の名前（ハンドルの形）は既存。
    assert!(matches!(
        resolve_for_write(&tree, &p("/DIR00001/IMG_0001")).unwrap(),
        WriteTarget::Existing(n) if n.handle == "FILE0003"
    ));
}
