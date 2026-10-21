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
