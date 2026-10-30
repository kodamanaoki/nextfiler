//! Seafile 接続の共有ホルダー（#2537）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`FileSystem`] の取得）と
//! 接続プロファイル／資格情報の永続化を集約する。S3 の
//! [`S3Connections`](crate::infrastructure::s3_filesystem::S3Connections) と同型で、HTTP のため
//! 接続プールは持たない。
//!
//! # エンドポイント同一性
//!
//! **(scheme, host, port, ユーザー)** で識別する。ユーザーは Seafile のログイン名（メール
//! アドレス）。同じサーバーを複数アカウントで同時に使えるようにするため identity に含める。
//!
//! # 保存するのはトークンだけ
//!
//! 永続化・キャッシュに載る資格情報は [`Credential::ApiToken`] のみ。パスワードは
//! [`login`](SeafileConnections::login) の引数として通り過ぎるだけで、`register` には型として
//! 渡らない。**接続の削除でもサーバー側のトークンは失効させない**: トークンは利用者ごとに
//! 1 本で何度ログインしても同じ値になる（実測）ため、失効させると同じ利用者の他クライアント
//! （デスクトップ同期クライアントなど）までログアウトされる。
//!
//! # TLS
//!
//! 証明書は Windows / rustls の通常の検証に委ねる。自己署名の HTTPS は対象外で、
//! 開発用途は平文 `seafilehttp://` を使う。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::connection_filesystem::{CachedFileSystem, Registration};
use crate::infrastructure::seafile_filesystem::client::{
    AuthTokenOutcome, SeafileClient, SeafileEndpoint,
};
use crate::infrastructure::seafile_filesystem::filesystem::SeafileFileSystem;
use crate::infrastructure::seafile_filesystem::repository::SeafileConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// `seafile://` / `seafilehttp://` のスキーム文字列を `secure` から返す。
pub(crate) fn scheme_str(secure: bool) -> &'static str {
    if secure { "seafile" } else { "seafilehttp" }
}

/// `secure` に応じた既定ポート（HTTPS 443 / HTTP 80）。
pub fn default_port(secure: bool) -> u16 {
    SeafileEndpoint::default_port(secure)
}

/// (secure, host, port, ユーザー) から Seafile のエンドポイントプロファイルを組み立てる。
///
/// ユーザーを **`username` と `path` の両方**に入れる。`username` は生のユーザー名で、表示・
/// resolve の照合に使う。`path` は [`ConnectionProfile::credential_key`] が
/// `scheme/host/port/path` からしかキーを作らないため——ここに入れないと、同じサーバーの別
/// アカウントが**同じ DPAPI ファイルを奪い合う**。
///
/// `path` には生のユーザー名でなく、**可逆で英数字だけの符号化**（`u` + UTF-8 の小文字 hex）を
/// 入れる。`credential_key` は英数字と `-` 以外を `_` に潰すので、生のまま入れると
/// `john.doe@corp` と `john_doe@corp`（`john+doe@corp` も）が同じキーになり、片方の登録が
/// もう片方のトークンを上書きし、resolve で別人の FS が返る。
///
/// Seafile の接続 identity を決める**単一ソース**。接続管理 UI は編集で接続先が置き換わったかを
/// [`ConnectionProfile::same_endpoint`] で判定するため、ここから作ったプロファイルを使う。
pub fn endpoint_profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: (!user.is_empty()).then(|| format!("u{}", hex::encode(user.as_bytes()))),
        username: (!user.is_empty()).then(|| user.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// [`SeafileConnections::login`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    /// ログイン成功。API トークン。
    Token(String),
    /// 2FA が有効で、ワンタイムコードが必要。
    OtpRequired,
}

/// 保存済み／登録済みの資格情報から API トークンを取り出す。`ApiToken` 以外は未設定扱い。
fn api_token(credential: Option<&Credential>, endpoint: &str) -> Result<String, AppError> {
    match credential {
        Some(Credential::ApiToken { token, .. }) => Ok(token.clone()),
        _ => Err(AppError::ConnectionNotRegistered(endpoint.to_string())),
    }
}

/// Seafile 接続の共有ホルダー。
pub struct SeafileConnections {
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: SeafileConnectionRepository,
    /// エンドポイント（`credential_key`）→ 生成済み [`FileSystem`] のキャッシュ。
    /// 値の [`Registration`] は、そのインスタンスを作った登録内容（#2885）。
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for SeafileConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl SeafileConnections {
    /// 既定パスのリポジトリでホルダーを構築する。
    pub fn new() -> Self {
        Self {
            repository: SeafileConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 一時パスのリポジトリを注入して構築する（実データを汚さない）。
    #[cfg(test)]
    pub(super) fn with_repository(repository: SeafileConnectionRepository) -> Self {
        Self {
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 既定パスのホルダーを `Arc` で返す（配線テストのダミー用）。
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    fn build_client(
        host: &str,
        port: u16,
        secure: bool,
        token: Option<String>,
    ) -> Result<SeafileClient, AppError> {
        SeafileClient::new(
            SeafileEndpoint {
                host: host.to_string(),
                port,
                secure,
            },
            token,
        )
    }

    /// プロファイルとトークンから [`FileSystem`] を構築する（この時点では接続しない）。
    fn build_fs(
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let token = api_token(credential, &profile.endpoint_url())?;
        let secure = profile.scheme.eq_ignore_ascii_case(scheme_str(true));
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client = Self::build_client(&profile.host, port, secure, Some(token))?;
        let label = format!("{}:{}", profile.host, port);
        Ok(Arc::new(SeafileFileSystem::new(Arc::new(client), label)))
    }

    /// ユーザー名とパスワード（と任意のワンタイムコード）で API トークンを得る。
    ///
    /// 2FA が有効でコードが無いときは [`LoginOutcome::OtpRequired`] を返す（呼び出し側が
    /// コード欄を出して再度呼ぶ）。資格情報・コードの拒否は
    /// [`AppError::AuthenticationError`]（詳細にサーバーの文言）。
    pub fn login(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        user: &str,
        password: &str,
        otp: Option<&str>,
    ) -> Result<LoginOutcome, AppError> {
        let client = Self::build_client(host, port, secure, None)?;
        match block_on_async(client.auth_token(user, password, otp))?? {
            AuthTokenOutcome::Token(token) => Ok(LoginOutcome::Token(token)),
            AuthTokenOutcome::OtpRequired => Ok(LoginOutcome::OtpRequired),
            AuthTokenOutcome::Rejected(message) => {
                Err(AppError::AuthenticationError(message.into()))
            }
        }
    }

    /// トークンを事前検証する（`ping` を 1 回叩く）。
    ///
    /// [`register`](Self::register) は遅延接続のため、接続ダイアログのフローでは register の前に
    /// 本関数で確かめ、失敗なら保存・キャッシュを避ける。
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        token: &str,
    ) -> Result<(), AppError> {
        let client = Self::build_client(host, port, secure, Some(token.to_string()))?;
        block_on_async(client.ping())??;
        Ok(())
    }

    /// 接続の確立後に呼ぶ: プロファイル（＋任意でトークン）を永続化し、[`FileSystem`] を
    /// 生成してキャッシュし、それを返す。
    ///
    /// `profile` は [`endpoint_profile`] で作ったもの。`credential` は
    /// [`Credential::ApiToken`] でなければならない（パスワードはここへ渡らない）。
    /// `save` が偽なら**以前保存したトークンファイルを削除する**（「保存しない」は状態の宣言で、
    /// 残すと編集でチェックを外しても古いトークンで自動再接続できてしまう）。
    pub fn register(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
        save: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // 先に FS を組み立てて種別を検査し、ApiToken 以外では何も永続化しない。
        let fs = Self::build_fs(profile, Some(&credential))?;
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let mut profile = profile.clone();
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        // 登録内容が変わったときだけ置き換えて旧を retire する（#2885）。同じなら既存を返す
        // ——トークンは利用者ごとに 1 本なので、ログインし直しても登録内容は変わらない。
        // 置き換えると、旧インスタンスを握る実行中のジョブが次のファイルで落ちる。
        // 確かめと挿入は 1 つのロックの中で行う（間に `resolve` が挿入した FS を黙って
        // retire しない）。
        let mut cache = self.cache.write().unwrap();
        if let Some((cached, existing)) = cache.get(&key)
            && *existing == registration
        {
            return Ok(cached.clone());
        }
        let replaced = cache.insert(key, (fs.clone(), registration));
        drop(cache);
        if let Some((old, _)) = replaced {
            // 置き換えられた旧インスタンスは無効化する（古いトークンで通信を続けさせない）。
            old.retire();
        }
        Ok(fs)
    }

    /// 保存済み接続プロファイルの一覧を返す。
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// エンドポイント (secure, host, port, ユーザー) の [`FileSystem`] を解決する。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済みプロファイル／トークンから
    /// 遅延生成する。プロファイルが未保存、またはトークンが無い（保存しない選択・復号失敗・
    /// `ApiToken` 以外）なら [`AppError::ConnectionNotRegistered`]。
    ///
    /// `user` が空のときは、そのエンドポイントに登録済みの接続が**ちょうど 1 つ**ならそれを使う。
    /// 複数あるときは黙って先頭を選ばず未接続として扱う。
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let scheme = scheme_str(secure);
        if !user.is_empty() {
            let key = endpoint_profile(host, port, user, secure).credential_key();
            if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
                return Ok(fs.clone());
            }
        }

        let profile = select_profile(self.repository.load_all(), scheme, host, port, user)?;

        // user 空で 1 件に絞れた場合も、そのプロファイルのキャッシュを見る。
        let key = profile.credential_key();
        if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }

        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };

        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let fs = Self::build_fs(&profile, Some(&credential))?;
        self.cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        Ok(fs)
    }
}

/// `scheme://host:port`（＋空でなければ `user`）に一致する保存済みプロファイルを 1 件に絞る。
/// 0 件は未登録、複数件は曖昧（黙って先頭を選ばない）。
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    scheme: &str,
    host: &str,
    port: u16,
    user: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == scheme
                && p.host == host
                && p.port == Some(port)
                && (user.is_empty() || p.username.as_deref() == Some(user))
        })
        .collect();
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(AppError::ConnectionNotRegistered(format!(
            "{scheme}://{host}:{port}"
        ))),
        n => Err(AppError::ConnectionAmbiguous {
            endpoint: format!("{scheme}://{host}:{port}"),
            count: n,
        }),
    }
}

impl ConnectionRegistry for SeafileConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        SeafileConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// キャッシュから外し、**外したインスタンスを無効化する**（#1593）。
    ///
    /// クライアントがトークンを保持しているため、キャッシュから外すだけでは配布済みの `Arc`
    /// （タブ・実行中ジョブ）が通信を続けられる。[`FileSystem::retire`] でそこも塞ぐ。
    /// **サーバー側のトークンは失効させない**（モジュール doc 参照: 他クライアントが
    /// ログアウトされる）。
    fn disconnect(&self, profile: &ConnectionProfile) {
        let removed = self
            .cache
            .write()
            .unwrap()
            .remove(&profile.credential_key());
        if let Some((fs, _)) = removed {
            fs.retire();
        }
    }

    /// 消すのはプロファイルと資格情報の 2 点。資格情報を先に消し、失敗したらプロファイルは
    /// 残したまま中断する（行だけ消えて孤児のトークンが残るのを避ける）。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
