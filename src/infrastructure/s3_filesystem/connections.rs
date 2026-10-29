//! S3 接続の共有ホルダー（#407）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`FileSystem`] の取得）と
//! 接続プロファイル／資格情報の永続化を集約する。WebDAV の
//! [`WebDavConnections`](crate::infrastructure::webdav_filesystem::WebDavConnections) と同型で、
//! HTTP のため接続プールは持たない（reqwest の内部プールが担う）。
//!
//! # エンドポイント同一性
//!
//! **(scheme, host, port, アクセスキー ID)** で識別する。WebDAV と違ってユーザー（＝アクセス
//! キー ID）を identity に含めるのは、同じエンドポイントを**複数アカウントで同時に使う**のが
//! S3 では普通だから（仕事用と個人用の AWS アカウント、MinIO の複数ユーザーなど）。
//! `VirtualPath::S3` も `user` を保持しており、そちらと対応が取れる。
//!
//! # TLS
//!
//! 証明書は Windows / rustls の通常の検証に委ねる（FTPS・WebDAV のような指紋 TOFU は
//! 持たない）。対象が AWS・Wasabi・R2 といった**公的 CA の証明書を持つサービス**であり、
//! 自己署名の S3 互換サーバーは開発用途で平文 `s3http://` を使えるため。自己署名 HTTPS の
//! エンドポイントは本 Issue のスコープ外。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::connection_filesystem::{CachedFileSystem, Registration};
use crate::infrastructure::s3_filesystem::client::{S3Client, S3Endpoint};
use crate::infrastructure::s3_filesystem::filesystem::S3FileSystem;
use crate::infrastructure::s3_filesystem::repository::S3ConnectionRepository;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// `s3://` / `s3http://` のスキーム文字列を `secure` から返す。
pub(crate) fn scheme_str(secure: bool) -> &'static str {
    if secure { "s3" } else { "s3http" }
}

/// `secure` に応じた既定ポート（HTTPS 443 / HTTP 80）。
pub fn default_port(secure: bool) -> u16 {
    S3Endpoint::default_port(secure)
}

/// (secure, host, port, アクセスキー ID) から S3 のエンドポイントプロファイルを組み立てる。
///
/// アクセスキー ID を **`username` と `path` の両方**に入れる。`username` は表示・
/// 再接続用、`path` は [`ConnectionProfile::credential_key`] が
/// `scheme/host/port/path` からしかキーを作らないため——ここに入れないと、同じ
/// エンドポイントの別アカウントが**同じ DPAPI ファイルを奪い合う**。
///
/// S3 の接続 identity を決める**単一ソース**。接続管理 UI（#1329）は編集で接続先が
/// 置き換わったかを [`ConnectionProfile::same_endpoint`] で判定するため、ここから作った
/// プロファイルを使う。
pub fn endpoint_profile(
    host: &str,
    port: u16,
    access_key_id: &str,
    secure: bool,
) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: (!access_key_id.is_empty()).then(|| access_key_id.to_string()),
        username: (!access_key_id.is_empty()).then(|| access_key_id.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// 資格情報から署名用の値を取り出す。S3 はアクセスキー方式のみを受け付ける。
fn signing_credentials(credential: Option<&Credential>) -> Result<SigningCredentials, AppError> {
    match credential {
        Some(Credential::AccessKey {
            access_key_id,
            secret_access_key,
            region,
        }) => Ok(SigningCredentials {
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
            region: region.clone(),
        }),
        // 匿名アクセスは扱わない。S3 は署名なしの要求を（公開バケットの GET を除き）
        // 受け付けず、一覧すら取れないため、資格情報なしで繋いでも何も見えない。
        _ => Err(AppError::AuthenticationError(
            "S3 requires an access key ID and a secret access key"
                .to_string()
                .into(),
        )),
    }
}

/// S3 接続の共有ホルダー。
pub struct S3Connections {
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: S3ConnectionRepository,
    /// エンドポイント（`credential_key`）→ 生成済み [`FileSystem`] のキャッシュ。
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for S3Connections {
    fn default() -> Self {
        Self::new()
    }
}

impl S3Connections {
    /// 既定パスのリポジトリでホルダーを構築する。
    pub fn new() -> Self {
        Self {
            repository: S3ConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 一時パスのリポジトリを注入して構築する（実データを汚さない）。
    #[cfg(test)]
    pub(super) fn with_repository(repository: S3ConnectionRepository) -> Self {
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

    /// クライアントを組み立てる（この時点では接続しない）。
    ///
    /// アドレス指定形式（path-style / virtual-hosted）の**既定**はホスト名から導く
    /// （[`S3Endpoint::default_path_style`]）。ユーザーに選ばせないのは、対象として
    /// 挙がっているサービス（AWS / Wasabi / R2 / MinIO）はいずれも既定で正しく動き、
    /// 設定項目を 1 つ増やすほうが取り違えの余地を作るため。
    ///
    /// 既定が virtual-hosted でも、**バケット名が DNS 名にできないときは
    /// リクエスト単位で path-style へ落ちる**（[`S3Endpoint::use_path_style`]）。
    /// ドット入りバケットが HTTPS の wildcard 証明書に一致しない問題はここで吸収する。
    fn build_client(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Option<&Credential>,
    ) -> Result<S3Client, AppError> {
        let endpoint = S3Endpoint {
            host: host.to_string(),
            port,
            secure,
            path_style: S3Endpoint::default_path_style(host),
        };
        S3Client::new(endpoint, signing_credentials(credential)?)
    }

    /// プロファイルと資格情報から [`FileSystem`] を構築する。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let secure = profile.scheme.eq_ignore_ascii_case(scheme_str(true));
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client = self.build_client(&profile.host, port, secure, credential)?;
        let label = format!("{}:{}", profile.host, port);
        Ok(Arc::new(S3FileSystem::new(Arc::new(client), label)))
    }

    /// 資格情報を事前検証する（実際に S3 を 1 回叩く）。
    ///
    /// [`register`](Self::register) は遅延接続のため資格情報が誤っていてもその時点では
    /// 失敗しない。接続ダイアログのフローでは register の**前に**本関数で確かめ、失敗なら
    /// 即時に提示して保存・キャッシュを回避する（WebDAV の `probe_auth` と同じ役割）。
    ///
    /// # 何を投げるかは「開始バケットを指定したか」で変える
    ///
    /// **`ListBuckets` に固定してはいけない。** あれは `s3:ListAllMyBuckets` という
    /// **別のアクション**を要求する。特定のバケットにだけ権限を与えたアクセスキー
    /// （最小権限として普通の構成）はそこで 403 になり、接続を登録することすらできない。
    ///
    /// - 開始パスにバケットが含まれる → **そのバケットを 1 件だけ列挙**して確かめる
    ///   （`s3:ListBucket` だけで通る）。
    /// - バケット未指定（ルートから始める） → `ListBuckets`。ルート一覧を出すには
    ///   どのみちこの権限が要るので、ここで確かめるのが正しい。
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        bucket: Option<&str>,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let client = self.build_client(host, port, secure, Some(credential))?;
        match bucket {
            Some(bucket) if !bucket.is_empty() => {
                block_on_async(client.list_objects_v2(bucket, "", Some("/"), None))??;
            }
            _ => {
                block_on_async(client.list_buckets())??;
            }
        }
        Ok(())
    }

    /// 接続ダイアログの確立後に呼ぶ: プロファイル（＋任意で資格情報）を永続化し、
    /// [`FileSystem`] を生成してキャッシュし、それを返す。
    pub fn register(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Credential,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let access_key_id = credential.username().unwrap_or_default().to_string();
        let mut profile = endpoint_profile(host, port, &access_key_id, secure);
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save_credentials {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            // 「保存しない」は**状態の宣言**。以前保存した `.dat` を残すと、編集でチェックを
            // 外しても古いシークレットキーで再起動後も自動再接続できてしまう（#1329 のレビュー指摘）。
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        // 登録内容が変わったときだけ置き換えて旧を retire する（#2877）。同じなら既存を返す
        // ——資格情報を変えない繋ぎ直しで、旧インスタンスを握る実行中のジョブを落とさないため。
        if let Some((fs, existing)) = self.cache.read().unwrap().get(&key)
            && *existing == registration
        {
            return Ok(fs.clone());
        }
        let fs = self.build_fs(&profile, Some(&credential))?;
        let replaced = self
            .cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        if let Some((old, _)) = replaced {
            // 変わった登録内容で置き換えられた旧インスタンスは無効化する（古いシークレットキーで
            // 通信を続けさせない）。S3 の identity はアクセスキー ID まで含むので、ここで置き換わる
            // のはシークレットキー・リージョンだけを変えた再登録。
            old.retire();
        }
        Ok(fs)
    }

    /// 保存済み接続プロファイルの一覧を返す（接続管理 UI #1329 と [`ConnectionRegistry`] 用）。
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// エンドポイント (secure, host, port, アクセスキー ID) の [`FileSystem`] を解決する
    /// （スキーム解決から呼ぶ）。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済みプロファイル／資格情報から
    /// 遅延生成する（アプリ再起動後も保存済み資格情報で再接続できる）。プロファイルが
    /// 未保存なら [`AppError::ConnectionNotRegistered`] を返し、呼び出し側
    /// （ナビゲーション）が接続ダイアログへ誘導する。
    ///
    /// `access_key_id` が空（`s3://host/bucket` のようにアドレスバーへ直接入力された形）の
    /// ときは、**そのエンドポイントに登録済みの接続が 1 つだけなら**それを使う。複数ある
    /// ときはどれを指しているか決められないので未接続として扱う（黙って先頭を選ぶと、
    /// 意図しないアカウントで操作してしまう）。
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        access_key_id: &str,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let scheme = scheme_str(secure);
        if !access_key_id.is_empty() {
            let key = endpoint_profile(host, port, access_key_id, secure).credential_key();
            if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
                return Ok(fs.clone());
            }
        }

        let profile = select_profile(
            self.repository.load_all(),
            scheme,
            host,
            port,
            access_key_id,
        )?;
        // アクセスキー ID を省いたパスも、絞り込んだプロファイルのキャッシュを先に見る（#2877）。
        // 見ずに作り直すと、解決のたびに別インスタンスが retire されないまま上書きで捨てられ、
        // 再登録で retire されたものをタブが掴み続け、付け替えの同一性比較も成り立たない。
        if let Some((fs, _)) = self.cache.read().unwrap().get(&profile.credential_key()) {
            return Ok(fs.clone());
        }

        let credential = self.repository.load_credential(&profile);
        // 資格情報が読めない（保存しない選択をした／DPAPI の復号に失敗した）ときは
        // 「未接続」として扱い、接続ダイアログへ誘導させる（WebDAV と同じ判断）。
        let Some(credential) = credential else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };

        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let fs = self.build_fs(&profile, Some(&credential))?;
        self.cache
            .write()
            .unwrap()
            .insert(profile.credential_key(), (fs.clone(), registration));
        Ok(fs)
    }
}

/// `scheme://host:port`（＋空でなければ `access_key_id`）に一致する保存済みプロファイルを 1 件に絞る。
/// 0 件は未登録、複数件は曖昧（黙って先頭を選ばない）。
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    scheme: &str,
    host: &str,
    port: u16,
    access_key_id: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == scheme
                && p.host == host
                && p.port == Some(port)
                && (access_key_id.is_empty() || p.username.as_deref() == Some(access_key_id))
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

impl ConnectionRegistry for S3Connections {
    fn list(&self) -> Vec<ConnectionProfile> {
        S3Connections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// キャッシュから外し、**外したインスタンスを無効化する**（#1593）。
    ///
    /// S3 は HTTP のため接続プールを持たないが、その代わり [`S3Client`] がアクセスキーを
    /// 保持している。キャッシュから外すだけでは、既に `Arc` を配ったタブや実行中ジョブが
    /// **消したはずの資格情報のまま通信を続けられる**。[`FileSystem::retire`] がクライアントを
    /// 無効化して、そこも塞ぐ。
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

    /// S3 は証明書 TOFU を持たない（公的 CA の検証に委ねる）ため、消すのはプロファイルと
    /// 資格情報の 2 点。
    ///
    /// 資格情報を先に消し、**失敗したらプロファイルは残したまま中断する**。プロファイルを先に
    /// （あるいは失敗を無視して）消すと、一覧から行だけが消えて UI から同じ操作をやり直せなく
    /// なり、消したかったシークレットキーが孤児として残る。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
