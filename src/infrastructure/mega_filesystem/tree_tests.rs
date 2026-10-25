//! `tree` のテスト。暗号化した `f` 相当の入力をテスト内で組み立てて復号を通す。
//! 組み立てには M1 の `crypto`（SDK の公式ベクトルで検証済み）を使う。

use num_bigint::BigUint;
use serde_json::json;

use super::*;
use crate::infrastructure::mega_filesystem::crypto::{
    aes_ecb_encrypt, b64_encode, encode_mpi, encrypt_attributes, pack_file_key,
    parse_rsa_private_key,
};

const ME: &str = "AQIDBAUGBwg";
const MASTER: [u8; 16] = [
    0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE, 0x0F,
];

// 出所: M1 の `crypto_tests` と同じ Python 生成の 512bit RSA 鍵（p, q は 256bit）。
const RSA_P: &str = "b4b7efb9194539d84ec39511f8cb9e5e62318424c2b95a10837889d0e0a819e9";
const RSA_Q: &str = "c85814d7c1c18798860af554424cc4aac13a44cf9814e4995c4c925e080b4bbd";
const RSA_D: &str = "989d39ad47f50149917dd9a9354b1e29956dbee9a42570783ad62ba5cc2ef674d4149a7b6b729e665bb09325be01a776ae8207d0a402eb6dfd4ec8d90eaf181";
const RSA_U: &str = "4b3936d3ed7f0830fee14da259d1aacc677c5d2fc22167964d65dd66b4780863";

fn big(hex: &str) -> BigUint {
    BigUint::parse_bytes(hex.as_bytes(), 16).unwrap()
}

fn session() -> MegaSession {
    MegaSession {
        sid: String::new(),
        master_key: MASTER,
        user_handle: ME.to_string(),
        rsa: None,
        session_key: None,
    }
}

/// 属性 `c`（フィンガープリント）: crc 16 バイト + バイト数 + mtime（リトルエンディアン）。
fn fingerprint(mtime: u64) -> String {
    let mut bytes = vec![0xAB; 16];
    let mut le = Vec::new();
    let mut rest = mtime;
    while rest != 0 {
        le.push(rest as u8);
        rest >>= 8;
    }
    bytes.push(le.len() as u8);
    bytes.extend(le);
    b64_encode(&bytes)
}

fn raw(h: &str, p: &str, t: i64) -> RawNode {
    RawNode {
        h: h.to_string(),
        p: p.to_string(),
        t,
        ts: 1_700_000_000,
        ..Default::default()
    }
}

fn encrypted_key(key: &[u8]) -> String {
    let mut bytes = key.to_vec();
    aes_ecb_encrypt(&MASTER, &mut bytes).unwrap();
    b64_encode(&bytes)
}

fn folder(h: &str, p: &str, name: &str) -> RawNode {
    let key = [h.as_bytes()[0]; 16];
    RawNode {
        u: ME.to_string(),
        k: format!("{ME}:{}", encrypted_key(&key)),
        a: b64_encode(&encrypt_attributes(&key, &json!({"n": name}))),
        ..raw(h, p, 1)
    }
}

fn file_key(seed: u8) -> [u8; 32] {
    pack_file_key(&[seed; 16], &[seed ^ 0x5A; 8], &[seed ^ 0xA5; 8])
}

fn file(h: &str, p: &str, name: &str, size: u64, mtime: Option<u64>) -> RawNode {
    let packed = file_key(h.as_bytes()[0]);
    let aes_key = unpack_file_key(&packed).aes_key;
    let mut attrs = json!({"n": name});
    if let Some(mtime) = mtime {
        attrs["c"] = json!(fingerprint(mtime));
    }
    RawNode {
        u: ME.to_string(),
        s: size,
        k: format!("{ME}:{}", encrypted_key(&packed)),
        a: b64_encode(&encrypt_attributes(&aes_key, &attrs)),
        ..raw(h, p, 0)
    }
}

/// ルート `ROOT0000`・ごみ箱 `RUBBISH0`・Vault `VAULT000` を持つ素の一覧。
fn base_nodes() -> Vec<RawNode> {
    vec![
        raw("ROOT0000", "", 2),
        raw("VAULT000", "", 3),
        raw("RUBBISH0", "", 4),
    ]
}

fn tree_of(mut extra: Vec<RawNode>) -> MegaTree {
    let mut nodes = base_nodes();
    nodes.append(&mut extra);
    MegaTree::from_fetch(
        RawFetch {
            nodes,
            sn: "sn-1".to_string(),
        },
        &session(),
    )
}

#[test]
fn tree_decrypts_names_and_keeps_duplicates() {
    let tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "docs"),
        file("FILE0001", "DIR00001", "a.txt", 10, None),
        // 同じ親に同名が 2 件（MEGA は名前の一意性を課さない）。
        file("FILE0002", "DIR00001", "a.txt", 20, None),
        file("FILE0003", "DIR00001", "b.txt", 30, None),
    ]);
    assert_eq!(tree.sn, "sn-1");
    assert_eq!(tree.root_handle(), Some("ROOT0000"));
    assert_eq!(tree.rubbish_handle(), Some("RUBBISH0"));
    assert_eq!(tree.vault_handle(), Some("VAULT000"));

    let dir = tree.get("DIR00001").unwrap();
    assert_eq!(dir.kind, NodeKind::Folder);
    assert_eq!(dir.name.as_deref(), Some("docs"));
    assert!(matches!(dir.key, Some(NodeKey::Folder(_))));
    assert_eq!(dir.created, 1_700_000_000);

    let kids = tree.children("DIR00001");
    assert_eq!(kids.len(), 3, "同名も潰さない");
    let same = tree.children_named("DIR00001", "a.txt", |a, b| a == b);
    assert_eq!(same.len(), 2);
    assert_eq!(
        same.iter().map(|n| n.size).collect::<Vec<_>>(),
        vec![10, 20]
    );
    // 比較関数は呼び出し側が決める（大文字小文字を無視する FS 向け）。
    let folded = tree.children_named("DIR00001", "B.TXT", |a, b| a.eq_ignore_ascii_case(b));
    assert_eq!(folded.len(), 1);

    let f = tree.get("FILE0003").unwrap();
    assert!(matches!(f.key, Some(NodeKey::File { .. })));
    assert_eq!(f.size, 30);
    assert!(f.attributes.is_some());
    // 鍵の値は Debug に出ない。
    assert_eq!(format!("{:?}", f.key), "Some(NodeKey::File(..))");
}

#[test]
fn tree_keeps_nodes_without_name_or_key_without_panicking() {
    let mut no_name = folder("NONAME01", "ROOT0000", "x");
    {
        let key = [b'N'; 16];
        no_name.k = format!("{ME}:{}", encrypted_key(&key));
        // `n` の無い属性。
        no_name.a = b64_encode(&encrypt_attributes(&key, &json!({"z": 1})));
    }
    let mut no_key = file("NOKEY001", "ROOT0000", "x", 1, None);
    no_key.k = String::new();
    let mut broken_attr = folder("BROKEN01", "ROOT0000", "x");
    broken_attr.a = b64_encode(&[7u8; 32]); // 鍵違いの復号結果は MEGA の接頭辞を持たない
    let mut bad_base64 = folder("BADB6401", "ROOT0000", "x");
    bad_base64.a = "!!!!".to_string();
    let mut share_only = file("SHARE001", "ROOT0000", "x", 1, None);
    share_only.k = format!("OTHERHND:{}", encrypted_key(&file_key(1)));
    let mut short_key = file("SHORT001", "ROOT0000", "x", 1, None);
    short_key.k = format!("{ME}:{}", encrypted_key(&[1u8; 16])); // ファイルなのに 16 バイト
    let mut unknown_kind = raw("UNKNOWN1", "ROOT0000", 99);
    unknown_kind.k = "x".to_string();

    let tree = tree_of(vec![
        no_name,
        no_key,
        broken_attr,
        bad_base64,
        share_only,
        short_key,
        unknown_kind,
    ]);

    for handle in [
        "NONAME01", "NOKEY001", "BROKEN01", "BADB6401", "SHARE001", "SHORT001",
    ] {
        let node = tree
            .get(handle)
            .unwrap_or_else(|| panic!("{handle} が無い"));
        assert_eq!(node.name, None, "{handle}");
        assert_eq!(display_name(node), handle);
        assert_eq!(
            tree.children("ROOT0000")
                .iter()
                .filter(|n| n.handle == handle)
                .count(),
            1
        );
    }
    // 属性が読めない理由が「鍵の欠如」のものは key も None、「属性だけ壊れた」ものは key を保つ。
    assert!(tree.get("NONAME01").unwrap().key.is_some());
    assert!(tree.get("NONAME01").unwrap().attributes.is_some());
    assert!(tree.get("BROKEN01").unwrap().key.is_some());
    assert!(tree.get("BROKEN01").unwrap().attributes.is_none());
    for handle in ["NOKEY001", "SHARE001", "SHORT001"] {
        assert!(tree.get(handle).unwrap().key.is_none(), "{handle}");
    }
    // 未知の種別は保持しない。
    assert!(tree.get("UNKNOWN1").is_none());
}

#[test]
fn tree_picks_my_key_from_a_compound_key() {
    let mut f = file("FILE0001", "ROOT0000", "mine.txt", 5, None);
    let mine = f.k.clone();
    f.k = format!("SHAREHND:{}/{mine}", encrypted_key(&file_key(9)));
    let tree = tree_of(vec![f]);
    assert_eq!(
        tree.get("FILE0001").unwrap().name.as_deref(),
        Some("mine.txt")
    );
}

#[test]
fn tree_decrypts_rsa_encrypted_keys() {
    let (p, q) = (big(RSA_P), big(RSA_Q));
    let mut blob = Vec::new();
    for v in [RSA_P, RSA_Q, RSA_D, RSA_U] {
        blob.extend(encode_mpi(&big(v)));
    }
    let mut session = session();
    session.rsa = Some(parse_rsa_private_key(&blob).unwrap());

    // 平文 = ファイル鍵(32) || 詰め物(30)。先頭が 0 でなく、幅 62 バイト（|p| + |q| - 2）。
    let packed = file_key(0x41);
    let mut plain = packed.to_vec();
    plain.extend([0x11u8; 30]);
    let c = BigUint::from_bytes_be(&plain).modpow(&BigUint::from(65537u32), &(&p * &q));
    let mut f = raw("RSAFILE1", "ROOT0000", 0);
    f.k = b64_encode(&encode_mpi(&c));
    assert!(f.k.len() > 43);
    let aes_key = unpack_file_key(&packed).aes_key;
    f.a = b64_encode(&encrypt_attributes(&aes_key, &json!({"n": "shared.bin"})));

    let mut nodes = base_nodes();
    nodes.push(f);
    let with_rsa = MegaTree::from_fetch(
        RawFetch {
            nodes: nodes.clone(),
            sn: String::new(),
        },
        &session,
    );
    assert_eq!(
        with_rsa.get("RSAFILE1").unwrap().name.as_deref(),
        Some("shared.bin")
    );
    // RSA 鍵が無ければ復号できず、名前なしで保持する。
    let without = MegaTree::from_fetch(
        RawFetch {
            nodes,
            sn: String::new(),
        },
        &self::session(),
    );
    assert!(without.get("RSAFILE1").unwrap().key.is_none());
}

#[test]
fn tree_mtime_from_fingerprint() {
    // 手で組んだ既知の形: crc(16) + 3 + [0x40, 0xE2, 0x01] = 0x01E240 = 123456。
    let mut bytes = vec![0u8; 16];
    bytes.extend([3, 0x40, 0xE2, 0x01]);
    assert_eq!(mtime_from_fingerprint(&b64_encode(&bytes)), Some(123_456));
    // バイト数が 0 なら mtime 0。
    let mut zero = vec![0u8; 16];
    zero.extend([0, 0xFF]);
    assert_eq!(mtime_from_fingerprint(&b64_encode(&zero)), Some(0));
    // 不正: バイト数が残りより多い／9 以上／crc だけ／base64 でない。
    let mut short = vec![0u8; 16];
    short.extend([4, 1, 2]);
    assert_eq!(mtime_from_fingerprint(&b64_encode(&short)), None);
    let mut nine = vec![0u8; 16];
    nine.push(9);
    nine.extend([1u8; 9]);
    assert_eq!(mtime_from_fingerprint(&b64_encode(&nine)), None);
    assert_eq!(mtime_from_fingerprint(&b64_encode(&[0u8; 16])), None);
    assert_eq!(mtime_from_fingerprint("!!"), None);

    // ノードには属性 `c` の mtime が載る。フォルダーと `c` の無いファイルは `None`。
    let tree = tree_of(vec![
        file("FILE0001", "ROOT0000", "with.txt", 1, Some(1_600_000_000)),
        file("FILE0002", "ROOT0000", "without.txt", 1, None),
        folder("DIR00001", "ROOT0000", "d"),
    ]);
    assert_eq!(tree.get("FILE0001").unwrap().mtime, Some(1_600_000_000));
    assert_eq!(tree.get("FILE0002").unwrap().mtime, None);
    assert_eq!(tree.get("DIR00001").unwrap().mtime, None);
}

#[test]
fn handle_chain_and_is_ancestor() {
    let tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "a"),
        folder("DIR00002", "DIR00001", "b"),
        file("FILE0001", "DIR00002", "c.txt", 1, None),
        folder("TRASHDIR", "RUBBISH0", "old"),
        // 親が存在しない（共有など）。
        file("ORPHAN01", "MISSING0", "o.txt", 1, None),
    ]);
    assert_eq!(tree.handle_chain("ROOT0000"), Some(vec![]));
    assert_eq!(
        tree.handle_chain("FILE0001"),
        Some(vec![
            "DIR00001".to_string(),
            "DIR00002".to_string(),
            "FILE0001".to_string()
        ])
    );
    // Cloud Drive の配下でないものは None。
    assert_eq!(tree.handle_chain("TRASHDIR"), None);
    assert_eq!(tree.handle_chain("RUBBISH0"), None);
    assert_eq!(tree.handle_chain("ORPHAN01"), None);
    assert_eq!(tree.handle_chain("NOSUCH00"), None);

    assert!(tree.is_ancestor("DIR00001", "FILE0001"));
    assert!(tree.is_ancestor("ROOT0000", "FILE0001"));
    assert!(!tree.is_ancestor("FILE0001", "DIR00001"));
    assert!(!tree.is_ancestor("DIR00001", "DIR00001"), "真の祖先のみ");
    assert!(!tree.is_ancestor("DIR00001", "TRASHDIR"));
    assert!(!tree.is_ancestor("DIR00001", "NOSUCH00"));
}

#[test]
fn handle_chain_survives_a_cycle() {
    // 壊れた応答（A の親が B、B の親が A）でも止まる。
    let tree = tree_of(vec![
        folder("CYCLE001", "CYCLE002", "a"),
        folder("CYCLE002", "CYCLE001", "b"),
    ]);
    assert_eq!(tree.handle_chain("CYCLE001"), None);
    assert!(!tree.is_ancestor("ROOT0000", "CYCLE001"));
}

#[test]
fn apply_move_remove_rename_insert() {
    let mut tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "a"),
        folder("DIR00002", "ROOT0000", "b"),
        file("FILE0001", "DIR00001", "x.txt", 1, None),
        folder("SUB00001", "DIR00001", "sub"),
        file("FILE0002", "SUB00001", "y.txt", 2, None),
    ]);

    // 移動
    assert!(tree.apply_move("FILE0001", "DIR00002"));
    assert_eq!(
        tree.get("FILE0001").unwrap().parent.as_deref(),
        Some("DIR00002")
    );
    assert_eq!(tree.children("DIR00001").len(), 1);
    assert_eq!(tree.children("DIR00002").len(), 1);
    assert!(!tree.apply_move("NOSUCH00", "DIR00002"));

    // 改名（属性の差し替え）。mtime も属性から更新される。
    let mut attrs = tree.get("FILE0001").unwrap().attributes.clone().unwrap();
    attrs["n"] = json!("renamed.txt");
    attrs["c"] = json!(fingerprint(42));
    assert!(tree.apply_attributes("FILE0001", attrs));
    let node = tree.get("FILE0001").unwrap();
    assert_eq!(node.name.as_deref(), Some("renamed.txt"));
    assert_eq!(node.mtime, Some(42));
    assert!(!tree.apply_attributes("NOSUCH00", json!({})));

    // 追加（`p` の応答）
    let session = session();
    tree.insert_raw_nodes(
        &[file("NEWFILE1", "DIR00002", "new.txt", 7, None)],
        &session,
    );
    assert_eq!(tree.children("DIR00002").len(), 2);
    assert_eq!(
        tree.get("NEWFILE1").unwrap().name.as_deref(),
        Some("new.txt")
    );
    // 同じハンドルの再挿入は置き換える（子リストに二重に載らない）。
    tree.insert_raw_nodes(
        &[file("NEWFILE1", "DIR00002", "again.txt", 8, None)],
        &session,
    );
    assert_eq!(tree.children("DIR00002").len(), 2);
    assert_eq!(tree.get("NEWFILE1").unwrap().size, 8);

    // 部分木の削除
    let before = tree.len();
    assert_eq!(tree.remove_subtree("DIR00001"), 3); // DIR00001, SUB00001, FILE0002
    assert_eq!(tree.len(), before - 3);
    assert!(tree.get("FILE0002").is_none());
    assert!(tree.children("DIR00001").is_empty());
    assert!(
        !tree
            .children("ROOT0000")
            .iter()
            .any(|n| n.handle == "DIR00001")
    );
    assert_eq!(tree.remove_subtree("DIR00001"), 0);
}

// ─── アクションパケット（sc。#2757） ─────────────────────────────────

/// 素のノードを `t` パケットの `f` 要素の JSON にする。
fn node_json(raw: &RawNode) -> Value {
    json!({
        "h": raw.h, "p": raw.p, "u": raw.u, "t": raw.t,
        "a": raw.a, "k": raw.k, "s": raw.s, "ts": raw.ts,
    })
}

fn t_packet(nodes: &[RawNode]) -> Value {
    json!({"a": "t", "t": {"f": nodes.iter().map(node_json).collect::<Vec<_>>()}, "ou": ME})
}

fn names_under(tree: &MegaTree, parent: &str) -> Vec<String> {
    let mut names: Vec<String> = tree
        .children(parent)
        .iter()
        .map(|n| display_name(n))
        .collect();
    names.sort();
    names
}

/// フォルダー `h` の鍵で暗号化した属性 `{"n": name}`（`u` パケットの `at`）。
fn folder_at(h: &str, name: &str) -> String {
    let key = [h.as_bytes()[0]; 16];
    b64_encode(&encrypt_attributes(&key, &json!({"n": name})))
}

#[test]
fn apply_t_adds_and_decrypts_new_nodes() {
    let mut tree = tree_of(vec![]);
    let summary = tree.apply_actions(
        &[t_packet(&[
            folder("DIR00001", "ROOT0000", "docs"),
            file("FILE0001", "DIR00001", "a.txt", 3, Some(1_600_000_000)),
        ])],
        Some("sn-2".to_string()),
        &session(),
    );
    assert_eq!(summary.added, 2);
    assert_eq!(names_under(&tree, "ROOT0000"), vec!["docs"]);
    let file = tree.get("FILE0001").expect("added");
    assert_eq!(file.name.as_deref(), Some("a.txt"));
    assert_eq!(file.mtime, Some(1_600_000_000));
    assert!(file.key.is_some(), "鍵も復号されている");
    assert_eq!(tree.sn, "sn-2");
}

#[test]
fn apply_t_existing_handle_reparents_without_reverting_name() {
    // 自分で作って直後に改名したフォルダー。作成のエコー（古い名前の属性を持つ `t`）が後から届く。
    let mut tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "renamed"),
        folder("DIR00002", "ROOT0000", "other"),
    ]);
    let echo = folder("DIR00001", "ROOT0000", "original");
    let summary = tree.apply_actions(&[t_packet(&[echo])], None, &session());
    assert_eq!(summary.added, 0);
    assert_eq!(
        tree.get("DIR00001").unwrap().name.as_deref(),
        Some("renamed"),
        "既知のノードの `t` は属性を上書きしない"
    );

    // 既知のノードで親が違えば付け替える。
    let moved = folder("DIR00001", "DIR00002", "renamed");
    let summary = tree.apply_actions(&[t_packet(&[moved])], None, &session());
    assert_eq!(summary.moved, 1);
    assert_eq!(names_under(&tree, "DIR00002"), vec!["renamed"]);
    assert_eq!(names_under(&tree, "ROOT0000"), vec!["other"]);
}

#[test]
fn apply_move_as_d_then_t_keeps_subtree() {
    let mut tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "a"),
        folder("DIR00002", "ROOT0000", "b"),
        folder("CHILD001", "DIR00001", "child"),
        file("FILE0001", "CHILD001", "deep.txt", 1, None),
    ]);
    // 実測の形: `d`（m:1）の直後に、移動した部分木全体の `t`。
    let packets = [
        json!({"a": "d", "n": "DIR00001", "m": 1, "ou": ME}),
        t_packet(&[
            folder("DIR00001", "DIR00002", "a"),
            folder("CHILD001", "DIR00001", "child"),
        ]),
    ];
    let summary = tree.apply_actions(&packets, None, &session());
    assert_eq!(summary.removed, 0, "移動は消さない");
    assert_eq!(
        tree.handle_chain("FILE0001").unwrap(),
        vec!["DIR00002", "DIR00001", "CHILD001", "FILE0001"]
    );
    assert_eq!(names_under(&tree, "ROOT0000"), vec!["b"]);
}

/// 移動の `d`（m:1）と `t` が `ir` で別々の束に分かれても、`t` が部分木全体を運ぶ（実測）ので
/// 次の束で元どおりに戻る。
#[test]
fn apply_move_split_across_batches_recreates_subtree() {
    let mut tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "a"),
        folder("DIR00002", "ROOT0000", "b"),
        folder("CHILD001", "DIR00001", "child"),
    ]);
    tree.apply_actions(
        &[json!({"a": "d", "n": "DIR00001", "m": 1})],
        Some("sn-2".to_string()),
        &session(),
    );
    assert!(tree.get("CHILD001").is_none(), "束の終わりで一度外れる");
    tree.apply_actions(
        &[t_packet(&[
            folder("DIR00001", "DIR00002", "a"),
            folder("CHILD001", "DIR00001", "child"),
        ])],
        Some("sn-3".to_string()),
        &session(),
    );
    assert_eq!(
        tree.handle_chain("CHILD001").unwrap(),
        vec!["DIR00002", "DIR00001", "CHILD001"]
    );
    assert_eq!(tree.get("CHILD001").unwrap().name.as_deref(), Some("child"));
}

#[test]
fn apply_d_removes_subtree_after_batch() {
    let mut tree = tree_of(vec![
        folder("DIR00001", "ROOT0000", "a"),
        file("FILE0001", "DIR00001", "x", 1, None),
        folder("DIR00002", "ROOT0000", "b"),
    ]);
    let summary = tree.apply_actions(
        &[
            json!({"a": "d", "n": "DIR00001", "ou": ME}),
            // 二重の削除・手元に無いノードの削除は何もしない。
            json!({"a": "d", "n": "DIR00001"}),
            json!({"a": "d", "n": "GONE0000"}),
        ],
        None,
        &session(),
    );
    assert_eq!(summary.removed, 2, "配下を含めて取り除く");
    assert!(tree.get("FILE0001").is_none());
    assert_eq!(names_under(&tree, "ROOT0000"), vec!["b"]);
}

#[test]
fn apply_u_updates_name_and_ts_and_ignores_unknown() {
    let mut tree = tree_of(vec![folder("DIR00001", "ROOT0000", "old")]);
    let summary = tree.apply_actions(
        &[
            json!({"a": "u", "n": "DIR00001", "u": ME, "at": folder_at("DIR00001", "new"), "ts": 42}),
            json!({"a": "u", "n": "GONE0000", "at": folder_at("GONE0000", "x")}),
        ],
        None,
        &session(),
    );
    assert_eq!(summary.updated, 1);
    let node = tree.get("DIR00001").unwrap();
    assert_eq!(node.name.as_deref(), Some("new"));
    assert_eq!(node.created, 42);
    assert_eq!(node.attributes, Some(json!({"n": "new"})));
}

#[test]
fn apply_overwrite_keeps_the_old_version_out_of_the_listing() {
    // 実測の形: 旧ファイルの `d`（m:1）と、新ファイル（`f`）＋旧ファイルを新ファイルの子にした版（`f2`）。
    let mut tree = tree_of(vec![file("FILE0001", "ROOT0000", "f.bin", 2, None)]);
    let new = file("FILE0002", "ROOT0000", "f.bin", 2, None);
    let version = file("FILE0001", "FILE0002", "f.bin", 2, None);
    let packets = [
        json!({"a": "d", "n": "FILE0001", "m": 1, "v": 1}),
        json!({"a": "t", "t": {"f": [node_json(&new)], "f2": [node_json(&version)]}}),
    ];
    tree.apply_actions(&packets, None, &session());
    let listed: Vec<&str> = tree
        .children("ROOT0000")
        .iter()
        .map(|n| n.handle.as_str())
        .collect();
    assert_eq!(listed, vec!["FILE0002"], "版は親の一覧に並ばない");
    assert_eq!(
        tree.get("FILE0001").unwrap().parent.as_deref(),
        Some("FILE0002")
    );
}

#[test]
fn apply_ignores_non_tree_packets_and_keeps_sn_without_one() {
    let mut tree = tree_of(vec![folder("DIR00001", "ROOT0000", "a")]);
    let summary = tree.apply_actions(
        &[
            json!({"a": "ua", "u": ME, "ua": ["^!x"], "v": ["y"], "st": "z"}),
            json!({"a": "fa", "n": "DIR00001", "fa": "x"}),
            json!({"a": "s2", "n": "DIR00001"}),
            json!({"a": "k"}),
            json!({"x": 1}),
        ],
        None,
        &session(),
    );
    assert_eq!(summary.ignored, 5);
    assert_eq!(tree.len(), 4);
    assert_eq!(tree.sn, "sn-1", "`sn` の無い応答（追いついた）は据え置き");
}

#[test]
fn apply_same_batch_twice_is_idempotent() {
    let mut tree = tree_of(vec![folder("DIR00001", "ROOT0000", "a")]);
    let packets = [
        t_packet(&[folder("DIR00002", "DIR00001", "b")]),
        json!({"a": "u", "n": "DIR00002", "at": folder_at("DIR00002", "b2")}),
    ];
    tree.apply_actions(&packets, None, &session());
    let summary = tree.apply_actions(&packets, None, &session());
    assert_eq!(summary.added, 0);
    assert_eq!(names_under(&tree, "DIR00001"), vec!["b2"]);
    assert_eq!(tree.len(), 5);
}
