//! [`filesystem`](super) の単体テスト（mockito のモックサーバーに対して実行）。
//!
//! 重点は 4 つ:
//!
//! 1. **同名が並ぶこと**。サーバーは同名の作成・改名・移動・コピーを拒まないので、事前確認を怠ると
//!    重複が黙って増える。`p` / `m` / `a` を**送らなかったこと**をコマンドの記録で表明する。
//! 2. **自分の操作がツリーへ即時に反映される**こと。`f` の回数を `expect` で縛り、取り直しに
//!    頼って一覧に出る形になっていないことを守る。
//! 3. **送った暗号の中身**。`p` の `k`（マスター鍵で包んだ鍵）・`a`（属性）を復号して確かめる。
//! 4. **自己・自己配下への転送を API の前に弾く**こと。

use super::*;
use crate::domain::EmptyDirRemoval;
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::infrastructure::mega_filesystem::crypto::{
    aes_ctr_apply, chunk_mac, condense_macs, pack_file_key, unpack_file_key,
};
use crate::infrastructure::mega_filesystem::test_support::*;
use mockito::Matcher;
use std::collections::HashMap;

const DOCS_A: &str = "DIRA0001";
const DOCS_B: &str = "DIRB0002";
const SUB: &str = "SUBC0003";
const FILE_A: &str = "FILE0001";
const FILE_B: &str = "FILE0002";
const FILE_B2: &str = "FILE0003";
/// アップロード完了トークン（36 文字）。
const TOKEN: &str = "TOKEN_TOKEN_TOKEN_TOKEN_TOKEN_TOKEN1";
/// `respond_p` が最初の新ノードに振るハンドル。
const NEW0: &str = "NEW00000";

/// ルート直下に `docs`（同名 2 つ）と `a.txt`、`docs`(A) の中に `sub` と `b.txt`、`docs`(B) の中に
/// 別の `b.txt`。
fn tree_nodes() -> Vec<Value> {
    vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(DOCS_B, ROOT, "docs"),
        folder(SUB, DOCS_A, "sub"),
        file_with(
            FILE_A,
            ROOT,
            "a.txt",
            5,
            file_packed(FILE_A),
            Some(json!({"c": fingerprint(1_700_000_500), "lbl": 2})),
        ),
        file(FILE_B, DOCS_A, "b.txt", 3),
        file(FILE_B2, DOCS_B, "b.txt", 4),
    ]
}

/// `p` の応答。送られたノードを、新しいハンドル（`NEW0000i`）で親に付けて返す。配下の要素の
/// `p`（元の親のハンドル）は、先に作ったノードの新ハンドルへ読み替える。
fn respond_p(command: &Value) -> Option<String> {
    let nodes = command["n"].as_array()?;
    let mut new_of: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        let handle = format!("NEW{i:05}");
        new_of.insert(node["h"].as_str()?.to_string(), handle.clone());
        let parent = match node.get("p").and_then(Value::as_str) {
            Some(p) => new_of.get(p)?.clone(),
            None => command["t"].as_str()?.to_string(),
        };
        out.push(json!({
            "h": handle, "p": parent, "u": ME, "t": node["t"],
            "a": node["a"], "k": node["k"], "s": 1, "ts": 1_700_000_001i64,
        }));
    }
    Some(json!([{ "f": out }]).to_string())
}

/// `p`（ノード作成）と `u`（アップロード URL）に答える標準の応答。
fn standard(command: &Value, url: &str) -> Option<String> {
    match command["a"].as_str()? {
        "p" => respond_p(command),
        "u" => Some(format!(r#"[{{"p":"{url}/ul"}}]"#)),
        _ => None,
    }
}

fn mega() -> Mega {
    Mega::new(&tree_nodes(), standard)
}

fn fs_of(mega: &Mega) -> MegaFileSystem {
    MegaFileSystem::new(mega.client(), "me@example.com".to_string())
}

fn list(fs: &MegaFileSystem, path: &str) -> Vec<FileItem> {
    let mut sink = VecSink::default();
    fs.list_directory(Path::new(path), &mut sink, None).unwrap();
    sink.items
}

fn names(items: &[FileItem]) -> Vec<String> {
    items.iter().map(|i| i.name.clone()).collect()
}

/// 常に指定の選択を返す競合 UI。
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

fn copy_with(
    fs: &MegaFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
    dest_names: Option<&[Option<String>]>,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().copy_items_partial(
        &[PathBuf::from(src)],
        None,
        dest_names,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
        false,
    )
}

fn move_with(
    fs: &MegaFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
    dest_names: Option<&[Option<String>]>,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from(src)],
        None,
        dest_names,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
    )
}

fn writable(fs: &MegaFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().unwrap()
}

// ─── 一覧・照会 ──────────────────────────────────────────────────────

/// 名前を復号して並べ、同名の 2 つのフォルダーを別ハンドル（別の境界パス）の別行で出す。更新日時は
/// 属性 `c` があればそれ、無ければ作成時刻。
#[test]
fn list_directory_decrypts_names_and_keeps_duplicates() {
    let m = mega();
    let fs = fs_of(&m);
    let items = list(&fs, "/");
    assert_eq!(names(&items), ["docs", "docs", "a.txt"]);
    let paths: Vec<_> = items
        .iter()
        .map(|i| i.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["/DIRA0001", "/DIRB0002", "/FILE0001"]);
    assert!(items[0].is_dir() && items[1].is_dir() && !items[2].is_dir());
    assert_eq!(items[2].size, 5);
    assert_eq!(
        items[2].last_modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_500))
    );
    assert_eq!(
        items[0].last_modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );

    // 配下の行のパスは、親の境界パスにハンドルを連ねたもの（名前で組まない）。
    let sub = list(&fs, "/DIRA0001");
    assert_eq!(names(&sub), ["sub", "b.txt"]);
    assert_eq!(sub[0].path, PathBuf::from("/DIRA0001/SUBC0003"));
    assert_eq!(sub[1].path, PathBuf::from("/DIRA0001/FILE0002"));
    // Windows の `\` 区切りで渡されても同じ。
    assert_eq!(names(&list(&fs, r"\DIRA0001")), ["sub", "b.txt"]);

    // ファイルは一覧にできない。
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/FILE0001"), &mut sink, None),
        Err(AppError::InvalidPath(_))
    ));
}

#[test]
fn get_item_and_try_exists() {
    let m = mega();
    let fs = fs_of(&m);
    let item = fs.get_item(Path::new("/DIRA0001/FILE0002")).unwrap();
    assert_eq!(item.name, "b.txt");
    assert_eq!(item.size, 3);
    assert_eq!(item.path, PathBuf::from("/DIRA0001/FILE0002"));
    assert_eq!(fs.get_item(Path::new("/")).unwrap().name, "me@example.com");
    assert_eq!(
        fs.get_display_name(Path::new("/DIRA0001/FILE0002")),
        Some("b.txt".to_string())
    );

    assert!(fs.try_exists(Path::new("/FILE0001")).unwrap());
    assert!(fs.exists(Path::new("/FILE0001")));
    // 無いハンドル・親子がずれた連鎖は PathNotFound ＝ `Ok(false)`。
    assert!(!fs.try_exists(Path::new("/ZZZZZZZZ")).unwrap());
    assert!(!fs.try_exists(Path::new("/DIRB0002/FILE0002")).unwrap());
    // ジョブ層が新規ファイルの宛先を `親の連鎖/名前` で合成して尋ねても、エラーにせず「無い」。
    assert!(!fs.try_exists(Path::new("/DIRA0001/new.txt")).unwrap());
    assert!(matches!(
        fs.get_item(Path::new("/ZZZZZZZZ")),
        Err(AppError::PathNotFound(_))
    ));
}

/// 通信に失敗したら `Err` のまま上げる。「確認できなかった」を「存在しない」に潰すと、消滅判定や
/// 無確認の上書きの根拠になる（#2139）。
#[test]
fn try_exists_surfaces_communication_failure() {
    let mut server = mockito::Server::new();
    let _cs = server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .with_status(500)
        .create();
    let fs = MegaFileSystem::new(client_for(&server), "me@example.com".to_string());
    assert!(fs.try_exists(Path::new("/FILE0001")).is_err());
    assert!(
        !fs.exists(Path::new("/FILE0001")),
        "`exists` は互換形で false に畳む"
    );
}

// ─── 差分（sc）での追いつき（#2757） ───────────────────────────────────

/// `sc` の応答（パケットと、適用後の `sn`）。
fn sc_batch(packets: Value, sn: &str) -> String {
    json!({"a": packets, "sn": sn}).to_string()
}

/// 間隔内（既定 10 秒）は通信しない: 2 回の一覧と照会で `f` は 1 回だけ、`sc` は 0 回。
#[test]
fn tree_is_fetched_once_and_not_polled_within_the_interval() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    list(&fs, "/DIRA0001");
    assert!(fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
    assert!(m.sc_queries().is_empty());
}

/// 間隔を過ぎたら `f` を取り直さずに `sc` で追いつき、他のクライアントの変更（作成・改名・削除）が
/// 見える。次の `sc` は進んだ `sn` から引く。
#[test]
fn stale_tree_catches_up_with_sc_without_refetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc(sc_batch(
        json!([
            {"a": "t", "t": {"f": [folder("ELSE0001", ROOT, "elsewhere")]}},
            {"a": "d", "n": FILE_A},
        ]),
        "sn-2",
    ));
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "elsewhere"]);
    list(&fs, "/");
    m.assert_fetches();
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
}

/// `sn` が古すぎる（`-6`）なら `f` で取り直す。
#[test]
fn sc_etoomany_falls_back_to_full_fetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(2), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-6");
    list(&fs, "/");
    m.assert_fetches();
}

/// `sc` の失敗は、最後に追いついてから TTL 以内なら手元のツリーで進み（`f` を送らない）、TTL を
/// 過ぎていれば `f` で取り直す。
#[test]
fn sc_failure_keeps_the_tree_within_ttl_then_refetches() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-1");
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "a.txt"]);
    m.assert_fetches();

    let m = Mega::with_fetch_count(&tree_nodes(), Some(2), standard);
    let fs = fs_of(&m)
        .with_poll_interval(Duration::ZERO)
        .with_tree_ttl(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-1");
    list(&fs, "/");
    m.assert_fetches();
}

/// `sc` が `-15`（セッション失効）なら `Unauthorized` で、接続ホルダーが再ログインへ案内できるよう
/// 印を付ける。
#[test]
fn sc_esid_marks_the_session_expired() {
    let m = mega();
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::Unauthorized)
    ));
    assert!(fs.is_session_expired());
}

/// #2885: 旧セッションで送った `sc` が、再ログインでセッションを切り替えた後に `-15` で返っても、
/// 切り替え後の FS を失効扱いにしない——印が付くと、接続ホルダーが次の解決で有効な FS を外して
/// retire し、タブや実行中のジョブが操作できなくなる。
#[test]
fn sc_esid_for_the_session_replaced_while_waiting_does_not_mark_the_new_one() {
    let m = mega();
    let fs = Arc::new(fs_of(&m).with_poll_interval(Duration::ZERO));
    list(&fs, "/");
    let switching = fs.clone();
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        let mut renewed = session();
        renewed.sid = crate::infrastructure::mega_filesystem::crypto::b64_encode(&[0x5Au8; 43]);
        switching.adopt_session(renewed);
    }));
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::Unauthorized)
    ));
    assert!(
        !fs.is_session_expired(),
        "旧セッションの失効が、切り替えた後のセッションへ写った"
    );
    // 切り替えた後の失効は、これまでどおり印を付ける。
    m.sc.lock().unwrap().before_respond = None;
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(fs.list_directory(Path::new("/"), &mut sink, None).is_err());
    assert!(fs.is_session_expired());
}

/// `sc` の応答を待つ間に自分の操作がツリーへ書き込まれたら、続けてもう 1 回引く。待っていた応答は
/// 操作より前の状態（ここでは他クライアントの古い移動が `docs`(B) をルートへ戻す）なので、そのまま
/// 返すと操作が巻き戻って見える。操作のエコーが載る次の応答まで取り込む。
#[test]
fn own_change_during_poll_is_not_lost() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    // 応答待ちの間に、こちらが `docs`(B) を `docs`(A) の中へ移した（`m` の成功後の反映）。
    let (tree, client, generation) = (fs.tree.clone(), fs.client.clone(), fs.generation.clone());
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        update_tree(&tree, &client, &generation, |tree, _| {
            tree.apply_move(DOCS_B, DOCS_A);
        });
    }));
    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": DOCS_B, "m": 1},
            {"a": "t", "t": {"f": [folder(DOCS_B, ROOT, "docs")]}},
        ]),
        "sn-2",
    ));
    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": DOCS_B, "m": 1},
            {"a": "t", "t": {"f": [folder(DOCS_B, DOCS_A, "docs")]}},
        ]),
        "sn-3",
    ));
    let items = list(&fs, "/DIRA0001");
    assert!(
        items
            .iter()
            .any(|i| i.path == Path::new("/DIRA0001/DIRB0002")),
        "自分の移動が残る: {:?}",
        names(&items)
    );
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// 応答を待つ間に `f` の取り直しでツリーが差し替わっていたら、古い差分は捨てる。
#[test]
fn sc_batch_for_a_replaced_tree_is_discarded() {
    let m = Mega::with_fetch_count(&tree_nodes(), None, standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    let tree = fs.tree.clone();
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        lock(&tree).as_mut().unwrap().sn = "sn-new".to_string();
    }));
    m.push_sc(sc_batch(json!([{"a": "d", "n": FILE_A}]), "sn-2"));
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "a.txt"]);
    assert_eq!(lock(&fs.tree).as_ref().unwrap().sn, "sn-new");
}

#[test]
fn retire_blocks_further_operations() {
    let m = mega();
    let fs = fs_of(&m);
    list(&fs, "/");
    fs.retire();
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/"), "x", None),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(m.sent("p").is_empty());
}

#[test]
fn declared_capabilities() {
    let m = mega();
    let fs = fs_of(&m);
    let w = writable(&fs);
    assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    assert!(fs.list_drives().unwrap().is_empty());
    assert!(!w.requires_create_before_write());
    assert!(w.supports_native_transfer());
    assert!(w.supports_permanent_delete());
    assert!(w.supports_trash_restore());
    assert!(matches!(
        w.update_timestamps(Path::new("/FILE0001"), None, None, None, None),
        Err(AppError::Io(_))
    ));
    assert!(w.set_attributes(Path::new("/FILE0001"), 0).is_err());
}

// ─── 作成 ────────────────────────────────────────────────────────────

/// 同名があれば `p` を送らず `AlreadyExists`（サーバーは拒まないので、送ると重複する）。
#[test]
fn create_dir_rejects_existing_name_without_calling_p() {
    let m = mega();
    let fs = fs_of(&m);
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/"), "docs", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/DIRA0001"), "sub", None),
        Err(AppError::AlreadyExists(_))
    ));
    // ファイルの下には作れない。
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/FILE0001"), "x", None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(m.sent("p").is_empty(), "p は 1 回も送られない");
}

/// 作ったフォルダーは取り直しを待たずに一覧へ出る。`p` の中身は乱数の鍵で暗号化した属性 `{"n": 名前}`
/// と、マスター鍵で包んだ鍵。
#[test]
fn create_dir_shows_in_listing_without_refetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let created = writable(&fs)
        .create_dir(Path::new("/DIRA0001"), "fresh", None)
        .unwrap();
    assert_eq!(created, PathBuf::from(format!("/DIRA0001/{NEW0}")));

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    let node = &puts[0]["n"][0];
    assert_eq!(node["t"], 1);
    let key: [u8; 16] = unwrap_key(node["k"].as_str().unwrap()).try_into().unwrap();
    assert_eq!(decrypt_at(node["a"].as_str().unwrap(), &key)["n"], "fresh");

    assert_eq!(names(&list(&fs, "/DIRA0001")), ["sub", "b.txt", "fresh"]);
    assert!(fs.get_item(&created).unwrap().is_dir());
    m.assert_fetches();
}

#[test]
fn create_file_makes_an_empty_node_and_rejects_existing_name() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = m
        .server
        .mock("POST", "/ul/0")
        .match_body(Matcher::Exact(String::new()))
        .with_body(TOKEN)
        .expect(1)
        .create();
    let fs = fs_of(&m);

    let created = writable(&fs)
        .create_file(Path::new("/DIRA0001"), "empty.txt", None)
        .unwrap();
    assert_eq!(created, PathBuf::from(format!("/DIRA0001/{NEW0}")));
    chunk.assert();
    let uploads = m.sent("u");
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0]["s"], 0);
    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert!(
        puts[0]["n"][0].get("ov").is_none(),
        "新規作成は ov を使わない"
    );
    assert_eq!(puts[0]["n"][0]["h"], TOKEN);

    assert!(names(&list(&fs, "/DIRA0001")).contains(&"empty.txt".to_string()));
    // 同名は作らない（u も p も増えない）。
    assert!(matches!(
        writable(&fs).create_file(Path::new("/DIRA0001"), "b.txt", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert_eq!(m.sent("u").len(), 1);
    assert_eq!(m.sent("p").len(), 1);
    m.assert_fetches();
}

// ─── 改名 ────────────────────────────────────────────────────────────

#[test]
fn rename_rejects_sibling_name() {
    let m = mega();
    let fs = fs_of(&m);
    // ルート直下の兄弟 `docs` と同名にはできない。
    assert!(matches!(
        writable(&fs).rename(Path::new("/FILE0001"), "docs", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        writable(&fs).rename(Path::new("/DIRA0001/FILE0002"), "sub", None),
        Err(AppError::AlreadyExists(_))
    ));
    // 現名と同じ名前は何もしない。
    writable(&fs)
        .rename(Path::new("/DIRA0001/FILE0002"), "b.txt", None)
        .unwrap();
    // 別の親（DIRB0002）にある `b.txt` は兄弟ではない。
    writable(&fs)
        .rename(Path::new("/DIRA0001/FILE0002"), "c.txt", None)
        .unwrap();
    assert_eq!(m.sent("a").len(), 1, "送ったのは最後の 1 回だけ");
    // ごみ箱・ルートは改名できない。
    assert!(writable(&fs).rename(Path::new("/"), "x", None).is_err());
}

/// 改名は属性の JSON を保ち、`n` だけを差し替える。ハンドルは変わらず、ツリーにも即時に反映される。
/// 大小だけの改名は別名として通る。
#[test]
fn rename_keeps_other_attributes() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    writable(&fs)
        .rename(Path::new("/FILE0001"), "A.txt", None)
        .unwrap();
    let sent = m.sent("a");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["n"], FILE_A);
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let attributes = decrypt_at(sent[0]["at"].as_str().unwrap(), &key);
    assert_eq!(attributes["n"], "A.txt");
    assert_eq!(attributes["c"], fingerprint(1_700_000_500), "c は残る");
    assert_eq!(attributes["lbl"], 2, "未知の属性も残る");

    // 同じパスのまま、新しい名前で引ける。
    assert_eq!(fs.get_item(Path::new("/FILE0001")).unwrap().name, "A.txt");
    m.assert_fetches();
}

// ─── 削除 ────────────────────────────────────────────────────────────

/// 通常の削除はごみ箱ハンドルへの `m`。一覧から消え、復元の鍵（正規の連鎖）を返す。`d` は送らない。
#[test]
fn delete_moves_to_rubbish() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    let trashed = writable(&fs)
        .delete_items(&[PathBuf::from("/FILE0001")], None, None, None, None)
        .unwrap();
    assert_eq!(trashed, [trashed_item("/FILE0001")]);
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0]["n"], FILE_A);
    assert_eq!(moves[0]["t"], RUBBISH);
    assert!(m.sent("d").is_empty());
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs"]);
    assert!(!fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// `remove_empty_dir`（#2029）は持たない（#2785）。空のフォルダーにも `Unsupported` を返し、`d` も
/// `m` も送らない——どちらも配下ごと動くので、これを使って実装すると中身のあるフォルダーまで消える。
#[test]
fn remove_empty_dir_is_unsupported_and_sends_nothing() {
    let m = mega();
    let fs = fs_of(&m);
    let empty = Path::new("/DIRA0001/SUBC0003");
    assert!(list(&fs, "/DIRA0001/SUBC0003").is_empty());

    assert_eq!(
        writable(&fs).remove_empty_dir(empty).unwrap(),
        EmptyDirRemoval::Unsupported
    );
    assert!(m.sent("d").is_empty());
    assert!(m.sent("m").is_empty());
    assert!(fs.exists(empty));
}

#[test]
fn delete_partial_reports_what_was_deleted_before_a_failure() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = writable(&fs).delete_items_partial(
        &[PathBuf::from("/FILE0001"), PathBuf::from("/ZZZZZZZZ")],
        None,
        None,
        None,
        None,
    );
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.deleted, [PathBuf::from("/FILE0001")]);
    // 鍵も移せた分だけ（失敗した項目の鍵が混ざると、Undo が在りもしない項目を戻しに行く）。
    assert_eq!(outcome.trashed, [trashed_item("/FILE0001")]);
}

/// 鍵は入力のパスでなく正規の連鎖（#2756）。最後の区間が名前でも、鍵の末尾はハンドルで、手前が元の親。
/// 入力を写すと、復元時に元の親とノードを取り出せない。
#[test]
fn delete_returns_canonical_key_for_a_name_path() {
    let m = mega();
    let fs = fs_of(&m);
    let trashed = writable(&fs)
        .delete_items(&[PathBuf::from("/DIRA0001/b.txt")], None, None, None, None)
        .unwrap();
    assert_eq!(
        trashed,
        [TrashedItem {
            src: PathBuf::from("/DIRA0001/b.txt"),
            trash: PathBuf::from("/DIRA0001/FILE0002"),
        }]
    );
    assert_eq!(m.sent("m")[0]["n"], FILE_B);
}

#[test]
fn delete_permanently_sends_d() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    writable(&fs)
        .delete_items_permanently(&[PathBuf::from("/DIRA0001")], None, None, None, None)
        .unwrap();
    let deletes = m.sent("d");
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0]["n"], DOCS_A);
    assert!(m.sent("m").is_empty(), "ごみ箱へは移さない");
    assert_eq!(names(&list(&fs, "/")), ["docs", "a.txt"]);
    // 配下も一緒にツリーから消える。
    assert!(!fs.exists(Path::new("/DIRA0001/FILE0002")));

    // 部分版も恒久削除（ごみ箱送りに化けない）。
    let (outcome, result) = writable(&fs).delete_items_permanently_partial(
        &[PathBuf::from("/FILE0001")],
        None,
        None,
        None,
        None,
    );
    result.unwrap();
    assert_eq!(outcome.deleted, [PathBuf::from("/FILE0001")]);
    assert!(outcome.trashed.is_empty(), "恒久削除は鍵を返さない");
    assert_eq!(m.sent("d").len(), 2);
    assert!(m.sent("m").is_empty());
    m.assert_fetches();
}

// ─── ごみ箱からの復元（#2756） ─────────────────────────────────────────
//
// `f` のモックは固定の応答なので、「削除→復元」を 1 本のモックでは書けない（復元はツリーを取り直す
// ので、削除前の配置に戻ってしまう）。最初からごみ箱に居るツリーを返し、削除が返すはずの鍵を直に渡す。

/// `docs`(A) の中に `sub`、ごみ箱に `a.txt`（元はルート直下）と `b.txt`（元は `docs`(A)）。
fn rubbish_nodes() -> Vec<Value> {
    vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(SUB, DOCS_A, "sub"),
        file(FILE_A, RUBBISH, "a.txt", 5),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ]
}

fn trashed_item(key: &str) -> TrashedItem {
    TrashedItem {
        src: PathBuf::from(key),
        trash: PathBuf::from(key),
    }
}

fn restore(
    fs: &MegaFileSystem,
    keys: &[&str],
    cancel: Option<&AtomicBool>,
) -> (TrashRestoreOutcome, Result<(), AppError>) {
    let items: Vec<TrashedItem> = keys.iter().map(|k| trashed_item(k)).collect();
    writable(fs).restore_trashed(&items, None, None, cancel)
}

/// 鍵の手前（無ければルート）へ `m` で戻し、ツリーにも反映する（取り直さずに一覧に出る）。
#[test]
fn restore_moves_back_to_original_parent() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001", "/DIRA0001/FILE0002"], None);
    result.unwrap();
    assert_eq!(
        outcome.restored,
        [
            PathBuf::from("/FILE0001"),
            PathBuf::from("/DIRA0001/FILE0002")
        ]
    );
    assert!(outcome.gone.is_empty());
    let moves = m.sent("m");
    assert_eq!(moves.len(), 2);
    assert_eq!(
        (&moves[0]["n"], &moves[0]["t"]),
        (&json!(FILE_A), &json!(ROOT))
    );
    assert_eq!(
        (&moves[1]["n"], &moves[1]["t"]),
        (&json!(FILE_B), &json!(DOCS_A))
    );
    assert_eq!(names(&list(&fs, "/")), ["docs", "a.txt"]);
    assert_eq!(names(&list(&fs, "/DIRA0001")), ["sub", "b.txt"]);
    m.assert_fetches();
}

/// 復元は間隔内でも `sc` で追いついてから確かめる。手元の古いツリーでは、他のクライアントが元の
/// 場所に作った同名を見落とす（サーバーは拒まないので並ぶ）。`f` は取り直さない。
#[test]
fn restore_catches_up_before_checking() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    m.push_sc(sc_batch(
        json!([{"a": "t", "t": {"f": [file(FILE_B2, ROOT, "a.txt", 9)]}}]),
        "sn-2",
    ));
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
    // 厳格な確認は `w`（追いついた印）を受け取るまで引く。
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// 通常のアクセスは `ir: 1` の続きを引き切り、`ir` の無い応答で出し切ったとみなす（`w` を待たない）。
#[test]
fn sc_continues_while_incomplete() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc(
        json!({"a": [{"a": "t", "t": {"f": [folder("ELSE0001", ROOT, "first")]}}], "ir": 1, "sn": "sn-2"})
            .to_string(),
    );
    m.push_sc(sc_batch(
        json!([{"a": "t", "t": {"f": [folder("ELSE0002", ROOT, "second")]}}]),
        "sn-3",
    ));
    assert_eq!(
        names(&list(&fs, "/")),
        ["docs", "docs", "a.txt", "first", "second"]
    );
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// 上限まで引いても出し切れないとき、通常のアクセスは適用した分で進み（`f` を送らない）、厳格な
/// 確認（復元の直前）は `f` で取り直す。
#[test]
fn unsettled_sc_falls_back_to_full_fetch_only_when_strict() {
    let endless = |m: &Mega| {
        for i in 0..MAX_SC_ROUNDS {
            m.push_sc(json!({"a": [], "ir": 1, "sn": format!("sn-x{i}")}).to_string());
        }
    };
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    endless(&m);
    list(&fs, "/");
    assert_eq!(m.sc_queries().len(), MAX_SC_ROUNDS as usize);
    m.assert_fetches();

    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(2), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    endless(&m);
    restore(&fs, &["/FILE0001"], None).1.unwrap();
    m.assert_fetches();
}

/// 復元の前の追いつきで `sc` が失敗したら、TTL 内でも `f` で取り直す（手元のツリーで確かめない）。
#[test]
fn restore_refetches_when_sc_fails() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(2), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    m.push_sc("-1");
    restore(&fs, &["/FILE0001"], None).1.unwrap();
    m.assert_fetches();
}

/// 元の親に同名の別ノードがあれば `m` を送らず `AlreadyExists`。記録は残す（gone にしない）。
#[test]
fn restore_refuses_name_conflict() {
    let mut nodes = rubbish_nodes();
    nodes.push(file(FILE_B2, ROOT, "a.txt", 9));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// 元の親がまだごみ箱に居る間は戻さず、記録も残す（親を戻した後の `Z` で戻せる）。
#[test]
fn restore_waits_for_trashed_parent() {
    let nodes = vec![
        folder(DOCS_A, RUBBISH, "docs"),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// もう戻せないもの（ノードがごみ箱からも消えた・元の親が消えた・ごみ箱の外の別の場所に在る）は
/// `gone`。記録から外さないと、同じ記録が Undo の先頭に居座って古い履歴へ届かない。
#[test]
fn restore_reports_unrestorable_as_gone() {
    let nodes = vec![
        folder(SUB, ROOT, "sub"),
        folder(DOCS_B, VAULT, "docs"),
        file(FILE_A, RUBBISH, "a.txt", 5),
        file(FILE_B, SUB, "b.txt", 3),
        file(FILE_B2, RUBBISH, "b.txt", 4),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let keys = [
        "/ZZZZZZZZ",          // ノードが無い
        "/DIRA0001/FILE0001", // 元の親（DIRA0001）が無い
        "/DIRA0001/FILE0002", // ごみ箱の外の別の場所（sub）に在る
        "/DIRB0002/FILE0003", // 元の親がごみ箱でなく Vault へ移された（待っても戻らない）
    ];
    let (outcome, result) = restore(&fs, &keys, None);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert!(outcome.restored.is_empty());
    assert_eq!(
        outcome.gone,
        keys.iter().map(PathBuf::from).collect::<Vec<_>>()
    );
    assert!(m.sent("m").is_empty());
}

/// ノードがごみ箱の直下でなく、ごみ箱内のフォルダーの配下に在っても（Web 版で動かされた等）元の親へ戻す。
#[test]
fn restore_from_a_folder_inside_the_rubbish_bin() {
    let nodes = vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(DOCS_B, RUBBISH, "other"),
        file(FILE_B, DOCS_B, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    result.unwrap();
    assert_eq!(outcome.restored, [PathBuf::from("/DIRA0001/FILE0002")]);
    let moves = m.sent("m");
    assert_eq!(
        (&moves[0]["n"], &moves[0]["t"]),
        (&json!(FILE_B), &json!(DOCS_A))
    );
}

/// 親ごとごみ箱に居る子（親の直下に在る）は「既に戻っている」ではなく親待ち。判定の順（ごみ箱の配下かを
/// 先に見る）が入れ替わると、戻っていないものを成功と報告して記録を Redo へ移してしまう。
#[test]
fn restore_child_still_under_its_trashed_parent_waits() {
    let nodes = vec![
        folder(DOCS_A, RUBBISH, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// 外で元の親へ戻された後、親ごと Vault へ移されていたら成功と報告しない（一覧にも出ず `Y` も解けない）。
#[test]
fn restore_back_under_a_parent_moved_out_of_cloud_drive_is_gone() {
    let nodes = vec![
        folder(DOCS_A, VAULT, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "{result:?}"
    );
    assert_eq!(outcome.gone, [PathBuf::from("/DIRA0001/FILE0002")]);
    assert!(outcome.restored.is_empty());
}

/// 元の親（の祖先）が Cloud Drive の中で別の階層へ移されていたら戻さず、記録を残す（PR#2770 レビュー P2）。
/// `m` は親のハンドル宛てなので戻せはするが、履歴は鍵の旧い連鎖しか持たず、続く `Y` が解けない。
#[test]
fn restore_refuses_when_the_original_parent_has_moved() {
    let nodes = vec![
        folder(DOCS_B, ROOT, "other"),
        folder(DOCS_A, DOCS_B, "docs"),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// 外で戻された後に親ごと別の階層へ移されていたら、成功と報告しない（`Y` が鍵の元パスを解けない）。
#[test]
fn restore_back_under_a_moved_parent_is_gone() {
    let nodes = vec![
        folder(DOCS_B, ROOT, "other"),
        folder(DOCS_A, DOCS_B, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "{result:?}"
    );
    assert_eq!(outcome.gone, [PathBuf::from("/DIRA0001/FILE0002")]);
    assert!(m.sent("m").is_empty());
}

/// 鍵の形が壊れている（ハンドルでない区間・空）なら `InvalidPath` で、`gone` にはしない（「もう
/// 戻せない」と確定できたわけではない）。
#[test]
fn restore_rejects_malformed_key_without_gone() {
    let m = Mega::new(&rubbish_nodes(), standard);
    let fs = fs_of(&m);
    for key in ["/", "/not a handle"] {
        let (outcome, result) = restore(&fs, &[key], None);
        assert!(
            matches!(result, Err(AppError::InvalidPath(_))),
            "{key}: {result:?}"
        );
        assert_eq!(outcome, TrashRestoreOutcome::default());
    }
    assert!(m.sent("m").is_empty());
}

/// 既に元の親の直下に在る（外で戻された）なら成功扱いで、`m` は送らない。
#[test]
fn restore_treats_already_back_as_success() {
    let m = Mega::new(&tree_nodes(), standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    result.unwrap();
    assert_eq!(outcome.restored, [PathBuf::from("/FILE0001")]);
    assert!(m.sent("m").is_empty());
}

/// 失敗しても残りを続けて最初の失敗を返す。キャンセルなら以降を処理しない。
#[test]
fn restore_continues_past_failure_and_stops_on_cancel() {
    let mut nodes = rubbish_nodes();
    nodes.push(file(FILE_B2, ROOT, "a.txt", 9));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001", "/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(_))));
    assert_eq!(outcome.restored, [PathBuf::from("/DIRA0001/FILE0002")]);

    let m = Mega::new(&rubbish_nodes(), standard);
    let fs = fs_of(&m);
    let cancel = AtomicBool::new(true);
    let (outcome, result) = restore(&fs, &["/FILE0001"], Some(&cancel));
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

// ─── 移動 ────────────────────────────────────────────────────────────

/// 自分自身・自分の配下への移動は、API を送る前に弾く。
#[test]
fn move_into_own_descendant_is_rejected_before_api() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, into_descendant) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001",
        "/DIRA0001/SUBC0003",
        None,
    );
    assert!(matches!(into_descendant, Err(AppError::InvalidPath(_))));
    let (_, into_itself) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001",
        "/DIRA0001",
        None,
    );
    assert!(matches!(into_itself, Err(AppError::InvalidPath(_))));
    // 同じ親の中へ同じ名前で動かす（自分自身への上書き）も弾く。
    let (_, onto_itself) = move_with(&fs, OverwriteChoice::Overwrite, "/FILE0001", "/", None);
    assert!(matches!(onto_itself, Err(AppError::InvalidPath(_))));
    assert!(m.sent("m").is_empty() && m.sent("a").is_empty());
}

/// 宛先に同名があれば競合 UI に委ね、Cancel なら API を送らない。Skip は何もせず成功（送った項目に
/// 載らない）。
#[test]
fn move_rejects_existing_name_at_destination() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, cancelled) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    assert!(matches!(cancelled, Err(AppError::OperationCancelled)));
    assert!(m.sent("m").is_empty());

    let (outcome, skipped) = move_with(
        &fs,
        OverwriteChoice::Skip,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    skipped.unwrap();
    assert!(m.sent("m").is_empty());
    assert!(fs.exists(Path::new("/DIRA0001/FILE0002")));
    assert!(outcome.dests.is_empty());
}

/// 上書きは「先に着地させ、そのあと古い宛先をごみ箱へ移す」順。フォルダーが絡めば未対応。
#[test]
fn move_overwrite_lands_first_then_trashes_the_old_destination() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    let moves = m.sent("m");
    assert_eq!(moves.len(), 2);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_B), Some(DOCS_B))
    );
    assert_eq!(
        (moves[1]["n"].as_str(), moves[1]["t"].as_str()),
        (Some(FILE_B2), Some(RUBBISH))
    );
    let after = list(&fs, "/DIRB0002");
    assert_eq!(names(&after), ["b.txt"]);
    assert_eq!(after[0].path, PathBuf::from("/DIRB0002/FILE0002"));
}

/// 「両方残す」は空き名を選ぶ。`m` のあとに `a` で名前を付ける。
#[test]
fn move_keep_both_picks_a_free_name() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(m.sent("m").len(), 1);
    let renames = m.sent("a");
    assert_eq!(renames.len(), 1);
    let key = unpack_file_key(&file_packed(FILE_B)).aes_key;
    let name = decrypt_at(renames[0]["at"].as_str().unwrap(), &key)["n"].clone();
    assert_eq!(name, "b~1.txt");
    assert_eq!(names(&list(&fs, "/DIRB0002")), ["b.txt", "b~1.txt"]);
}

#[test]
fn move_updates_tree() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let (_, result) = move_with(&fs, OverwriteChoice::Cancel, "/FILE0001", "/DIRA0001", None);
    result.unwrap();
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_A), Some(DOCS_A))
    );
    assert!(m.sent("a").is_empty(), "名前が同じなら属性は送らない");
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs"]);
    assert!(names(&list(&fs, "/DIRA0001")).contains(&"a.txt".to_string()));
    assert!(fs.exists(Path::new("/DIRA0001/FILE0001")));
    assert!(!fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// 宛先で名乗る名前（集中移動）が違えば、移動のあとに改名する。同じ親の中なら `m` は送らず改名だけ。
#[test]
fn move_with_a_different_destination_name_renames() {
    let m = mega();
    let fs = fs_of(&m);
    let dest_names = [Some("moved.txt".to_string())];
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRA0001",
        Some(&dest_names),
    );
    result.unwrap();
    assert_eq!(m.sent("m").len(), 1);
    assert_eq!(m.sent("a").len(), 1);
    assert_eq!(
        fs.get_item(Path::new("/DIRA0001/FILE0001")).unwrap().name,
        "moved.txt"
    );

    let (_, same_parent) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRA0001",
        Some(&[Some("z.txt".to_string())]),
    );
    same_parent.unwrap();
    assert_eq!(m.sent("m").len(), 1, "同じ親なら m は増えない");
    assert_eq!(m.sent("a").len(), 2);
}

/// 移動は実宛先を `/<宛先の連鎖>/<元のハンドル>` で返す（#2755）。`m` はハンドルを変えないので、
/// タグの追従はこの連鎖で宛先キーを組む。空を返すと宛先キーが決まらず、タグが旧キーに残る。
#[test]
fn move_reports_the_landing_as_the_destination_chain_with_the_same_handle() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/SUBC0003",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(
        outcome.dests,
        vec![TransferDest {
            src: PathBuf::from("/DIRA0001/SUBC0003"),
            dest: PathBuf::from("/DIRB0002/SUBC0003"),
            overwrote: false,
        }]
    );
    // 報告した実宛先がそのまま引ける（合成した名前のパスではない）。
    assert_eq!(
        fs.get_item(Path::new("/DIRB0002/SUBC0003")).unwrap().name,
        "sub"
    );
}

/// 宛先の最後の区間が**名前で**解けた場合も、実宛先はツリー上のハンドルの連鎖で返す。8 文字の
/// 名前（`Document`）はハンドルと形が同じなので、呼び出し側の綴りを写すと実在しない連鎖
/// （`/DIRB0002/Document/FILE0001`）をタグの追従が本物と取り違える。
#[test]
fn move_reports_the_tree_chain_even_if_the_destination_was_named() {
    let mut nodes = tree_nodes();
    nodes.push(folder("DOCU0004", DOCS_B, "Document"));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRB0002/Document",
        None,
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(
        outcome.dests[0].dest,
        PathBuf::from("/DIRB0002/DOCU0004/FILE0001")
    );
}

/// 非 partial 版（`move_items`）も同じ実宛先を返す。片方だけ空だと、呼ぶ経路で追従が割れる。
#[test]
fn move_items_returns_the_same_landing_as_the_partial_version() {
    let m = mega();
    let fs = fs_of(&m);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let dests = writable(&fs)
        .move_items(
            &[PathBuf::from("/FILE0001")],
            None,
            None,
            Path::new("/DIRA0001"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        dests,
        vec![TransferDest {
            src: PathBuf::from("/FILE0001"),
            dest: PathBuf::from("/DIRA0001/FILE0001"),
            overwrote: false,
        }]
    );
}

/// 上書きした移動は `overwrote` を立てる（ジョブ層が上書きとして扱い、記録を可逆にしない）。
#[test]
fn move_overwrite_reports_overwrote() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(outcome.dests[0].dest, PathBuf::from("/DIRB0002/FILE0002"));
    assert!(outcome.dests[0].overwrote);
}

/// 同じ親の中の移動（改名だけ）は連鎖が変わらない。実宛先は出所と同じパスになる。
#[test]
fn move_into_the_same_parent_reports_an_unchanged_chain() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRA0001",
        Some(&[Some("z.txt".to_string())]),
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(outcome.dests[0].dest, PathBuf::from("/DIRA0001/FILE0002"));
}

/// 着地のあとの改名が失敗しても、着地した項目は実績に載る。項目はもう宛先に在り、落とすと
/// タグが移動前のキーに取り残される。
#[test]
fn move_reports_the_landing_even_if_the_rename_after_it_fails() {
    let m = Mega::new(&tree_nodes(), |command, url| {
        match command["a"].as_str()? {
            // EACCESS。再試行の対象にならない失敗。
            "a" => Some("[-11]".to_string()),
            _ => standard(command, url),
        }
    });
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRA0001",
        Some(&[Some("moved.txt".to_string())]),
    );
    assert!(result.is_err(), "改名の失敗は報せる");
    assert_eq!(m.sent("m").len(), 1);
    assert_eq!(
        outcome.dests,
        vec![TransferDest {
            src: PathBuf::from("/FILE0001"),
            dest: PathBuf::from("/DIRA0001/FILE0001"),
            overwrote: false,
        }]
    );
}

// ─── コピー ──────────────────────────────────────────────────────────

/// ファイルのサーバー側コピーは、**同じノード鍵**をマスター鍵で包み直し、属性を同じ鍵で暗号化し直す。
#[test]
fn copy_file_server_side_rewraps_key() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let (outcome, result) = copy_with(&fs, OverwriteChoice::Cancel, "/FILE0001", "/DIRA0001", None);
    result.unwrap();
    assert_eq!(
        outcome.server_copied,
        Some(vec![PathBuf::from("/FILE0001")])
    );

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    let nodes = puts[0]["n"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["h"], FILE_A);
    assert_eq!(nodes[0]["t"], 0);
    assert!(nodes[0].get("p").is_none(), "トップに p は付けない");
    let wrapped = unwrap_key(nodes[0]["k"].as_str().unwrap());
    assert_eq!(
        wrapped,
        file_packed(FILE_A).to_vec(),
        "元のノード鍵 32 バイトのまま"
    );
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let attributes = decrypt_at(nodes[0]["a"].as_str().unwrap(), &key);
    assert_eq!(attributes["n"], "a.txt");
    assert_eq!(attributes["lbl"], 2, "属性は引き継ぐ");

    // コピーは取り直しなしで宛先に現れ、出所は残る。
    let copied = list(&fs, "/DIRA0001");
    assert!(
        copied
            .iter()
            .any(|i| i.name == "a.txt" && i.path.to_string_lossy() == format!("/DIRA0001/{NEW0}"))
    );
    assert!(fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// フォルダーは配下も含めて 1 回の `p` に並べる。親が子より先で、配下の要素は元の親のハンドルを `p` に持つ。
/// フォルダーは新しい乱数の鍵（元の鍵を使い回さない）。
#[test]
fn copy_folder_sends_children_in_one_p() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = copy_with(&fs, OverwriteChoice::Cancel, "/DIRA0001", "/DIRB0002", None);
    result.unwrap();

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1, "p は 1 回だけ");
    assert_eq!(puts[0]["t"], DOCS_B);
    let nodes = puts[0]["n"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0]["h"], DOCS_A);
    assert!(nodes[0].get("p").is_none());
    for child in &nodes[1..] {
        assert_eq!(child["p"], DOCS_A, "配下は元の親のハンドルを持つ");
    }
    let by_handle = |h: &str| nodes.iter().find(|n| n["h"] == h).unwrap();

    // フォルダーは新しい鍵で、属性もその鍵で暗号化されている。
    let top_key: [u8; 16] = unwrap_key(by_handle(DOCS_A)["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    assert_ne!(top_key, folder_key(DOCS_A), "鍵は使い回さない");
    assert_eq!(
        decrypt_at(by_handle(DOCS_A)["a"].as_str().unwrap(), &top_key)["n"],
        "docs"
    );
    let sub_key: [u8; 16] = unwrap_key(by_handle(SUB)["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    assert_eq!(
        decrypt_at(by_handle(SUB)["a"].as_str().unwrap(), &sub_key)["n"],
        "sub"
    );
    // ファイルは元のノード鍵のまま。
    assert_eq!(by_handle(FILE_B)["t"], 0);
    assert_eq!(
        unwrap_key(by_handle(FILE_B)["k"].as_str().unwrap()),
        file_packed(FILE_B).to_vec()
    );

    // 応答の新ノードの階層がツリーに現れる。
    let top = list(&fs, "/DIRB0002")
        .into_iter()
        .find(|i| i.name == "docs")
        .unwrap();
    assert_eq!(top.path, PathBuf::from(format!("/DIRB0002/{NEW0}")));
    assert_eq!(
        names(&list(&fs, &top.path.to_string_lossy())),
        ["sub", "b.txt"]
    );
}

#[test]
fn copy_into_own_descendant_is_rejected() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001",
        "/DIRA0001/SUBC0003",
        None,
    );
    assert!(matches!(result, Err(AppError::InvalidPath(_))));
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001",
        "/DIRA0001",
        None,
    );
    assert!(matches!(result, Err(AppError::InvalidPath(_))));
    assert!(m.sent("p").is_empty());
}

/// コピーの競合: 「両方残す」は空き名で、上書きは先に着地させてから古い宛先をごみ箱へ。
#[test]
fn copy_conflict_resolutions() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, kept) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    kept.unwrap();
    let puts = m.sent("p");
    let key = unpack_file_key(&file_packed(FILE_B)).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "b~1.txt"
    );

    let m = mega();
    let fs = fs_of(&m);
    let (_, overwritten) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    overwritten.unwrap();
    assert_eq!(m.sent("p").len(), 1);
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_B2), Some(RUBBISH))
    );
    assert_eq!(names(&list(&fs, "/DIRB0002")), ["b.txt"]);

    // フォルダーが絡む上書きは未対応（既存の中身ごと消すことになる）。
    let (_, folder) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRB0002",
        "/DIRA0001",
        Some(&[Some("sub".to_string())]),
    );
    assert!(matches!(folder, Err(AppError::OverwriteUnsupported(_))));
}

#[test]
fn duplicate_item_copies_under_a_new_name() {
    let m = mega();
    let fs = fs_of(&m);
    let (created, result) = writable(&fs).duplicate_item(
        Path::new("/FILE0001"),
        Path::new("/DIRA0001"),
        "copy.txt",
        None,
        None,
    );
    result.unwrap();
    assert_eq!(created, Some(PathBuf::from(format!("/DIRA0001/{NEW0}"))));
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let puts = m.sent("p");
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "copy.txt"
    );

    // 同名があれば何も作らない。配下へは複製できない。
    let (none, exists) = writable(&fs).duplicate_item(
        Path::new("/FILE0001"),
        Path::new("/DIRA0001"),
        "copy.txt",
        None,
        None,
    );
    assert!(none.is_none() && matches!(exists, Err(AppError::AlreadyExists(_))));
    let (none, nested) = writable(&fs).duplicate_item(
        Path::new("/DIRA0001"),
        Path::new("/DIRA0001/SUBC0003"),
        "x",
        None,
        None,
    );
    assert!(none.is_none() && matches!(nested, Err(AppError::InvalidPath(_))));
    assert_eq!(m.sent("p").len(), 1);
}

// ─── 既存の解決・書き込み ─────────────────────────────────────────────

/// 同名が複数あるときは先頭。無ければ `None`（宛先フォルダーが無いときも）。
#[test]
fn resolve_existing_returns_first_match_or_none() {
    let m = mega();
    let fs = fs_of(&m);
    let w = writable(&fs);
    assert_eq!(
        w.resolve_existing(Path::new("/"), "docs").unwrap(),
        Some(PathBuf::from("/DIRA0001"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("/DIRB0002"), "b.txt").unwrap(),
        Some(PathBuf::from("/DIRB0002/FILE0003"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("/"), "Docs").unwrap(),
        None,
        "大小は区別する"
    );
    assert_eq!(w.resolve_existing(Path::new("/"), "nope").unwrap(), None);
    assert_eq!(
        w.resolve_existing(Path::new("/ZZZZZZZZ"), "docs").unwrap(),
        None
    );
}

fn mock_chunk(m: &mut Mega, offset: u64) -> mockito::Mock {
    m.server
        .mock("POST", format!("/ul/{offset}").as_str())
        .with_body(TOKEN)
        .expect(1)
        .create()
}

/// 親の連鎖 + 新しい名前は新規作成。`flush` で初めて `p` が送られ、`ov` は付かない。
#[test]
fn open_write_new_name_creates_under_parent() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let mut writer = writable(&fs)
        .open_write(Path::new("/DIRA0001/new.bin"), Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    assert!(m.sent("p").is_empty(), "flush の前は何も作らない");
    writer.flush().unwrap();
    chunk.assert();

    let uploads = m.sent("u");
    assert_eq!(uploads[0]["s"], 5);
    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    assert!(puts[0]["n"][0].get("ov").is_none());
    let packed: [u8; 32] = unwrap_key(puts[0]["n"][0]["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    let key = unpack_file_key(&packed).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "new.bin"
    );

    assert!(names(&list(&fs, "/DIRA0001")).contains(&"new.bin".to_string()));
    m.assert_fetches();
}

/// 既存ファイルのハンドルを指すと上書き: `ov` に旧ハンドルが載り、親と名前は旧ノードのまま。完了後は
/// 旧ノードがツリーから消え、新ノードが現れる。フォルダーは書けない。
#[test]
fn open_write_existing_handle_overwrites_with_ov() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/");

    let mut writer = writable(&fs)
        .open_write(Path::new("/FILE0001"), Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], ROOT);
    assert_eq!(puts[0]["n"][0]["ov"], FILE_A);
    let packed: [u8; 32] = unwrap_key(puts[0]["n"][0]["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    let key = unpack_file_key(&packed).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "a.txt"
    );

    // 旧ノードは一覧から消えるが、旧ハンドルのパスは後継（新ノード）を指す。
    assert_eq!(
        fs.get_item(Path::new("/FILE0001")).unwrap().path,
        PathBuf::from(format!("/{NEW0}"))
    );
    let items = list(&fs, "/");
    assert_eq!(names(&items), ["docs", "docs", "a.txt"]);
    assert_eq!(items[2].path, PathBuf::from(format!("/{NEW0}")));
    m.assert_fetches();

    assert!(matches!(
        writable(&fs).open_write(Path::new("/DIRA0001"), Some(1), None, None),
        Err(AppError::InvalidPath(_))
    ));
}

/// ジョブ層は新規ファイルの宛先を `親の連鎖/名前` で合成し、書き込み後も同じパスを検証・Undo に
/// 使う（PR#2754 レビュー P2）。`flush` の後、そのパスが新ノードを指す。
#[test]
fn copy_target_path_resolves_after_upload() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let target = Path::new("/DIRA0001/a.txt");
    assert!(!fs.exists(target), "書き込み前は無い");
    let mut writer = writable(&fs)
        .open_write(target, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    let item = fs.get_item(target).unwrap();
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.path, PathBuf::from(format!("/DIRA0001/{NEW0}")));
    assert!(fs.exists(target));
    m.assert_fetches();
}

/// 上書き（`ov`）で旧ハンドルは消えるが、書き込み前のパスは新ノードを指し続ける。同じ旧パスへ
/// もう一度書くと、別名の新規作成でなく新ノードへの上書き（`ov` が新ハンドル）になる
/// （リモート編集の 2 回目以降の書き戻し）。
#[test]
fn overwrite_then_old_path_points_to_the_new_node() {
    // 実サーバーは上書きのたびに新しいハンドルを振る（2 回目は NEW00001）。
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), move |command, url| {
        let body = standard(command, url)?;
        if command["a"] == "p" && calls.fetch_add(1, Ordering::SeqCst) == 1 {
            return Some(body.replace(NEW0, "NEW00001"));
        }
        Some(body)
    });
    let chunk = m
        .server
        .mock("POST", "/ul/0")
        .with_body(TOKEN)
        .expect(2)
        .create();
    let fs = fs_of(&m);
    list(&fs, "/");

    let old = Path::new("/FILE0001");
    for _ in 0..2 {
        let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
        writer.write_all(b"hello").unwrap();
        writer.flush().unwrap();
    }
    chunk.assert();

    let item = fs.get_item(old).unwrap();
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.path, PathBuf::from("/NEW00001"), "連鎖を辿って最新");

    let puts = m.sent("p");
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0]["n"][0]["ov"], FILE_A);
    assert_eq!(
        puts[1]["n"][0]["ov"], NEW0,
        "2 回目は新ハンドルへの上書き（新規作成ではない）"
    );
}

/// 上書きのエコー（実測の形: 旧ノードの `d`（m:1）と、新ノード＋旧ノードを新ノードの子にした版
/// `f2` の `t`）を `sc` で取り込んでも、書き込み前のパス（旧ハンドル）は新ノードを指し続ける。
/// 版の旧ノードは親が新ファイルなので、旧ハンドルの直接一致（親の子であること）に当たらない。
#[test]
fn overwrite_echo_keeps_the_old_path_resolvable() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    let old = Path::new("/FILE0001");
    let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": FILE_A, "m": 1, "v": 1},
            {"a": "t", "t": {
                "f": [file(NEW0, ROOT, "a.txt", 5)],
                "f2": [file(FILE_A, NEW0, "a.txt", 5)],
            }},
        ]),
        "sn-2",
    ));
    let item = fs.get_item(old).unwrap();
    assert_eq!(item.path, PathBuf::from(format!("/{NEW0}")));
    assert_eq!(
        names(&list(&fs, "/")),
        ["docs", "docs", "a.txt"],
        "版は並ばない"
    );
    // 書き込みの途中のアクセスも間隔 0 で引くので、エコーを取り込んだ後の 2 回だけを見る。
    let queries = m.sc_queries();
    assert_eq!(queries[queries.len() - 2..], ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// 後継の表は退避路（`sc` の `-6`）のツリー取り直しで失われない。
#[test]
fn successors_survive_tree_refetch() {
    // サーバーの `f` は上書き後の状態（旧ノードが無く、新ノードがある）を返す。
    let mut after = tree_nodes();
    after.retain(|n| n["h"] != FILE_A);
    after.push(file(NEW0, ROOT, "a.txt", 1));
    let mut m = Mega::new(&after, standard);
    let chunk = mock_chunk(&mut m, 0);
    let mut fs = fs_of(&m);
    list(&fs, "/");
    // 上書き前の状態に戻す（旧ノードを手で足す）。
    let before = file(FILE_A, ROOT, "a.txt", 5);
    let session = fs.session().unwrap();
    lock(&fs.tree)
        .as_mut()
        .unwrap()
        .insert_raw_nodes(&[RawNode::from_value(&before).unwrap()], &session);

    let old = Path::new("/FILE0001");
    let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();
    assert_eq!(m.sent("p")[0]["n"][0]["ov"], FILE_A);

    // `sn` が古すぎる: 次のアクセスで `f` を取り直す（新しいツリーは後継を知らない）。
    fs.poll_interval = Duration::ZERO;
    m.push_sc("-6");
    let fetches_before = m.sent("f").len();
    let item = fs.get_item(old).unwrap();
    assert!(m.sent("f").len() > fetches_before, "取り直しが起きた");
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.path, PathBuf::from(format!("/{NEW0}")));
}

// ─── 読み取り ────────────────────────────────────────────────────────

/// 暗号化したファイルをダウンロードして平文で読む（全体読みで MAC を照合）。範囲読みは先頭だけ。
#[test]
fn open_read_returns_plaintext() {
    let data = b"hello".to_vec();
    let key = [7u8; 16];
    let nonce = [9u8; 8];
    let meta = condense_macs(&[chunk_mac(&key, &nonce, &data)], &key);
    let packed = pack_file_key(&key, &nonce, &meta);
    let mut nodes = tree_nodes();
    nodes.push(file_with("FILE0009", ROOT, "h.txt", 5, packed, None));
    let mut cipher = data.clone();
    aes_ctr_apply(&key, &nonce, 0, &mut cipher);

    let mut m = Mega::new(&nodes, |command, url| {
        (command["a"] == "g").then(|| format!(r#"[{{"g":"{url}/dl","s":5}}]"#))
    });
    let whole = m
        .server
        .mock("GET", "/dl/0-4")
        .with_body(cipher.clone())
        .create();
    let ranged = m
        .server
        .mock("GET", "/dl/0-1")
        .with_body(&cipher[..2])
        .create();
    let fs = fs_of(&m);

    let mut text = Vec::new();
    fs.open_read(Path::new("/FILE0009"))
        .unwrap()
        .read_to_end(&mut text)
        .unwrap();
    assert_eq!(text, data);
    whole.assert();

    let mut head = Vec::new();
    fs.open_read_bounded(Path::new("/FILE0009"), 2, None)
        .unwrap()
        .read_to_end(&mut head)
        .unwrap();
    assert_eq!(head, b"he");
    ranged.assert();

    // フォルダーは読めない。
    assert!(matches!(
        fs.open_read(Path::new("/DIRA0001")),
        Err(AppError::InvalidPath(_))
    ));
}

// ─── 着地の同一性（#2763）──────────────────────────────────────────

/// 新規の書き込みは、渡した合成パス（`親の連鎖/名前`）から新ノードの連鎖を返す。引き取ったら外す。
/// 落ちる条件: 書き込みが作ったハンドルを返さない（合成パスや `None` を返す）／2 度目も返す。
#[test]
fn landed_identity_of_a_new_write_is_the_new_handle_chain() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let written = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    assert!(writable(&fs).reports_landed_identity());
    assert_eq!(
        writable(&fs).landed_identity(written),
        Some(PathBuf::from(format!("/{DOCS_A}/{NEW0}")))
    );
    assert_eq!(writable(&fs).landed_identity(written), None);
    m.assert_fetches();
}

/// 上書き（`ov`）は新ハンドルになるので、旧ハンドルのパスから新ノードの連鎖を返す。
/// 落ちる条件: 上書き前のハンドルのまま返す。
#[test]
fn landed_identity_of_an_overwrite_is_the_successor() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/");
    let written = PathBuf::from(format!("/{FILE_A}"));

    let mut writer = writable(&fs)
        .open_write(&written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    assert_eq!(
        writable(&fs).landed_identity(&written),
        Some(PathBuf::from(format!("/{NEW0}")))
    );
}

/// このスレッドで書いていないパスは引かない。名前（既存の `b.txt`・ハンドル形の名前）でも、
/// 実在するハンドルの連鎖でも `None`。
/// 落ちる条件: 書き込みの記録が無いのに名前やツリーで既存ノードへ解く。
#[test]
fn landed_identity_without_a_write_is_none() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let w = writable(&fs);

    assert_eq!(w.landed_identity(Path::new("/DIRA0001/b.txt")), None);
    assert_eq!(w.landed_identity(Path::new("/DIRA0001/Document")), None);
    assert_eq!(
        w.landed_identity(&PathBuf::from(format!("/{DOCS_A}/{SUB}"))),
        None
    );
    m.assert_fetches();
}

/// 別のスレッドが同じパスへ書き始めても、このスレッドの書き込みの着地は取り違えない
/// （セルフレビュー medium）。別レーンのジョブ・リモート編集の書き戻しが同じパスへ並ぶ。
/// 落ちる条件: 受け皿をパスだけで持ち、後から始まった書き込みが先の書き込みの受け皿を差し替える。
#[test]
fn landed_identity_is_not_taken_over_by_a_write_on_another_thread() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let written = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    // 別のスレッドが同じパスへの書き込みを開く（書き終えない）。
    let other = std::thread::scope(|s| {
        s.spawn(|| {
            writable(&fs)
                .open_write(written, Some(5), None, None)
                .unwrap()
        })
        .join()
        .unwrap()
    });

    assert_eq!(
        writable(&fs).landed_identity(written),
        Some(PathBuf::from(format!("/{DOCS_A}/{NEW0}")))
    );
    // 書き終えていない書き込みを落とすと送信を試みるので、送らずに捨てる。
    std::mem::forget(other);
}

/// このスレッドの直前の書き込みが別のパスなら、前の書き込みの着地は引かない（1 スレッド 1 件）。
/// 落ちる条件: 古い書き込みの受け皿が残り、パスだけで引ける。
#[test]
fn landed_identity_keeps_only_the_latest_write_of_the_thread() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let first = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(first, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();
    let next = writable(&fs)
        .open_write(Path::new("/DIRA0001/next.bin"), Some(5), None, None)
        .unwrap();

    assert_eq!(writable(&fs).landed_identity(first), None);
    std::mem::forget(next);
}
