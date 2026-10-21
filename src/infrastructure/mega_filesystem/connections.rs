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
//! 失敗しても削除は続ける（ベストエフォート）。
//!
//! # 失効したセッション
//!
//! [`resolve`](MegaConnections::resolve) の再開（`resume_session`）が `Unauthorized` で失敗しても、
//! 保存済みの資格情報は**消さない**（Seafile も失効したトークンを自動では消さない）。一時的な失敗で
//! 資格情報を失わないためで、利用者が再ログインして [`register`](MegaConnections::register) すれば
//! 上書きされる。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::mega_filesystem::client::{
    LoginOutcome as ClientLoginOutcome, MEGA_API_BASE, MegaClient, MegaSession,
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
        let client = self.new_client()?;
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

    /// 保存したセッションを再開して [`MegaFileSystem`] を組み立てる（`us` を 1 往復する）。
    ///
    /// `MegaSession` 以外の資格情報は未設定扱い。失効していれば [`AppError::Unauthorized`]。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        let Some(Credential::MegaSession { username, session }) = credential else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };
        let blob = b64_decode(session)?;
        let client = self.new_client()?;
        block_on_async(client.resume_session(&blob, None))??;
        let login = profile.username.clone().unwrap_or_else(|| username.clone());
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
    pub fn register(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
        save: bool,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        // 先に FS を組み立てて種別と有効性を検査し、不正なら何も永続化しない。
        let fs = self.build_fs(profile, Some(&credential))?;
        let mut profile = profile.clone();
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            self.repository.delete_credential(&profile)?;
        }
        let replaced = self
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(profile.credential_key(), fs.clone());
        if let Some(old) = replaced {
            // 置き換えられた旧インスタンスは無効化する（古いセッションで通信を続けさせない）。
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
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済みプロファイル／セッションを再開して
    /// 遅延生成する。プロファイルが未保存、またはセッションが無い（保存しない選択・復号失敗・
    /// `MegaSession` 以外）なら [`AppError::ConnectionNotRegistered`]。失効していれば
    /// [`AppError::Unauthorized`]（資格情報は消さない。モジュール doc 参照）。
    ///
    /// `login` が空のときは、登録済みの接続が**ちょうど 1 つ**ならそれを使う。複数あるときは黙って
    /// 先頭を選ばず曖昧として扱う。
    pub fn resolve(&self, login: &str) -> Result<Arc<MegaFileSystem>, AppError> {
        let login = normalize_login(login);
        if !login.is_empty()
            && let Some(fs) = self.cached(&endpoint_profile(&login).credential_key())
        {
            return Ok(fs);
        }

        let profile = select_profile(self.repository.load_all(), &login)?;

        // login 空で 1 件に絞れた場合も、そのプロファイルのキャッシュを見る。
        let key = profile.credential_key();
        if let Some(fs) = self.cached(&key) {
            return Ok(fs);
        }

        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };

        let fs = self.build_fs(&profile, Some(&credential))?;
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        // 再開している間に別のスレッドが先に登録していたら、そちらを採る（二重に持たない）。
        if let Some(existing) = cache.get(&key) {
            return Ok(existing.clone());
        }
        cache.insert(key, fs.clone());
        Ok(fs)
    }

    /// サーバー側のセッションを閉じる（`sml`）。**ベストエフォート**: 失敗は記録して無視する。
    ///
    /// 接続中ならその FS のクライアントで閉じる。未接続なら保存済みのセッションを再開してから閉じる
    /// （保存が無い・再開できない＝既に失効していれば、閉じる物が無いので何もしない）。
    fn close_server_session(&self, profile: &ConnectionProfile, mounted: Option<&MegaFileSystem>) {
        let client = match mounted {
            Some(fs) => fs.client().clone(),
            None => {
                let Some(Credential::MegaSession { session, .. }) =
                    self.repository.load_credential(profile)
                else {
                    return;
                };
                let Ok(blob) = b64_decode(&session) else {
                    return;
                };
                let Ok(client) = self.new_client() else {
                    return;
                };
                match block_on_async(client.resume_session(&blob, None)) {
                    Ok(Ok(_)) => Arc::new(client),
                    other => {
                        log::debug!(
                            "MEGA: the stored session could not be resumed to close it: {:?}",
                            other.err()
                        );
                        return;
                    }
                }
            }
        };
        match block_on_async(client.logout(None)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) | Err(e) => {
                log::warn!("MEGA: failed to close the session on the server (ignored): {e}");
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
        // 無効化する前に閉じる（無効化後は FS 越しの操作が通らなくなるため）。
        self.close_server_session(profile, removed.as_deref());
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
