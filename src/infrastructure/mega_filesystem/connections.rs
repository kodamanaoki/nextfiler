//! MEGA 接続の共有ホルダー（#2536）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`MegaFileSystem`] の取得）と
//! 接続プロファイル／資格情報の永続化を集約する。Seafile の
//! [`SeafileConnections`](crate::infrastructure::seafile_filesystem::SeafileConnections) と同型。
//!
//! # エンドポイント同一性
//!
//! **ホスト固定（`mega.nz`）＋ログイン名**で識別する。ログイン名は MEGA のログイン名（メール
//! アドレス。大小を区別しないので小文字に正規化する）。同じ端末で複数アカウントを同時に使えるよう
//! identity に含める。
//!
//! # 保存するのはセッションだけ
//!
//! 永続化・キャッシュに載る資格情報は [`Credential::MegaSession`] のみ。パスワードは
//! [`login`](MegaConnections::login) の引数として通り過ぎるだけで、`register` には型として渡らない。
//!
//! **Seafile と違い、接続の削除でサーバー側のセッションを閉じる（`sml`）。** Seafile のトークンは
//! 利用者ごとに 1 本で何度ログインしても同じ値になるため、失効させると他クライアントまで
//! ログアウトされる。MEGA のセッションはログインごとに別物なので、閉じても他に影響しない。
//! 閉じる通信は**バックグラウンドのスレッドで行い、結果を待たない**（接続の管理ダイアログ＝UI
//! スレッドから呼ばれるため。オフラインでも削除は即座に終わる）。失敗しても削除は続ける
//! （ベストエフォート）。
//!
//! # 解決では通信しない
//!
//! [`resolve`](MegaConnections::resolve) はスキームの解決（UI スレッド）から呼ばれるので、保存済み
//! セッションを**再開せずに**持つ FS を返す（[`MegaFileSystem::with_pending_session`]）。再開は
//! 最初の操作（ワーカースレッド）で行う。SFTP / Seafile の解決もクライアントを組むだけで通信しない。
//!
//! # 失効したセッション
//!
//! 再開が `Unauthorized` で失敗しても、保存済みの資格情報は**消さない**（Seafile も失効したトークンを
//! 自動では消さない）。一時的な失敗で資格情報を失わないためで、利用者が再ログインして
//! [`register`](MegaConnections::register) すれば上書きされる。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::mega_filesystem::client::{
    LoginOutcome as ClientLoginOutcome, MEGA_API_BASE, MegaClient, MegaSession, RetryPolicy,
};
use crate::infrastructure::mega_filesystem::crypto::{b64_decode, b64_encode};
use crate::infrastructure::mega_filesystem::filesystem::MegaFileSystem;
use crate::infrastructure::mega_filesystem::repository::MegaConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// 接続プロファイルのスキーム名。
pub(crate) const MEGA_SCHEME: &str = "mega";
/// ホストは固定（利用者が選べるサーバーは無い）。
pub(crate) const MEGA_HOST: &str = "mega.nz";

/// ログイン名の正規形（前後の空白を除いて小文字）。MEGA はログイン名の大小を区別しない
/// （[`MegaClient::login`] も同じ正規化をしてからサーバーへ送る）。
fn normalize_login(login: &str) -> String {
    login.trim().to_lowercase()
}

/// ログイン名から MEGA のエンドポイントプロファイルを組み立てる。
///
/// ログイン名を **`username` と `path` の両方**に入れる。`username` は表示・resolve の照合に使う
/// 正規化済みの名前。`path` は [`ConnectionProfile::credential_key`] が `scheme/host/port/path` からしか
/// キーを作らないため——ここに入れないと、別アカウントが**同じ DPAPI ファイルを奪い合う**。
///
/// `path` には生のログイン名でなく、**可逆で英数字だけの符号化**（`u` + UTF-8 の小文字 hex）を入れる。
/// `credential_key` は英数字と `-` 以外を `_` に潰すので、生のまま入れると `a.b@x` と `a_b@x`
/// （`a+b@x` も）が同じキーになり、片方の登録がもう片方のセッションを上書きして別人の FS が返る。
///
/// MEGA の接続 identity を決める**単一ソース**。接続管理 UI は編集で接続先が置き換わったかを
/// [`ConnectionProfile::same_endpoint`] で判定するため、ここから作ったプロファイルを使う。
pub fn endpoint_profile(login: &str) -> ConnectionProfile {
    let login = normalize_login(login);
    ConnectionProfile {
        scheme: MEGA_SCHEME.to_string(),
        host: MEGA_HOST.to_string(),
        port: None,
        path: (!login.is_empty()).then(|| format!("u{}", hex::encode(login.as_bytes()))),
        username: (!login.is_empty()).then_some(login),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// [`MegaConnections::login`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum LoginOutcome {
    /// ログイン成功。保存用の資格情報（[`Credential::MegaSession`]）。
    LoggedIn(Credential),
    /// 2FA が有効で、ワンタイムコードが必要。
    MfaRequired,
}

/// ログイン済みのセッションを保存用の資格情報にする。マスター鍵は `ECB(セッション鍵, マスター鍵)` の
/// 形でしか入らない（[`MegaSession::to_blob`]）。
fn session_credential(login: &str, session: &MegaSession) -> Credential {
    Credential::MegaSession {
        username: normalize_login(login),
        session: b64_encode(&session.to_blob()),
    }
}

/// MEGA 接続の共有ホルダー。
pub struct MegaConnections {
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: MegaConnectionRepository,
    /// エンドポイント（`credential_key`）→ 生成済みの [`MegaFileSystem`] のキャッシュ。
    cache: RwLock<HashMap<String, Arc<MegaFileSystem>>>,
    /// API のエンドポイント（本番は [`MEGA_API_BASE`]。テストは mockito の URL）。
    api_base: String,
    /// 直近の `forget` が起こしたセッションを閉じるスレッド（テストが完了を待つため）。
    #[cfg(test)]
    last_close: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for MegaConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaConnections {
    /// 既定パスのリポジトリでホルダーを構築する。
    pub fn new() -> Self {
        Self {
            repository: MegaConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
            api_base: MEGA_API_BASE.to_string(),
            #[cfg(test)]
            last_close: std::sync::Mutex::new(None),
        }
    }

    /// テスト用: 既定パスのホルダーを `Arc` で返す（配線テストのダミー用）。
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// テスト用: 一時パスのリポジトリと API のエンドポイントを注入して構築する（実データ・実サーバーに
    /// 触れない）。
    #[cfg(test)]
    pub(super) fn with_repository(repository: MegaConnectionRepository, api_base: String) -> Self {
        Self {
            repository,
            cache: RwLock::new(HashMap::new()),
            api_base,
            last_close: std::sync::Mutex::new(None),
        }
    }

    fn new_client(&self) -> Result<MegaClient, AppError> {
        MegaClient::new(self.api_base.clone())
    }

    /// ログイン名とパスワード（と任意のワンタイムコード）でログインし、保存用の資格情報を得る。
    ///
    /// 2FA が有効でコードが無いときは [`LoginOutcome::MfaRequired`] を返す（呼び出し側がコード欄を
    /// 出して再度呼ぶ）。資格情報・コードの拒否は [`AppError::AuthenticationError`]。
    pub fn login(
        &self,
        email: &str,
        password: &str,
        mfa: Option<&str>,
    ) -> Result<LoginOutcome, AppError> {
        // 接続ダイアログ（UI スレッド）から同期で呼ばれるので、待ちの上限を締めた方針で送る。
        let client = self
            .new_client()?
            .with_retry_policy(RetryPolicy::interactive());
        match block_on_async(client.login(email, password, mfa, None))?? {
            ClientLoginOutcome::LoggedIn(session) => {
                Ok(LoginOutcome::LoggedIn(session_credential(email, &session)))
            }
            ClientLoginOutcome::MfaRequired => Ok(LoginOutcome::MfaRequired),
            ClientLoginOutcome::Rejected => Err(AppError::AuthenticationError(
                "MEGA rejected the email address, the password, or the two-factor code"
                    .to_string()
                    .into(),
            )),
        }
    }

    /// 保存したセッションから [`MegaFileSystem`] を組み立てる。
    ///
    /// `validate` が真なら**ここで再開して確かめる**（`us` を 1 往復。失効していれば
    /// [`AppError::Unauthorized`]）。偽なら再開せずに持ち、最初の操作で再開させる（モジュール doc の
    /// 「解決では通信しない」）。`MegaSession` 以外の資格情報は未設定扱い。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        validate: bool,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        let Some(Credential::MegaSession { username, session }) = credential else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };
        let blob = b64_decode(session)?;
        let login = profile.username.clone().unwrap_or_else(|| username.clone());
        if !validate {
            let client = self.new_client()?;
            return Ok(Arc::new(MegaFileSystem::with_pending_session(
                Arc::new(client),
                login,
                blob,
            )));
        }
        // 確かめは待ちの上限を締めた使い捨てのクライアントで行い、FS には**既定の方針**の
        // クライアントへセッションを渡す（対話用の方針がワーカーの転送にまで残らないように）。
        let probe = self
            .new_client()?
            .with_retry_policy(RetryPolicy::interactive());
        let session = block_on_async(probe.resume_session(&blob, None))??;
        let client = self.new_client()?;
        client.set_session(session);
        Ok(Arc::new(MegaFileSystem::new(Arc::new(client), login)))
    }

    /// 接続の確立後に呼ぶ: プロファイル（＋任意でセッション）を永続化し、[`MegaFileSystem`] を
    /// 生成してキャッシュし、それを返す。
    ///
    /// `profile` は [`endpoint_profile`] で作ったもの。`credential` は [`Credential::MegaSession`]
    /// でなければならない（パスワードはここへ渡らない）。**永続化の前にセッションを再開して確かめる**
    /// ので、失効・破損したセッションでは何も保存・キャッシュしない。`save` が偽なら**以前保存した
    /// セッションファイルを削除する**（「保存しない」は状態の宣言で、残すと編集でチェックを外しても
    /// 古いセッションで自動再接続できてしまう）。
    ///
    /// 同じログイン名の FS が既にキャッシュにあり失効していなければ、**それを返して置き換えない**
    /// （#2885）。他の接続ホルダーは登録内容（[`Registration`]）が同じときだけ置き換えないが、MEGA は
    /// ログインのたびに別のセッションになるので、資格情報まで比べると接続管理の「編集」を何も
    /// 変えずに閉じただけでも置き換わり、旧インスタンスを握る実行中のジョブが次のファイルで
    /// `FileSystemRetired` になる。ログイン名はキーに入っているので、同じキーで変わりうるのは
    /// セッションだけ。保つインスタンスへは**確かめたばかりの新しいセッションを差し込む**
    /// （[`MegaFileSystem::adopt_session`]）——旧セッションがまだ再開されていない・サーバー側で
    /// 失効に気づかれないまま死んでいる場合でも、再ログイン 1 回で直り、保存したセッションと
    /// 使うセッションが揃う。失効と分かっている FS（[`MegaFileSystem::is_session_expired`]）だけは
    /// 置き換えて無効化する。旧セッションはサーバー側で閉じない（置き換えたときと同じ）。
    ///
    /// [`Registration`]: crate::infrastructure::connection_filesystem::Registration
    pub fn register(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
        save: bool,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        // 先に FS を組み立てて種別と有効性を検査し、不正なら何も永続化しない。接続ダイアログの
        // 直後（利用者がログインを待っている）なので、ここでは再開して確かめる。
        let fs = self.build_fs(profile, Some(&credential), true)?;
        let mut profile = profile.clone();
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        // 確かめと挿入は 1 つのロックの中で行う（間に `resolve` が挿入した FS を黙って
        // retire しない）。
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&key)
            && !cached.is_session_expired()
            && let Some(session) = fs.client().session()
        {
            cached.adopt_session(session);
            return Ok(cached.clone());
        }
        let replaced = cache.insert(key, fs.clone());
        drop(cache);
        if let Some(old) = replaced {
            // 置き換えられた旧インスタンス（失効済み）は無効化する。
            old.retire();
        }
        Ok(fs)
    }

    /// 保存済み接続プロファイルの一覧を返す。
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    fn cached(&self, key: &str) -> Option<Arc<MegaFileSystem>> {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    /// ログイン名の [`MegaFileSystem`] を解決する。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済みプロファイル／セッションから、
    /// **再開せずに**持つ FS を作る（通信しない。再開は最初の操作）。プロファイルが未保存、または
    /// セッションが無い（保存しない選択・復号失敗・`MegaSession` 以外）なら
    /// [`AppError::ConnectionNotRegistered`]。
    ///
    /// キャッシュの FS が**最初の操作で失効と分かっていた**（[`MegaFileSystem::is_session_expired`]）
    /// なら、キャッシュから外して無効化し [`AppError::Unauthorized`] を返す（通信しない）。アドレスバー
    /// はこれを「未接続」と読んで接続ダイアログへ案内する。資格情報は消さない（モジュール doc 参照）。
    ///
    /// `login` が空のときは、登録済みの接続が**ちょうど 1 つ**ならそれを使う。複数あるときは黙って
    /// 先頭を選ばず曖昧として扱う。
    pub fn resolve(&self, login: &str) -> Result<Arc<MegaFileSystem>, AppError> {
        let login = normalize_login(login);
        if !login.is_empty() {
            let key = endpoint_profile(&login).credential_key();
            if let Some(fs) = self.cached(&key) {
                return self.unless_expired(&key, fs);
            }
        }

        let profile = select_profile(self.repository.load_all(), &login)?;

        // login 空で 1 件に絞れた場合も、そのプロファイルのキャッシュを見る。
        let key = profile.credential_key();
        if let Some(fs) = self.cached(&key) {
            return self.unless_expired(&key, fs);
        }

        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };

        let fs = self.build_fs(&profile, Some(&credential), false)?;
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        // 作っている間に別のスレッドが先に登録していたら、そちらを採る（二重に持たない）。
        if let Some(existing) = cache.get(&key) {
            return Ok(existing.clone());
        }
        cache.insert(key, fs.clone());
        Ok(fs)
    }

    /// キャッシュの FS が失効と分かっていれば外して無効化し、`Unauthorized` を返す。
    fn unless_expired(
        &self,
        key: &str,
        fs: Arc<MegaFileSystem>,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        if !fs.is_session_expired() {
            return Ok(fs);
        }
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if cache
            .get(key)
            .is_some_and(|cached| Arc::ptr_eq(cached, &fs))
        {
            cache.remove(key);
        }
        fs.retire();
        Err(AppError::Unauthorized)
    }

    /// サーバー側のセッションを閉じる（`sml`）。**ベストエフォート**: 失敗は記録して無視する。
    ///
    /// 通信は**バックグラウンドのスレッドで行い、待たない**（呼び出し元は UI スレッド）。閉じる材料
    /// （接続中ならその FS のクライアント、未接続なら保存済みのセッション）はここで同期に取り出す
    /// ——呼び出し側はこの直後に資格情報を消すので、スレッドの中で読むと間に合わない。保存が無い・
    /// 壊れているなら閉じる物が無いので何もしない。戻り値はテストが完了を待つためのもの。
    fn close_server_session(
        &self,
        profile: &ConnectionProfile,
        mounted: Option<&MegaFileSystem>,
    ) -> Option<std::thread::JoinHandle<()>> {
        let stored = || match self.repository.load_credential(profile) {
            Some(Credential::MegaSession { session, .. }) => b64_decode(&session).ok(),
            _ => None,
        };
        // 接続中でセッションが再開済みならそのクライアントで閉じる。未再開・未接続なら保存済みの
        // セッションを再開してから閉じる。
        let (client, blob) = match mounted {
            Some(fs) if fs.client().session().is_some() => (fs.client().clone(), None),
            Some(fs) => (fs.client().clone(), Some(stored()?)),
            None => (Arc::new(self.new_client().ok()?), Some(stored()?)),
        };
        let spawned = std::thread::Builder::new()
            .name("mega-close-session".to_string())
            .spawn(move || {
                if let Some(blob) = blob
                    && let Err(e) =
                        block_on_async(client.resume_session(&blob, None)).and_then(|r| r)
                {
                    log::debug!("MEGA: the stored session could not be resumed to close it: {e}");
                    return;
                }
                if let Err(e) = block_on_async(client.logout(None)).and_then(|r| r) {
                    log::warn!("MEGA: failed to close the session on the server (ignored): {e}");
                }
            });
        match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                log::warn!("MEGA: could not start closing the session (ignored): {e}");
                None
            }
        }
    }
}

/// `login`（空なら全件）に一致する保存済みプロファイルを 1 件に絞る。0 件は未登録、複数件は曖昧
/// （黙って先頭を選ばない）。
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    login: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == MEGA_SCHEME
                && p.host == MEGA_HOST
                && (login.is_empty() || p.username.as_deref() == Some(login))
        })
        .collect();
    let endpoint = format!("{MEGA_SCHEME}://{MEGA_HOST}");
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(AppError::ConnectionNotRegistered(endpoint)),
        count => Err(AppError::ConnectionAmbiguous { endpoint, count }),
    }
}

impl ConnectionRegistry for MegaConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        MegaConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&profile.credential_key())
    }

    /// キャッシュから外し、**外したインスタンスを無効化する**（#1593）。
    ///
    /// クライアントがセッションを保持しているため、キャッシュから外すだけでは配布済みの `Arc`
    /// （タブ・実行中ジョブ）が通信を続けられる。[`FileSystem::retire`] でそこも塞ぐ。保存済みの
    /// セッションは残し、サーバー側のセッションも閉じない（次の移動で再接続できる）。
    ///
    fn disconnect(&self, profile: &ConnectionProfile) {
        let removed = self
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&profile.credential_key());
        if let Some(fs) = removed {
            fs.retire();
        }
    }

    /// サーバー側のセッションを閉じ（ベストエフォート）、キャッシュから外して無効化し、資格情報
    /// → プロファイルの順に消す。資格情報の削除が失敗したらプロファイルは残したまま中断する
    /// （行だけ消えて孤児のセッションが残るのを避ける）。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let removed = self
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&profile.credential_key());
        // 閉じる材料は消す前に取り出す（通信はバックグラウンドで、待たない）。
        let closing = self.close_server_session(profile, removed.as_deref());
        #[cfg(test)]
        {
            *self.last_close.lock().unwrap_or_else(|e| e.into_inner()) = closing;
        }
        #[cfg(not(test))]
        drop(closing);
        if let Some(fs) = removed {
            fs.retire();
        }
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
