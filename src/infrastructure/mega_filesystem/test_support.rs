//! `filesystem` / `connections` のテストが共有する補助（`#[cfg(test)]`）。
//!
//! 固定のマスター鍵とユーザーハンドルで、フォルダー／ファイルのノードを M1 の `crypto`
//! （SDK の公式ベクトルで検証済み）で暗号化して `f` の応答 JSON にする。ノードのハンドルは
//! 8 文字（`path::is_handle`）。鍵はハンドルの先頭バイトから決めるので、テスト側でも復号できる。

use std::sync::{Arc, Mutex};

use mockito::{Matcher, Mock, ServerGuard};
use serde_json::{Value, json};

use super::client::{MegaClient, MegaSession, RetryPolicy};
use super::crypto::{
    aes_ecb_decrypt, aes_ecb_encrypt, b64_decode, b64_encode, decrypt_attributes,
    encrypt_attributes, pack_file_key, unpack_file_key,
};

pub const ME: &str = "AQIDBAUGBwg";
pub const MASTER: [u8; 16] = [
    0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE, 0x0F,
];
pub const ROOT: &str = "ROOT0000";
pub const VAULT: &str = "VAULT000";
pub const RUBBISH: &str = "RUBBISH0";

/// `cs` のパス（セッションがあれば `&sid=` が付く）。
pub const CS_PATH: &str = r"^/cs\?id=[a-z]{10}(&sid=.*)?$";

pub fn session() -> MegaSession {
    MegaSession {
        sid: b64_encode(&[0x21u8; 43]),
        master_key: MASTER,
        user_handle: ME.to_string(),
        rsa: None,
        session_key: None,
    }
}

/// セッション済みで、リトライしない（失敗を待たない）クライアント。
pub fn client_for(server: &ServerGuard) -> Arc<MegaClient> {
    let client = MegaClient::new(server.url())
        .unwrap()
        .with_retry_policy(RetryPolicy {
            max_attempts: 1,
            base_delay: std::time::Duration::from_millis(1),
            max_delay: std::time::Duration::from_millis(1),
            ratelimit_min: std::time::Duration::from_millis(1),
            ..RetryPolicy::default()
        });
    client.set_session(session());
    Arc::new(client)
}

fn wrap(master_key: &[u8; 16], key: &[u8]) -> String {
    let mut bytes = key.to_vec();
    aes_ecb_encrypt(master_key, &mut bytes).unwrap();
    b64_encode(&bytes)
}

/// フォルダー `h` の鍵（ハンドルの先頭バイトを 16 個並べたもの）。
pub fn folder_key(h: &str) -> [u8; 16] {
    [h.as_bytes()[0]; 16]
}

/// ファイル `h` の既定のノード鍵（32 バイト）。
pub fn file_packed(h: &str) -> [u8; 32] {
    let seed = h.as_bytes()[0];
    pack_file_key(&[seed; 16], &[seed ^ 0x5A; 8], &[seed ^ 0xA5; 8])
}

fn base(h: &str, p: &str, t: i64) -> Value {
    json!({"h": h, "p": p, "t": t, "u": ME, "ts": 1_700_000_000i64})
}

/// ルート `ROOT0000`・Vault `VAULT000`・ごみ箱 `RUBBISH0`。
pub fn base_nodes() -> Vec<Value> {
    vec![
        json!({"h": ROOT, "p": "", "t": 2, "u": ME, "ts": 1_700_000_000i64}),
        json!({"h": VAULT, "p": "", "t": 3, "u": ME, "ts": 1_700_000_000i64}),
        json!({"h": RUBBISH, "p": "", "t": 4, "u": ME, "ts": 1_700_000_000i64}),
    ]
}

pub fn folder(h: &str, p: &str, name: &str) -> Value {
    let key = folder_key(h);
    let mut node = base(h, p, 1);
    node["k"] = json!(format!("{ME}:{}", wrap(&MASTER, &key)));
    node["a"] = json!(b64_encode(&encrypt_attributes(&key, &json!({"n": name}))));
    node
}

/// 属性 `c`（フィンガープリント）: crc 16 バイト + バイト数 + mtime（リトルエンディアン）。
pub fn fingerprint(mtime: u64) -> String {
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

/// ファイル。`extra` はオブジェクトなら属性へ足す（`n` より後に足すので `n` を上書きしない）。
pub fn file_with(
    h: &str,
    p: &str,
    name: &str,
    size: u64,
    packed: [u8; 32],
    extra: Option<Value>,
) -> Value {
    let aes_key = unpack_file_key(&packed).aes_key;
    let mut attributes = json!({"n": name});
    if let Some(Value::Object(map)) = extra {
        for (key, value) in map {
            if key != "n" {
                attributes[key] = value;
            }
        }
    }
    let mut node = base(h, p, 0);
    node["s"] = json!(size);
    node["k"] = json!(format!("{ME}:{}", wrap(&MASTER, &packed)));
    node["a"] = json!(b64_encode(&encrypt_attributes(&aes_key, &attributes)));
    node
}

pub fn file(h: &str, p: &str, name: &str, size: u64) -> Value {
    file_with(h, p, name, size, file_packed(h), None)
}

/// `f` の応答（`[{"f": [...], "sn": ...}]`）。
pub fn fetch_body(extra: &[Value]) -> String {
    let mut nodes = base_nodes();
    nodes.extend_from_slice(extra);
    json!([{"f": nodes, "sn": "sn-1"}]).to_string()
}

/// マスター鍵で包まれた `k`（base64url）を解いた鍵のバイト列。
pub fn unwrap_key(k: &str) -> Vec<u8> {
    let mut bytes = b64_decode(k).unwrap();
    aes_ecb_decrypt(&MASTER, &mut bytes).unwrap();
    bytes
}

/// 暗号化された属性（base64url）を `key` で復号する。
pub fn decrypt_at(at: &str, key: &[u8; 16]) -> Value {
    decrypt_attributes(key, &b64_decode(at).unwrap()).unwrap()
}

// ─── cs のモック ─────────────────────────────────────────────────────

/// 送られたコマンド（`cs` の本文の配列の先頭）の記録。
pub type Log = Arc<Mutex<Vec<Value>>>;

/// `sc` のパス（#2757）。
pub const SC_PATH: &str = r"^/sc\?sn=[^&]*&sid=.*$";

/// 追いついた状態の `sc` の応答（実測の形: `w` だけで `sn` は無い）。
pub const SC_CAUGHT_UP: &str = r#"{"w":"https://w.example/wsc/0"}"#;

/// `sc` のモックの台本。`responses` を先頭から返し、尽きたら [`SC_CAUGHT_UP`]。
#[derive(Default)]
pub struct ScScript {
    pub responses: std::collections::VecDeque<String>,
    /// 受けた要求の `sn`（順に）。
    pub queries: Vec<String>,
    /// 応答を返す直前に呼ぶ（応答待ちの間に起きたことを模す）。
    pub before_respond: Option<Arc<dyn Fn() + Send + Sync>>,
}

fn command_of(request: &mockito::Request) -> Option<Value> {
    let body = request.body().ok()?;
    serde_json::from_slice::<Value>(body)
        .ok()?
        .as_array()?
        .first()
        .cloned()
}

fn is_command(request: &mockito::Request, name: &str) -> bool {
    command_of(request).is_some_and(|c| c["a"] == name)
}

/// モックサーバー 1 つと、送られたコマンドの記録。`f` は専用のモックで、それ以外のコマンドは
/// `respond` が応答を作る（`None` なら `[0]`）。
pub struct Mega {
    pub server: ServerGuard,
    pub log: Log,
    /// `sc` の台本と記録。
    pub sc: Arc<Mutex<ScScript>>,
    /// 生かしておくモック（`f` 以外）。
    _keep: Vec<Mock>,
    fetch: Mock,
}

impl Mega {
    /// `f` の応答に載せるノード（`base_nodes` は自動で足す）と、それ以外のコマンドの応答。
    pub fn new(
        nodes: &[Value],
        respond: impl Fn(&Value, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self::with_fetch_count(nodes, None, respond)
    }

    /// `f` を送る回数を `expect` で表明する（超過・不足は `assert_fetches` で落ちる）。
    pub fn with_fetch_count(
        nodes: &[Value],
        fetches: Option<usize>,
        respond: impl Fn(&Value, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let mut server = mockito::Server::new();
        let log: Log = Arc::default();
        let body = fetch_body(nodes);
        let fetch_log = log.clone();
        let mut fetch = server
            .mock("POST", Matcher::Regex(CS_PATH.into()))
            .match_request(|r| is_command(r, "f"))
            .with_body_from_request(move |r| {
                if let Some(command) = command_of(r) {
                    fetch_log.lock().unwrap().push(command);
                }
                body.clone().into_bytes()
            });
        if let Some(n) = fetches {
            fetch = fetch.expect(n);
        }
        let fetch = fetch.create();
        let other_log = log.clone();
        let url = server.url();
        let other = server
            .mock("POST", Matcher::Regex(CS_PATH.into()))
            .match_request(|r| !is_command(r, "f"))
            .with_body_from_request(move |r| {
                let command = command_of(r).unwrap_or(Value::Null);
                other_log.lock().unwrap().push(command.clone());
                respond(&command, &url)
                    .unwrap_or_else(|| "[0]".to_string())
                    .into_bytes()
            })
            .create();
        let sc: Arc<Mutex<ScScript>> = Arc::default();
        let sc_state = sc.clone();
        let sc_mock = server
            .mock("POST", Matcher::Regex(SC_PATH.into()))
            .with_body_from_request(move |r| {
                let sn = r
                    .path_and_query()
                    .split_once("sn=")
                    .and_then(|(_, rest)| rest.split('&').next())
                    .unwrap_or_default()
                    .to_string();
                let hook = {
                    let mut script = sc_state.lock().unwrap();
                    script.queries.push(sn);
                    script.before_respond.clone()
                };
                if let Some(hook) = hook {
                    hook();
                }
                sc_state
                    .lock()
                    .unwrap()
                    .responses
                    .pop_front()
                    .unwrap_or_else(|| SC_CAUGHT_UP.to_string())
                    .into_bytes()
            })
            .create();
        Self {
            server,
            log,
            sc,
            _keep: vec![other, sc_mock],
            fetch,
        }
    }

    /// `sc` の応答を台本の末尾に足す。
    pub fn push_sc(&self, body: impl Into<String>) {
        self.sc.lock().unwrap().responses.push_back(body.into());
    }

    /// これまでに受けた `sc` の要求の `sn`。
    pub fn sc_queries(&self) -> Vec<String> {
        self.sc.lock().unwrap().queries.clone()
    }

    pub fn client(&self) -> Arc<MegaClient> {
        client_for(&self.server)
    }

    /// 送られた `name` コマンド（`a` が一致するもの）すべて。
    pub fn sent(&self, name: &str) -> Vec<Value> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c["a"] == name)
            .cloned()
            .collect()
    }

    pub fn assert_fetches(&self) {
        self.fetch.assert();
    }
}
