//! reqwest 上の薄い MEGA API クライアント（#2536）。
//!
//! 仕様の一次資料は MEGA SDK（C++）で、各処理の doc に対応箇所を書く。
//!
//! # リクエストの形（`MegaClient::api`）
//!
//! `POST {base}/cs?id=<id>[&sid=<sid>]` に **コマンドの JSON 配列**を送る（SDK `megaclient.cpp` の
//! `pendingcs->posturl`）。`id` は 10 文字の英小文字の連番（`Request::get` の `reqidCounter`）で、
//! **リトライでは同じ `id`・同じ本文を再送する**——サーバーはこの `id` で冪等性を保つため、
//! 作成・移動などが二重に実行されない（`request.cpp` の `cachedIdempotenceId`）。
//!
//! 応答は次のどれか。
//!
//! - 配列 — コマンドごとの結果。要素が負数ならそのコマンドの失敗（[`MegaApiError`]）。
//! - 負数 1 つ — 要求全体の失敗。`-3`（EAGAIN）は指数バックオフ、`-4`（ERATELIMIT）は待って
//!   再送する。それ以外の負数は SDK の `reqs.servererror` と同じく**全コマンドの失敗として配る**
//!   （ログインの `-9` / `-26` が要求全体で来ても配列要素で来ても、呼び出し側は同じに読める）。
//! - HTTP 500 と接続失敗 — 指数バックオフで再送（`RETRY_SERVERS_BUSY` / `RETRY_CONNECTIVITY`）。
//! - HTTP 402 + `X-Hashcash` — [`hashcash`] で PoW を解き、ヘッダー付きで**同じ `id`** のまま再送する。
//!
//! # セッション
//!
//! `us` で得る `sid` は 43 バイトのバイナリを base64url にしたもの（URL にそのまま載る）。
//! 保存用バイト列は SDK の `dumpsession` v1 形式と 1 対 1 で、[`MegaSession::to_blob`] /
//! [`MegaClient::resume_session`] に手順を書いた。**sid・マスター鍵・パスワードは Debug やログに
//! 出さない**（`Debug` は手書きで伏せる）。

use std::future::Future;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use super::crypto::{
    self, RsaPrivateKey, aes_ecb_decrypt, aes_ecb_encrypt, b64_decode, b64_encode,
    parse_rsa_private_key, prepare_key_v1, rsa_raw_decrypt_csid, sid_from_csid, stringhash64,
    utf8_to_a32_for_js,
};
use super::error::{
    API_EAGAIN, API_EMFAREQUIRED, API_ENOENT, API_EOVERQUOTA, API_ERATELIMIT, API_ETOOMANY,
    MegaApiError, map_api_error, map_http_status, map_reqwest_error, transfer_quota_error,
};
use super::hashcash;
use crate::domain::error::AppError;
use crate::infrastructure::http_client;

type Result<T> = std::result::Result<T, AppError>;

/// コマンド 1 つの結果（成功なら応答の値、失敗なら API の負数コード）。
pub type CommandResult = std::result::Result<Value, MegaApiError>;

/// 本番の API エンドポイント。
pub const MEGA_API_BASE: &str = "https://g.api.mega.co.nz";

/// 接続確立のタイムアウト（Seafile と同じ考え方）。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 無通信（応答待ち）のタイムアウト。転送全体の上限ではない（大きなファイルを打ち切らない）。
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// PoW の探索の期限。
const HASHCASH_DEADLINE: Duration = Duration::from_secs(120);
/// 1 回の要求で PoW を要求される回数の上限（無限に要求し続けるサーバーに付き合わない）。
const MAX_HASHCASH_ROUNDS: u32 = 3;
/// キャンセル旗を見る間隔。
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// `sid` の長さ（バイト。SDK `MegaClient::SIDLEN` = 2 * 16 + 8 * 4 / 3 + 1）。
const SID_LEN: usize = 43;
/// 連番の法（26^10。10 文字の a-z）。
const SEQ_MODULUS: u64 = 141_167_095_653_376;

/// 入力の不正（サーバー応答の形が想定と違う）を表すエラー。
fn invalid(message: impl Into<String>) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message.into(),
    ))
}

/// 再送の方針。上限回数と待ちの基準値を持つ（テストでは ms 単位に縮める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// 失敗してよい送信の総数（これに達したらあきらめる）。
    pub max_attempts: u32,
    /// 指数バックオフの基準値（1 回目の失敗後の待ち）。
    pub base_delay: Duration,
    /// バックオフの上限。
    pub max_delay: Duration,
    /// `-4`（ERATELIMIT）のときの最低待ち時間。
    pub ratelimit_min: Duration,
    /// PoW（`X-Hashcash`）1 回の探索の期限。
    pub hashcash_deadline: Duration,
    /// 1 要求で PoW を解き直してよい回数。
    pub max_hashcash_rounds: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 8,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(8),
            ratelimit_min: Duration::from_millis(900),
            hashcash_deadline: HASHCASH_DEADLINE,
            max_hashcash_rounds: MAX_HASHCASH_ROUNDS,
        }
    }
}

impl RetryPolicy {
    /// 利用者が結果を待っている同期の要求（接続ダイアログのログインと、その直後の確かめ）用。
    /// 待ちの上限を締める: 接続失敗の再送は 3 回まで、PoW は 1 ラウンド・30 秒まで（それでも最悪で
    /// 1〜2 分は待たせうる）。既定（ワーカー向け）のままだと、オフラインや重い PoW で数分応答しない
    /// 窓を、取り消す手段なしに見せることになる。**FS が持ち続けるクライアントには使わない**。
    pub fn interactive() -> Self {
        Self {
            max_attempts: 3,
            hashcash_deadline: Duration::from_secs(30),
            max_hashcash_rounds: 1,
            ..Self::default()
        }
    }
}

impl RetryPolicy {
    /// `failures` 回目（1 始まり）の失敗の後に待つ時間: 基準値の倍々 + 最大 50% のゆらぎ。
    fn backoff(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(20);
        let base = self
            .base_delay
            .saturating_mul(1u32 << shift)
            .min(self.max_delay);
        let jitter: f64 = rand::random::<f64>() * 0.5;
        base + base.mul_f64(jitter)
    }
}

/// ログイン済みのセッション。
#[derive(Clone)]
pub struct MegaSession {
    /// セッション ID（43 バイトの base64url。URL の `sid=` にそのまま載る）。
    pub sid: String,
    /// マスター鍵（ノード鍵・秘密鍵・属性の復号の根）。
    pub master_key: [u8; 16],
    /// ユーザーハンドル（`u`。base64url 11 文字）。
    pub user_handle: String,
    /// RSA 秘密鍵。RSA 鍵対を持たないアカウント（`tsid` 経路）では `None`。
    pub rsa: Option<RsaPrivateKey>,
    /// セッション鍵（`sek`）。サーバーが `us` の応答で返したもので、保存用バイト列の中のマスター鍵を
    /// 暗号化する鍵。返ってこなかった場合は `None`（`dumpsession` の旧形式＝暗号化なし）。
    pub session_key: Option<[u8; 16]>,
}

impl std::fmt::Debug for MegaSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // sid・マスター鍵・RSA 鍵・セッション鍵は出さない。
        f.debug_struct("MegaSession")
            .field("user_handle", &self.user_handle)
            .field("has_rsa", &self.rsa.is_some())
            .finish_non_exhaustive()
    }
}

impl MegaSession {
    /// 保存用バイト列（SDK `MegaClient::dumpsession`）。
    ///
    /// `session_key`（`sek`）があるとき: `0x01 || AES-ECB(sek, master_key) || sid(43 バイト)`
    /// （60 バイト）。無いとき: `master_key || sid`（59 バイト。旧形式）。**秘密そのもの**なので、
    /// 呼び出し側は DPAPI など資格情報の保存先へ入れること。
    pub fn to_blob(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 16 + SID_LEN);
        match &self.session_key {
            Some(sek) => {
                out.push(1);
                let mut encrypted = self.master_key;
                // 16 バイト丁度なので Err にならない。
                let _ = aes_ecb_encrypt(sek, &mut encrypted);
                out.extend_from_slice(&encrypted);
            }
            None => out.extend_from_slice(&self.master_key),
        }
        // `sid` は自分で組んだ base64url なので復号できる。
        out.extend(b64_decode(&self.sid).unwrap_or_default());
        out
    }
}

/// [`MegaClient::login`] の結果。
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    /// ログイン成功。
    LoggedIn(MegaSession),
    /// 2FA が有効で、コードを送らなかった（`-26`）。
    MfaRequired,
    /// 資格情報（または 2FA コード）が拒否された。
    Rejected,
}

/// `f` が返すノード 1 つの素の形（復号は `tree.rs`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawNode {
    /// ハンドル（base64url 8 文字）。
    pub h: String,
    /// 親のハンドル（ルート系は空）。
    pub p: String,
    /// 所有者のユーザーハンドル。
    pub u: String,
    /// 種別（0 ファイル / 1 フォルダー / 2 ルート / 3 Vault / 4 ごみ箱）。
    pub t: i64,
    /// 暗号化された属性（base64url）。
    pub a: String,
    /// 暗号化されたノード鍵（`<ハンドル>:<鍵>/…` または鍵だけ）。
    pub k: String,
    /// サイズ（フォルダーは 0）。
    pub s: u64,
    /// 作成時刻（UNIX 秒）。
    pub ts: i64,
}

impl RawNode {
    /// JSON から読む。`h` が無い要素は `None`（壊れた要素 1 つで一覧全体を落とさない）。
    pub fn from_value(value: &Value) -> Option<RawNode> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let h = text("h");
        if h.is_empty() {
            return None;
        }
        Some(RawNode {
            h,
            p: text("p"),
            u: text("u"),
            t: value.get("t").and_then(Value::as_i64).unwrap_or(-1),
            a: text("a"),
            k: text("k"),
            s: value
                .get("s")
                .and_then(Value::as_i64)
                .map_or(0, |s| s.max(0) as u64),
            ts: value.get("ts").and_then(Value::as_i64).unwrap_or(0),
        })
    }
}

/// `fetch_nodes` の結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawFetch {
    pub nodes: Vec<RawNode>,
    /// サーバー側の状態の通し番号（`sn`）。
    pub sn: String,
}

/// `sc`（アクションパケット）の応答 1 本（#2757）。解釈（ツリーへの適用）は `tree.rs`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawActions {
    /// アクションパケット（`a`）。配列の順に適用する。
    pub packets: Vec<Value>,
    /// この応答を適用し終えた後の通し番号（`sn`）。無ければ据え置き。
    pub sn: Option<String>,
    /// 待ち URL（`w`）。サーバーに溜まったパケットが無い印（実測: パケットのある応答の後、次の要求に
    /// `w` だけが返る。`sn` は付かない）。待ち URL そのものへは行かない。
    pub wait_url: Option<String>,
    /// 小分けの配信中で、まだ続きがある（`ir: 1`）。
    pub incomplete: bool,
}

/// [`MegaClient::fetch_actions`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ActionFetch {
    /// パケットの一束。
    Batch(RawActions),
    /// `sn` が古すぎて差分を出せない（`-6` ETOOMANY）。`f` から取り直す必要がある
    /// （SDK `handleScErrorInSuccessState`）。
    Resync,
}

/// ダウンロードの取得結果。
#[derive(Clone)]
pub struct DownloadTicket {
    /// 一時 URL（トークンを含む。Debug・ログに出さない）。
    pub url: String,
    pub size: u64,
}

impl std::fmt::Debug for DownloadTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadTicket")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// [`MegaClient::upload_chunk`] の応答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadChunkResponse {
    /// このチャンクは受理された。まだ続きがある。
    Continue,
    /// 最後のチャンクが受理され、アップロード完了トークン（`p` でノード化する `h`）が返った。
    Completed(String),
}

/// MEGA API のクライアント。
pub struct MegaClient {
    http: reqwest::Client,
    api_base: String,
    policy: RetryPolicy,
    /// 次の要求 `id` の連番（乱数始点）。
    seq: AtomicU64,
    session: RwLock<Option<MegaSession>>,
}

impl std::fmt::Debug for MegaClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MegaClient")
            .field("api_base", &self.api_base)
            .field("logged_in", &self.session().is_some())
            .finish_non_exhaustive()
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<()> {
    if is_cancelled(cancel) {
        Err(AppError::OperationCancelled)
    } else {
        Ok(())
    }
}

/// キャンセル旗を見ながら待つ。
async fn sleep_cancellable(duration: Duration, cancel: Option<&AtomicBool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + duration;
    loop {
        check_cancel(cancel)?;
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        tokio::time::sleep((deadline - now).min(CANCEL_POLL)).await;
    }
}

/// 未来の完了を待ちつつキャンセル旗を見る。旗が立ったら `OperationCancelled`。
async fn with_cancel<F: Future>(future: F, cancel: Option<&AtomicBool>) -> Result<F::Output> {
    let Some(cancel) = cancel else {
        return Ok(future.await);
    };
    let mut future = std::pin::pin!(future);
    loop {
        tokio::select! {
            out = &mut future => return Ok(out),
            _ = tokio::time::sleep(CANCEL_POLL) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
            }
        }
    }
}

/// 連番を 10 文字の a-z にする（SDK の `reqidCounter` と同じ字種・長さ）。
fn format_id(mut n: u64) -> String {
    let mut chars = [b'a'; 10];
    for slot in chars.iter_mut().rev() {
        *slot = b'a' + (n % 26) as u8;
        n /= 26;
    }
    chars.iter().map(|c| *c as char).collect()
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn expect_array16(bytes: Vec<u8>, what: &str) -> Result<[u8; 16]> {
    <[u8; 16]>::try_from(bytes.as_slice()).map_err(|_| invalid(format!("{what} is not 16 bytes")))
}

impl MegaClient {
    /// クライアントを作る。`api_base` は本番なら [`MEGA_API_BASE`]（テストは mockito の URL）。
    pub fn new(api_base: String) -> Result<Self> {
        let http = http_client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            // リダイレクトは追わない。POST を 301/302 で辿ると GET に化けて操作が黙って失われる。
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                AppError::Io(std::io::Error::other(format!(
                    "failed to build the MEGA HTTP client: {e}"
                )))
            })?;
        let start: u64 = rand::random::<u64>() % SEQ_MODULUS;
        Ok(Self {
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            policy: RetryPolicy::default(),
            seq: AtomicU64::new(start),
            session: RwLock::new(None),
        })
    }

    /// 再送の方針を差し替える（テストで待ちを縮める）。
    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// 今の再送の方針。
    pub fn retry_policy(&self) -> RetryPolicy {
        self.policy
    }

    /// セッションを設定する（資格情報ストアから復元した直後など）。
    pub fn set_session(&self, session: MegaSession) {
        *self.session.write().unwrap_or_else(|e| e.into_inner()) = Some(session);
    }

    /// 現在のセッション（未ログインなら `None`）。
    pub fn session(&self) -> Option<MegaSession> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn clear_session(&self) {
        *self.session.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn current_sid(&self) -> Option<String> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.sid.clone())
    }

    fn next_id(&self) -> String {
        format_id(self.seq.fetch_add(1, Ordering::Relaxed) % SEQ_MODULUS)
    }

    // ─── API の送受信 ────────────────────────────────────────────────

    /// コマンドの配列を 1 要求で送り、コマンドごとの結果を返す（セッションがあれば `sid` を付ける）。
    ///
    /// リトライの規則は本モジュールの doc を参照。要求全体の失敗（`-3` / `-4` 以外の負数）は全コマンドの
    /// `Err` として配る。上限まで再送しても成功しなければ `Err(AppError)`。
    pub async fn api(
        &self,
        commands: Vec<Value>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<CommandResult>> {
        let sid = self.current_sid();
        self.post_commands(sid.as_deref(), &commands, cancel).await
    }

    /// コマンド 1 つ用。コマンドの失敗は [`AppError`] へ写像して返す（`context` は操作名）。
    pub async fn api_one(
        &self,
        command: Value,
        context: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value> {
        let mut results = self.api(vec![command], cancel).await?;
        match results.pop() {
            Some(Ok(value)) => Ok(value),
            Some(Err(code)) => Err(code.into_app_error(context)),
            None => Err(invalid(format!("{context}: empty response"))),
        }
    }

    async fn post_commands(
        &self,
        sid: Option<&str>,
        commands: &[Value],
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<CommandResult>> {
        let body = serde_json::to_string(commands)
            .map_err(|e| invalid(format!("cannot serialize the request: {e}")))?;
        // 再送でも同じ id・同じ本文を使う（冪等性）。
        let id = self.next_id();
        let mut url = format!("{}/cs?id={id}", self.api_base);
        if let Some(sid) = sid {
            url.push_str("&sid=");
            url.push_str(sid);
        }

        let mut hashcash_header: Option<String> = None;
        let mut hashcash_rounds = 0u32;
        let mut failures = 0u32;
        loop {
            check_cancel(cancel)?;
            let mut request = self
                .http
                .post(&url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone());
            if let Some(header) = hashcash_header.take() {
                request = request.header("X-Hashcash", header);
            }
            let exchange = async {
                let response = request.send().await?;
                let status = response.status();
                let hashcash = response
                    .headers()
                    .get("x-hashcash")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let text = response.text().await?;
                Ok::<_, reqwest::Error>((status, hashcash, text))
            };
            let (status, hashcash, text) = match with_cancel(exchange, cancel).await? {
                Ok(done) => done,
                Err(error) => {
                    // 接続失敗・タイムアウトなど。同じ id で再送すれば二重実行にならない。
                    failures += 1;
                    if failures >= self.policy.max_attempts {
                        return Err(map_reqwest_error(error, "MEGA request"));
                    }
                    sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                    continue;
                }
            };

            if status.as_u16() == 402 {
                let header = hashcash.ok_or_else(|| {
                    AppError::MegaError("HTTP 402 without an X-Hashcash challenge".to_string())
                })?;
                hashcash_rounds += 1;
                if hashcash_rounds > self.policy.max_hashcash_rounds {
                    return Err(AppError::MegaError(
                        "MEGA keeps requesting proof of work".to_string(),
                    ));
                }
                let challenge = hashcash::parse_challenge(&header)?;
                let nonce =
                    Self::solve_hashcash(&challenge, self.policy.hashcash_deadline, cancel).await?;
                hashcash_header = Some(hashcash::response_header(&challenge.token, &nonce));
                continue;
            }
            if status.as_u16() == 500 {
                failures += 1;
                if failures >= self.policy.max_attempts {
                    return Err(AppError::MegaError(format!(
                        "MEGA request: HTTP {status} (gave up after {failures} attempts)"
                    )));
                }
                sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                continue;
            }
            if !status.is_success() {
                return Err(map_http_status(status, None, "MEGA request"));
            }

            let value: Value = serde_json::from_str(text.trim())
                .map_err(|_| invalid("MEGA response is not JSON"))?;
            match value {
                Value::Number(number) => {
                    let code = number
                        .as_i64()
                        .ok_or_else(|| invalid("MEGA response is not an integer"))?;
                    match code {
                        -3 | -4 => {
                            failures += 1;
                            if failures >= self.policy.max_attempts {
                                return Err(map_api_error(code, "MEGA request"));
                            }
                            let mut wait = self.policy.backoff(failures);
                            if code == -4 {
                                wait = wait.max(self.policy.ratelimit_min);
                            }
                            sleep_cancellable(wait, cancel).await?;
                        }
                        c if c < 0 => {
                            return Ok(vec![Err(MegaApiError(c)); commands.len()]);
                        }
                        _ => return Err(invalid("MEGA response is a non-negative integer")),
                    }
                }
                Value::Array(items) => {
                    if items.len() != commands.len() {
                        return Err(invalid(format!(
                            "MEGA response has {} results for {} commands",
                            items.len(),
                            commands.len()
                        )));
                    }
                    return Ok(items
                        .into_iter()
                        .map(|item| match item.as_i64() {
                            Some(code) if code < 0 => Err(MegaApiError(code)),
                            _ => Ok(item),
                        })
                        .collect());
                }
                _ => return Err(invalid("MEGA response is neither an array nor an integer")),
            }
        }
    }

    /// PoW を別スレッドで解く。外側のキャンセル旗は 50ms ごとに探索側の旗へ写す。
    async fn solve_hashcash(
        challenge: &hashcash::Challenge,
        deadline: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<[u8; 4]> {
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let worker_flag = flag.clone();
        let challenge = challenge.clone();
        let handle = tokio::task::spawn_blocking(move || {
            hashcash::solve(&challenge, deadline, Some(worker_flag.as_ref()))
        });
        let mut handle = std::pin::pin!(handle);
        loop {
            tokio::select! {
                joined = &mut handle => {
                    return joined
                        .map_err(|e| AppError::Io(std::io::Error::other(format!("hashcash task: {e}"))))?;
                }
                _ = tokio::time::sleep(CANCEL_POLL) => {
                    if is_cancelled(cancel) {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    // ─── ログイン ────────────────────────────────────────────────────

    /// ログインする（SDK `MegaClient::login` / `login2` / `CommandPrelogin` / `CommandLogin`）。
    ///
    /// 1. `us0`（`user`）でアカウント版を得る（v1 / v2。v2 は `s` = salt）。
    /// 2. 鍵導出。v2: PBKDF2-SHA512（[`crypto::derive_v2`]）の前半 16 バイトがパスワード鍵、後半 16
    ///    バイトが `uh`。v1: `prepare_key_v1(utf8_to_a32_for_js(pw))` がパスワード鍵、
    ///    `stringhash64(小文字メール)` が `uh`。重い計算なので `spawn_blocking`。
    /// 3. `us`（`user`・`uh`・`sek` = 乱数 16 バイト・あれば `mfa`）。
    /// 4. 応答 `k` をパスワード鍵で ECB 復号 → マスター鍵。`csid` があれば `privk` をマスター鍵で ECB
    ///    復号 → RSA 秘密鍵 → `csid` を生復号して先頭 43 バイトが sid。sid の 16..27 バイト目は
    ///    ユーザーハンドルの base64url で、応答の `u` と**一致しなければエラー**（中間者が別アカウントの
    ///    セッションを差し込むのを防ぐ、SDK の照合）。`tsid` なら RSA 鍵対の無いアカウント: sid は
    ///    `tsid` そのもので、先頭 16 バイトをマスター鍵で ECB 暗号化した結果が末尾 16 バイトと一致すれば
    ///    パスワードが正しい（不一致は拒否）。
    ///
    /// 結果: `-9`（ENOENT）は [`LoginOutcome::Rejected`]。`-26`（EMFAREQUIRED）は **`mfa` を送って
    /// いなければ** [`LoginOutcome::MfaRequired`]、**送っていたら**（誤ったコード）`Rejected`。
    /// `-16`（凍結）などは `Err`。成功したらこのクライアントのセッションにも設定する。
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        mfa: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<LoginOutcome> {
        let email = email.trim().to_lowercase();

        // 1. us0
        let prelogin = self
            .post_commands(None, &[json!({"a": "us0", "user": email})], cancel)
            .await?
            .pop();
        let prelogin = match prelogin {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_ENOENT) => return Ok(LoginOutcome::Rejected),
            Some(Err(code)) => return Err(code.into_app_error("us0")),
            None => return Err(invalid("us0: empty response")),
        };
        let version = prelogin.get("v").and_then(Value::as_i64).unwrap_or(0);
        let salt = match version {
            1 => Vec::new(),
            2 => {
                let salt = str_field(&prelogin, "s").ok_or_else(|| invalid("us0: no salt"))?;
                b64_decode(salt)?
            }
            _ => {
                return Err(invalid(format!(
                    "us0: unsupported account version {version}"
                )));
            }
        };

        // 2. 鍵導出
        let (password_key, uh) = {
            let (password, email) = (password.to_string(), email.clone());
            tokio::task::spawn_blocking(move || {
                derive_login_keys(version, &password, &email, &salt)
            })
            .await
            .map_err(|e| AppError::Io(std::io::Error::other(format!("key derivation task: {e}"))))?
        };

        // 3. us
        let sek: [u8; 16] = rand::random();
        let mut command = json!({
            "a": "us",
            "user": email,
            "uh": b64_encode(&uh),
            "sek": b64_encode(&sek),
        });
        if let Some(code) = mfa {
            command["mfa"] = Value::String(code.to_string());
        }
        let response = self.post_commands(None, &[command], cancel).await?.pop();
        let response = match response {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_ENOENT) => return Ok(LoginOutcome::Rejected),
            Some(Err(code)) if code.is(API_EMFAREQUIRED) => {
                return Ok(if mfa.is_none() {
                    LoginOutcome::MfaRequired
                } else {
                    // 誤った 2FA コード。
                    LoginOutcome::Rejected
                });
            }
            Some(Err(code)) => return Err(code.into_app_error("us")),
            None => return Err(invalid("us: empty response")),
        };

        // 4. 応答の解釈
        let encrypted_master = expect_array16(
            b64_decode(str_field(&response, "k").ok_or_else(|| invalid("us: no k"))?)?,
            "k",
        )?;
        let user_handle = str_field(&response, "u")
            .ok_or_else(|| invalid("us: no u"))?
            .to_string();
        let mut master_key = encrypted_master;
        aes_ecb_decrypt(&password_key, &mut master_key)?;
        let response_sek = match str_field(&response, "sek") {
            Some(text) => Some(expect_array16(b64_decode(text)?, "sek")?),
            None => None,
        };

        let (sid_raw, rsa) = if let Some(tsid) = str_field(&response, "tsid") {
            let sid_raw = b64_decode(tsid)?;
            if !check_tsid(&master_key, &sid_raw) {
                return Ok(LoginOutcome::Rejected);
            }
            (sid_raw, None)
        } else {
            let privk =
                b64_decode(str_field(&response, "privk").ok_or_else(|| invalid("us: no privk"))?)?;
            if privk.len() < 256 {
                return Err(invalid("us: privk is too short"));
            }
            let mut privk = privk;
            aes_ecb_decrypt(&master_key, &mut privk)?;
            let Ok(rsa) = parse_rsa_private_key(&privk) else {
                // マスター鍵が違えば（＝パスワードが違えば）ここで壊れた鍵になる。
                return Ok(LoginOutcome::Rejected);
            };
            let csid =
                b64_decode(str_field(&response, "csid").ok_or_else(|| invalid("us: no csid"))?)?;
            if csid.len() < 32 {
                return Err(invalid("us: csid is too short"));
            }
            let decrypted = rsa_raw_decrypt_csid(&rsa, &csid)?;
            let sid = sid_from_csid(&decrypted)?;
            if !sid_matches_user(&sid, &user_handle) {
                return Err(invalid("us: the session does not belong to the user"));
            }
            (sid.to_vec(), Some(rsa))
        };
        if sid_raw.len() != SID_LEN {
            return Err(invalid("us: unexpected sid length"));
        }

        let session = MegaSession {
            sid: b64_encode(&sid_raw),
            master_key,
            user_handle,
            rsa,
            session_key: response_sek,
        };
        self.set_session(session.clone());
        Ok(LoginOutcome::LoggedIn(session))
    }

    /// 保存済みのバイト列（[`MegaSession::to_blob`]）からセッションを再開する
    /// （SDK `MegaClient::login(string session)` + `CommandLogin` の `checksession`）。
    ///
    /// 手順: 先頭が `0x01` の 60 バイト（v1）なら `ECB(sek, master)` と `sid`、59 バイトなら旧形式
    /// （`master || sid`）。`sid` を URL に付け、**新しい乱数の `sek`** だけを付けた `us`（`user` / `uh`
    /// 無し）を送る。応答の `sek`（ログイン時にサーバーが保持したもの）で v1 の `ECB(sek, master)` を
    /// 復号するとマスター鍵が戻る。応答の `privk` はそのマスター鍵で復号して RSA 秘密鍵にする
    /// （`tsid` の場合は RSA 無しで、マスター鍵の検証だけ行う）。`u` がユーザーハンドル。
    ///
    /// `-15`（ESID）はセッションが失効している: `AppError::Unauthorized`（再ログインが要る）。
    pub async fn resume_session(
        &self,
        blob: &[u8],
        cancel: Option<&AtomicBool>,
    ) -> Result<MegaSession> {
        let (version, rest) = match blob.len() {
            n if n == 1 + 16 + SID_LEN => {
                if blob[0] != 1 {
                    return Err(invalid("unsupported session blob version"));
                }
                (1, &blob[1..])
            }
            n if n == 16 + SID_LEN => (0, blob),
            _ => return Err(invalid("unrecognized session blob")),
        };
        let (stored_master, sid_raw) = rest.split_at(16);
        let sid = b64_encode(sid_raw);

        let new_sek: [u8; 16] = rand::random();
        let response = self
            .post_commands(
                Some(&sid),
                &[json!({"a": "us", "sek": b64_encode(&new_sek)})],
                cancel,
            )
            .await?
            .pop();
        let response = match response {
            Some(Ok(value)) => value,
            Some(Err(code)) => return Err(code.into_app_error("us")),
            None => return Err(invalid("us: empty response")),
        };

        let response_sek = match str_field(&response, "sek") {
            Some(text) => Some(expect_array16(b64_decode(text)?, "sek")?),
            None => None,
        };
        let mut master_key = expect_array16(stored_master.to_vec(), "stored master key")?;
        let session_key = if version == 1 {
            let sek = response_sek.ok_or_else(|| invalid("us: no sek in the resume response"))?;
            aes_ecb_decrypt(&sek, &mut master_key)?;
            Some(sek)
        } else {
            response_sek
        };

        let user_handle = str_field(&response, "u")
            .ok_or_else(|| invalid("us: no u"))?
            .to_string();
        let rsa = if let Some(tsid) = str_field(&response, "tsid") {
            if !check_tsid(&master_key, &b64_decode(tsid)?) {
                return Err(AppError::Unauthorized);
            }
            None
        } else if let Some(privk) = str_field(&response, "privk") {
            let mut privk = b64_decode(privk)?;
            if privk.len() < 256 {
                None
            } else {
                aes_ecb_decrypt(&master_key, &mut privk)?;
                // 壊れた鍵＝保存したマスター鍵が合っていない（セッションが古い）。
                Some(parse_rsa_private_key(&privk).map_err(|_| AppError::Unauthorized)?)
            }
        } else {
            None
        };

        let session = MegaSession {
            sid,
            master_key,
            user_handle,
            rsa,
            session_key,
        };
        self.set_session(session.clone());
        Ok(session)
    }

    /// ログアウトする（`sml`）。成功（またはセッションが既に無効＝`-15`）でこのクライアントの
    /// セッションを消す。
    pub async fn logout(&self, cancel: Option<&AtomicBool>) -> Result<()> {
        match self.api_one(json!({"a": "sml"}), "sml", cancel).await {
            Ok(_) | Err(AppError::Unauthorized) => {
                self.clear_session();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    // ─── ノード ──────────────────────────────────────────────────────

    /// ノードツリー全体を取得する（`f`: `c` = 1, `r` = 1）。`ca` = 1 は付けない: サーバー側の
    /// キャッシュを許す引数で、直前に作ったノードが載らない古いツリーが返る（実測）。
    pub async fn fetch_nodes(&self, cancel: Option<&AtomicBool>) -> Result<RawFetch> {
        let response = self
            .api_one(json!({"a": "f", "c": 1, "r": 1}), "f", cancel)
            .await?;
        let nodes = response
            .get("f")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("f: no node list"))?
            .iter()
            .filter_map(RawNode::from_value)
            .collect();
        let sn = str_field(&response, "sn").unwrap_or_default().to_string();
        Ok(RawFetch { nodes, sn })
    }

    /// `sn` より後のアクションパケットを取る（`POST {base}/sc?sn=<sn>&sid=<sid>`、本文は空。#2757）。
    ///
    /// SDK（`MegaClient::exec` の sc 送出・`procsc`）と同じく、応答は `{"a": [...], "sn": ..,
    /// "w": .., "ir": 1}` の形のオブジェクト。負数 1 つの応答は: `-6`（ETOOMANY＝`sn` が古すぎる）は
    /// [`ActionFetch::Resync`]、`-3` / `-4`・HTTP 500・接続失敗は `cs` と同じ方針で再送、
    /// それ以外は [`map_api_error`]（`-15` は `Unauthorized`）。PoW（402）は sc では求められない
    /// （SDK の sc 経路に処理が無い）ので、来たら失敗にする。
    pub async fn fetch_actions(
        &self,
        sn: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<ActionFetch> {
        let sid = self.current_sid().ok_or(AppError::Unauthorized)?;
        let url = format!("{}/sc?sn={sn}&sid={sid}", self.api_base);
        let mut failures = 0u32;
        loop {
            check_cancel(cancel)?;
            let request = self
                .http
                .post(&url)
                .header(CONTENT_TYPE, "application/json");
            let exchange = async {
                let response = request.send().await?;
                let status = response.status();
                let text = response.text().await?;
                Ok::<_, reqwest::Error>((status, text))
            };
            let (status, text) = match with_cancel(exchange, cancel).await? {
                Ok(done) => done,
                Err(error) => {
                    failures += 1;
                    if failures >= self.policy.max_attempts {
                        return Err(map_reqwest_error(error, "MEGA sc"));
                    }
                    sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                    continue;
                }
            };
            if status.as_u16() == 500 {
                failures += 1;
                if failures >= self.policy.max_attempts {
                    return Err(AppError::MegaError(format!(
                        "MEGA sc: HTTP {status} (gave up after {failures} attempts)"
                    )));
                }
                sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                continue;
            }
            if !status.is_success() {
                return Err(map_http_status(status, None, "MEGA sc"));
            }
            let value: Value = serde_json::from_str(text.trim())
                .map_err(|_| invalid("sc: response is not JSON"))?;
            match value {
                Value::Number(number) => {
                    let code = number
                        .as_i64()
                        .ok_or_else(|| invalid("sc: response is not an integer"))?;
                    match code {
                        API_ETOOMANY => return Ok(ActionFetch::Resync),
                        API_EAGAIN | API_ERATELIMIT => {
                            failures += 1;
                            if failures >= self.policy.max_attempts {
                                return Err(map_api_error(code, "sc"));
                            }
                            let mut wait = self.policy.backoff(failures);
                            if code == API_ERATELIMIT {
                                wait = wait.max(self.policy.ratelimit_min);
                            }
                            sleep_cancellable(wait, cancel).await?;
                        }
                        c if c < 0 => return Err(map_api_error(c, "sc")),
                        _ => return Err(invalid("sc: response is a non-negative integer")),
                    }
                }
                Value::Object(_) => {
                    let packets = match value.get("a") {
                        None | Some(Value::Null) => Vec::new(),
                        Some(Value::Array(items)) => items.clone(),
                        Some(_) => return Err(invalid("sc: `a` is not an array")),
                    };
                    return Ok(ActionFetch::Batch(RawActions {
                        packets,
                        sn: str_field(&value, "sn").map(str::to_string),
                        wait_url: str_field(&value, "w").map(str::to_string),
                        incomplete: value.get("ir").and_then(Value::as_i64) == Some(1),
                    }));
                }
                _ => return Err(invalid("sc: response is neither an object nor an integer")),
            }
        }
    }

    /// ダウンロード URL を得る（`g`: `g` = 1, `n`, `ssl` = 2。`v` は付けない＝URL 1 本）。
    ///
    /// 応答の `e` が `-17`（EOVERQUOTA）なら**転送クォータ超過**で、`tl`（残り秒数）を文言に載せる
    /// （SDK `CommandDirectRead::procresult`）。`d`（凍結）は EBLOCKED。
    pub async fn download_url(
        &self,
        handle: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<DownloadTicket> {
        let command = json!({"a": "g", "g": 1, "n": handle, "ssl": 2});
        let response = match self.api(vec![command], cancel).await?.pop() {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_EOVERQUOTA) => {
                return Err(transfer_quota_error("g", None));
            }
            Some(Err(code)) => return Err(code.into_app_error("g")),
            None => return Err(invalid("g: empty response")),
        };
        if let Some(code) = response.get("e").and_then(Value::as_i64)
            && code < 0
        {
            if code == API_EOVERQUOTA {
                let time_left = response.get("tl").and_then(Value::as_u64);
                return Err(transfer_quota_error("g", time_left));
            }
            return Err(map_api_error(code, "g"));
        }
        if response.get("d").is_some() {
            return Err(map_api_error(super::error::API_EBLOCKED, "g"));
        }
        let url = str_field(&response, "g")
            .ok_or_else(|| invalid("g: no download URL"))?
            .to_string();
        let size = response.get("s").and_then(Value::as_u64).unwrap_or(0);
        Ok(DownloadTicket { url, size })
    }

    /// アップロード URL を得る（`u`: `s`, `ssl` = 2）。
    pub async fn upload_url(&self, size: u64, cancel: Option<&AtomicBool>) -> Result<String> {
        let response = self
            .api_one(json!({"a": "u", "s": size, "ssl": 2}), "u", cancel)
            .await?;
        str_field(&response, "p")
            .map(str::to_string)
            .ok_or_else(|| invalid("u: no upload URL"))
    }

    /// ノードを作る（`p`: `t`, `n`, `sm` = 1）。`v` = 4 は付けない: 応答が `{"e":[],"fh":[]}` の形に
    /// なり新ノードが返らない（実測）。`nodes` は SDK の `n` 配列の要素
    /// （`h` = アップロードトークン / `t` / `a` / `k` …）で、組み立ては呼び出し側。応答 `f` の
    /// 新ノードを返す。`e`（ノードごとの失敗。配列 `[-9]` または疎なオブジェクト `{"1":-9}`）に
    /// 負数があれば、最初のものをエラーにする。
    pub async fn put_nodes(
        &self,
        parent: &str,
        nodes: Vec<Value>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<RawNode>> {
        let command = json!({"a": "p", "t": parent, "n": nodes, "sm": 1});
        let response = self.api_one(command, "p", cancel).await?;
        if let Some(errors) = response.get("e") {
            let first = match errors {
                Value::Array(items) => items.iter().filter_map(Value::as_i64).find(|c| *c < 0),
                Value::Object(map) => map.values().filter_map(Value::as_i64).find(|c| *c < 0),
                _ => None,
            };
            if let Some(code) = first {
                return Err(map_api_error(code, "p"));
            }
        }
        Ok(response
            .get("f")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(RawNode::from_value).collect())
            .unwrap_or_default())
    }

    /// ノードを移動する（`m`）。
    pub async fn move_node(
        &self,
        handle: &str,
        new_parent: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        self.api_one(json!({"a": "m", "n": handle, "t": new_parent}), "m", cancel)
            .await
            .map(|_| ())
    }

    /// ノードを削除する（`d`）。
    pub async fn delete_node(&self, handle: &str, cancel: Option<&AtomicBool>) -> Result<()> {
        self.api_one(json!({"a": "d", "n": handle}), "d", cancel)
            .await
            .map(|_| ())
    }

    /// ノードの属性を差し替える（`a`: `n`, `at` = 暗号化した属性の base64url）。
    pub async fn set_node_attributes(
        &self,
        handle: &str,
        attributes_b64: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        self.api_one(
            json!({"a": "a", "n": handle, "at": attributes_b64}),
            "a",
            cancel,
        )
        .await
        .map(|_| ())
    }

    // ─── 転送用の生 HTTP（M3 の transfer.rs が使う） ──────────────────

    /// ダウンロード URL の範囲取得（`GET <url>/<start>-<end>`、`end` を含む）を組み立てる（送らない）。
    /// 共通のストリーミング部品（`spawn_streaming_download`）へ渡すための形で、検査（509 の転送
    /// クォータ・429 の再送）は受け取った側（`transfer::open_reader`）が行う。**URL にトークンが
    /// 載るのでログに出さない**。
    pub fn download_request(
        &self,
        url: &str,
        start: u64,
        end_inclusive: u64,
    ) -> reqwest::RequestBuilder {
        self.http.get(format!(
            "{}/{start}-{end_inclusive}",
            url.trim_end_matches('/')
        ))
    }

    /// アップロード URL へチャンクを送る（`POST <url>/<offset>`。`?d=` は付けない）。
    ///
    /// 応答本文: 空または `0` → [`UploadChunkResponse::Continue`]、base64url のトークン（SDK では 36
    /// 文字）→ [`UploadChunkResponse::Completed`]、負数 → API エラー。
    pub async fn upload_chunk(
        &self,
        url: &str,
        offset: u64,
        body: Vec<u8>,
    ) -> Result<UploadChunkResponse> {
        let target = format!("{}/{offset}", url.trim_end_matches('/'));
        let response = self
            .http
            .post(&target)
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, "MEGA upload"))?;
        let status = response.status();
        let time_left = response
            .headers()
            .get("x-mega-time-left")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let text = response
            .text()
            .await
            .map_err(|e| map_reqwest_error(e, "MEGA upload"))?;
        if !status.is_success() {
            return Err(map_http_status(status, time_left, "MEGA upload"));
        }
        parse_upload_response(text.trim())
    }
}

/// アップロード応答本文の解釈。
fn parse_upload_response(text: &str) -> Result<UploadChunkResponse> {
    if text.is_empty() || text == "0" {
        return Ok(UploadChunkResponse::Continue);
    }
    if let Ok(code) = text.parse::<i64>() {
        return if code < 0 {
            Err(map_api_error(code, "MEGA upload"))
        } else {
            Err(invalid("MEGA upload: unexpected numeric response"))
        };
    }
    let is_token = (20..=100).contains(&text.len())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if is_token {
        Ok(UploadChunkResponse::Completed(text.to_string()))
    } else {
        Err(invalid("MEGA upload: unrecognized response"))
    }
}

/// ログイン用の鍵を導出する。戻り値は `(パスワード鍵, uh の素材)`。
fn derive_login_keys(
    version: i64,
    password: &str,
    email_lower: &str,
    salt: &[u8],
) -> ([u8; 16], Vec<u8>) {
    if version == 2 {
        let (key, hash) = crypto::derive_v2(password.as_bytes(), salt);
        (key, hash.to_vec())
    } else {
        let key = prepare_key_v1(&utf8_to_a32_for_js(password));
        let hash = stringhash64(email_lower, &key);
        (key, hash.to_vec())
    }
}

/// `tsid`（RSA 鍵対の無いアカウントのセッション）の検証（SDK `checktsid`）: 先頭 16 バイトを
/// マスター鍵で ECB 暗号化した結果が末尾 16 バイトと一致する。
fn check_tsid(master_key: &[u8; 16], sid: &[u8]) -> bool {
    if sid.len() != SID_LEN {
        return false;
    }
    let mut head = [0u8; 16];
    head.copy_from_slice(&sid[..16]);
    if aes_ecb_encrypt(master_key, &mut head).is_err() {
        return false;
    }
    head == sid[SID_LEN - 16..]
}

/// sid の 16..27 バイト目（ユーザーハンドルの base64url 11 文字）が `u` と一致するか。
fn sid_matches_user(sid: &[u8; SID_LEN], user_handle: &str) -> bool {
    let Ok(embedded) = std::str::from_utf8(&sid[16..27]) else {
        return false;
    };
    match (b64_decode(embedded), b64_decode(user_handle)) {
        (Ok(a), Ok(b)) => a.len() == 8 && a == b,
        _ => false,
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
