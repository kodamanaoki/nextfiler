use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// SMB のスキーム名。
const SMB_SCHEME: &str = "smb";

/// SMB 接続ダイアログの結果。presentation 層のダイアログが入力を収集して本型を組み立て、
/// `SmbConnectionService` へ渡す（application 層は presentation に依存しないため定義をこちらに置く）。
///
/// `credential` は SMB では常に [`Credential::UsernamePassword`]（資格情報なしなら `None`。匿名ではなく、
/// ログオンセッションの既定の資格情報で接続する）。
pub struct SmbConnectResult {
    pub server: String,
    pub share: String,
    pub credential: Option<Credential>,
    pub save_credentials: bool,
}

/// SMB 接続の失敗が「資格情報を入れ直せば直りうる」認証系か。
///
/// `SmbAuthError`（ログオン失敗）と、アクセス拒否（Win32 5）が該当する。
/// 67（ネットワーク名が見つからない）は含めない——新規接続では「共有名の誤り」だが、
/// 保存済みの接続の［再接続］では共有の消失を意味し、資格情報の再入力では直らないため。
pub fn is_smb_auth_failure(e: &AppError) -> bool {
    matches!(
        e,
        AppError::SmbAuthError { .. }
            | AppError::SmbConnectionError {
                win32_code: Some(5),
                ..
            }
    )
}

/// UNC の自動接続（アドレスバー / 移動先ダイアログ）が失敗したとき、通知でなく接続ダイアログへ
/// 回す失敗か。接続ダイアログから送った入力の失敗でダイアログを開き直すかも、これで決める
/// （`SmbConnectInitial::retry_after`。一覧の［新規］・［再接続］後の再入力を含む, #2503）。
/// 広げても狭めても、自動接続と開き直しの両方が変わる。
///
/// [`is_smb_auth_failure`] に、共有名不明（67）・`ERROR_NOT_AUTHENTICATED`（1244）・
/// `ERROR_GEN_FAILURE`（31）を足したもの。
/// 1244 は開発機の NAS が存在しない共有へ資格情報なしで返した値（#2491。他の条件で返るかは未実測）。
/// 31 は、その 1244 のあと 1 分足らずのあいだ、同じサーバー名への資格情報なしの試行にサーバーへ
/// 行かずに返った値（共有名が違っても 31。資格情報付きの試行はサーバーまで届いた, #2497）。31 は
/// 汎用の失敗で他の原因でも返るが、ここは新規の接続先への自動接続とダイアログから送った入力だけなので、ダイアログへ回す。
/// ただし 31 の期間中に直るのは資格情報を入れたときだけで、資格情報なしの［接続］は再び 31 になる。
/// いずれも新規の接続先なので、ダイアログで共有名も資格情報も直せる。［再接続］の分岐
/// （[`is_smb_auth_failure`]）には足さない——保存済みの接続先にとっては、観測した意味（共有の
/// 消失・直前の失敗の残り）では資格情報の再入力で直らない。
pub fn needs_connect_dialog(e: &AppError) -> bool {
    is_smb_auth_failure(e)
        || matches!(
            e,
            AppError::SmbConnectionError {
                win32_code: Some(31 | 67 | 1244),
                ..
            }
        )
}

/// 保存済み資格情報そのものが弾かれた失敗か（自動接続で資格情報なしへ進み、以後その接続先へ
/// 保存済みを送らない理由になる）。
///
/// [`is_smb_auth_failure`] に、アカウント側の状態で弾かれる失敗を足したもの: アカウント制限（1327）・
/// パスワード期限切れ（1330）・アカウント無効（1331）・アカウント期限切れ（1793）・ロックアウト（1909）。
/// これらは `map_wnet_error` が `SmbAuthError` へ写さず `SmbConnectionError` のまま返す。
/// [`is_smb_auth_failure`] 自体は広げない——あちらは［再接続］ボタンの分岐で、（[`needs_connect_dialog`]
/// を通して）自動接続と接続ダイアログの開き直しの分類にも入る。期限切れ・ロックアウトはパスワードの
/// 再入力では直らない。
fn is_saved_credential_rejected(e: &AppError) -> bool {
    is_smb_auth_failure(e)
        || matches!(
            e,
            AppError::SmbConnectionError {
                win32_code: Some(1327 | 1330 | 1331 | 1793 | 1909),
                ..
            }
        )
}

/// 同じサーバーへ別の資格情報の接続が既にある（`ERROR_SESSION_CREDENTIAL_CONFLICT`, 1219）か。
/// 保存済みが誤っている証拠ではないので、[`is_saved_credential_rejected`] とは分ける。
fn is_session_credential_conflict(e: &AppError) -> bool {
    matches!(
        e,
        AppError::SmbConnectionError {
            win32_code: Some(1219),
            ..
        }
    )
}

/// 自動接続で保存済み資格情報が弾かれた接続先（[`endpoint_key`]）。プロセス内だけの記録。
///
/// 弾かれた保存済みを UNC を開くたびに送り直すと、誤ったパスワードの試行が積み上がり、ドメインの
/// ロックアウトを誘発しうる（保存した username がログオンユーザーと同じ構成はありふれている）。
/// 利用者が接続ダイアログで入れ直す（[`SmbConnectionService::add`]）か、［再接続］が通ったら外す。
fn rejected_saved() -> &'static Mutex<HashSet<String>> {
    static REJECTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REJECTED.get_or_init(Default::default)
}

/// [`rejected_saved`] のキー。サーバー名・共有名は大小文字を区別しない。
fn endpoint_key(server: &str, share: &str) -> String {
    format!(r"{}\{}", server.to_lowercase(), share.to_lowercase())
}

fn forget_rejected_saved(server: &str, share: &str) {
    if let Ok(mut set) = rejected_saved().lock() {
        set.remove(&endpoint_key(server, share));
    }
}

/// `server` / `share` から SMB の接続プロファイル（キー導出用）を組み立てる。
fn smb_endpoint_profile(server: &str, share: &str) -> ConnectionProfile {
    ConnectionProfile {
        scheme: SMB_SCHEME.to_string(),
        host: server.to_string(),
        port: None,
        path: Some(share.to_string()),
        username: None,
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// プロファイルが指定の `server` / `share` を指すか。
fn matches_endpoint(profile: &ConnectionProfile, server: &str, share: &str) -> bool {
    profile.host == server && profile.path.as_deref() == Some(share)
}

/// [`matches_endpoint`] の大小文字を区別しない版（SMB のサーバー名・共有名は大小文字を区別しない）。
fn matches_endpoint_ignore_case(profile: &ConnectionProfile, server: &str, share: &str) -> bool {
    profile.host.to_lowercase() == server.to_lowercase()
        && profile
            .path
            .as_deref()
            .is_some_and(|p| p.to_lowercase() == share.to_lowercase())
}

/// 接続結果から永続化する接続プロファイルを組み立てる。
fn build_profile(result: &SmbConnectResult) -> ConnectionProfile {
    let (username, domain) = match &result.credential {
        Some(Credential::UsernamePassword {
            username, domain, ..
        }) => (Some(username.clone()), domain.clone()),
        _ => (None, None),
    };
    ConnectionProfile {
        scheme: SMB_SCHEME.to_string(),
        host: result.server.clone(),
        port: None,
        path: Some(result.share.clone()),
        username,
        domain,
        display_name: None,
        credential_kind: result.credential.as_ref().map(|c| c.kind()),
    }
}

// ── 依存性注入用 trait ────────────────────────────────────────────────────────

pub(crate) trait SmbStore {
    fn load_all(&self) -> Vec<ConnectionProfile>;
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError>;
    fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError>;
    fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential>;
    fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError>;
}

pub(crate) trait SmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError>;
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError>;
}

// ── 本番実装 ──────────────────────────────────────────────────────────────────

#[derive(Default)]
struct RealSmbStore {
    repo: SmbConnectionRepository,
}

impl SmbStore for RealSmbStore {
    fn load_all(&self) -> Vec<ConnectionProfile> {
        self.repo.load_all()
    }
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.repo.save_all(profiles)
    }
    fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        self.repo.save_credential(profile, credential)
    }
    fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        self.repo.load_credential(profile)
    }
    fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        self.repo.delete_credential(profile)
    }
}

struct RealSmbDriver;

impl SmbDriver for RealSmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError> {
        SmbConnectionManager::connect(server, share, credential)
    }
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError> {
        SmbConnectionManager::disconnect(server, share)
    }
}

// ── ユースケース ──────────────────────────────────────────────────────────────

/// 接続済み SMB 共有の管理ユースケース。
pub struct SmbConnectionService;

impl SmbConnectionService {
    /// 接続成功後に設定を永続化する。
    /// `save_credentials` が true の場合のみ資格情報も DPAPI で保存する。
    /// 保存しない場合（「保存しない」または資格情報なし）は、同じ接続先の古い保存済み資格情報を削除する。
    pub fn add(result: &SmbConnectResult) -> Result<(), AppError> {
        forget_rejected_saved(&result.server, &result.share);
        Self::add_impl(&RealSmbStore::default(), result)
    }

    /// 資格情報なしの自動接続（UNC を開いたときの `ensure_smb_connected`）の成功を記録する。
    ///
    /// [`add`](Self::add) と違い、**同じ接続先のプロファイルが既にあれば何もしない**。利用者は
    /// UNC を開いただけで資格情報について何も宣言しておらず、既存の username と保存済み資格情報を
    /// 上書き・削除してはならない（OS 側に残った接続やログオン資格情報で資格情報なしの connect が通ると、
    /// 保存したパスワードが消えて次の［再接続］が失敗する, #2480）。
    pub fn remember_auto_connected(server: &str, share: &str) -> Result<(), AppError> {
        Self::remember_auto_connected_impl(&RealSmbStore::default(), server, share)
    }

    /// UNC を開いたときの自動接続（アドレスバー / 移動先ダイアログの `ensure_smb_connected`, #2478）。
    ///
    /// 保存済み（DPAPI）の資格情報があれば先にそれで接続する。保存済みが弾かれた失敗
    /// （[`is_saved_credential_rejected`]）と `ERROR_SESSION_CREDENTIAL_CONFLICT (1219)` では資格情報なしの
    /// 接続へ進む——資格情報なしの `WNetAddConnection2W` はログオン中の資格情報・OS に残った同じサーバーへの
    /// 接続で通ることがあり、保存済みを先に試したことで従来通っていた共有が開けなくなってはならない。
    /// それ以外の失敗（共有名の誤り・到達不能など）は資格情報を替えても直らないので、2 回目を試さずに返す
    /// （UI スレッドの待ちを倍にしない）。
    ///
    /// 弾かれた保存済みは、このプロセスではその接続先へ二度と送らない（[`rejected_saved`]）。
    ///
    /// 成功したら [`remember_auto_connected`](Self::remember_auto_connected) で記録する（既存の
    /// プロファイルがあれば何もしない）。
    pub fn auto_connect(server: &str, share: &str) -> Result<(), AppError> {
        Self::auto_connect_impl(
            &RealSmbStore::default(),
            &RealSmbDriver,
            rejected_saved(),
            server,
            share,
        )
    }

    /// 接続先に保存済みの資格情報があるか（再入力ダイアログの「保存する」の初期値）。
    pub fn has_saved_credential(server: &str, share: &str) -> bool {
        Self::has_saved_credential_impl(&RealSmbStore::default(), server, share)
    }

    /// 接続を切断し、設定と資格情報を削除する。
    pub fn remove(server: &str, share: &str) -> Result<(), AppError> {
        Self::remove_impl(&RealSmbStore::default(), &RealSmbDriver, server, share)
    }

    /// 保存済み認証情報を使って再接続を試みる。
    /// 認証情報が保存されていない場合、プロファイルに username があれば username + 空パスワード
    /// （パスワードを使わない）で、無ければ資格情報を渡さず（ログオンセッションの既定の資格情報で）接続を試みる。
    pub fn reconnect(server: &str, share: &str) -> Result<(), AppError> {
        let result = Self::reconnect_impl(&RealSmbStore::default(), &RealSmbDriver, server, share);
        if result.is_ok() {
            // 保存済みで通ったなら、自動接続で弾かれた記録は古い（外で入れ直した後など）。
            forget_rejected_saved(server, share);
        }
        result
    }

    /// 保存済み接続プロファイルの一覧を返す。
    pub fn list() -> Vec<ConnectionProfile> {
        SmbConnectionRepository::new().load_all()
    }

    /// 指定した共有への接続が確立済みかを返す。
    pub fn is_connected(server: &str, share: &str) -> bool {
        SmbConnectionManager::is_connected(server, share)
    }

    // ── 内部実装（テスト可能） ────────────────────────────────────────────────

    pub(crate) fn add_impl(
        store: &dyn SmbStore,
        result: &SmbConnectResult,
    ) -> Result<(), AppError> {
        let new_profile = build_profile(result);

        let mut profiles = store.load_all();
        // 同一接続先の重複エントリを上書き
        profiles.retain(|p| !p.same_endpoint(&new_profile));
        profiles.push(new_profile.clone());
        store.save_all(&profiles)?;

        if result.save_credentials
            && let Some(cred) = &result.credential
        {
            store.save_credential(&new_profile, cred)?;
        } else {
            // 「保存しない」は状態の宣言。古い資格情報を残すと、次の［再接続］が保存済みを優先して
            // 再び失敗する（SFTP / FTP と同じ規約, #2480）。資格情報のキーは接続先のみ
            // （username を含まない）なので、new_profile で消せる。
            store.delete_credential(&new_profile)?;
        }

        Ok(())
    }

    pub(crate) fn remember_auto_connected_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // サーバー名・共有名は大小文字を区別しない（`\\srv\docs` と `\\SRV\DOCS` は同じ共有で、
        // 資格情報の .dat も Windows のファイル名比較で同じファイルを指す）。完全一致で比べると
        // 入力の大小文字違いでガードを素通りする。
        let mut profiles = store.load_all();
        if profiles
            .iter()
            .any(|p| matches_endpoint_ignore_case(p, server, share))
        {
            return Ok(());
        }
        // `add_impl` は通さない——あれは「保存しない」の宣言として資格情報を消す経路で、
        // 何も宣言していない自動接続が通ってよい道ではない。プロファイルを足すだけにする。
        profiles.push(build_profile(&SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: None,
            save_credentials: false,
        }));
        store.save_all(&profiles)
    }

    pub(crate) fn has_saved_credential_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> bool {
        Self::saved_credential_impl(store, server, share).is_some()
    }

    pub(crate) fn remove_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // 切断（失敗しても設定は削除する）
        if let Err(e) = driver.disconnect(server, share) {
            log::warn!("SMB disconnect failed for \\\\{}\\{}: {}", server, share, e);
        }

        let mut profiles = store.load_all();
        // 削除対象の資格情報キー導出のため、既存プロファイルを控える（無ければ最小プロファイル）。
        let target = profiles
            .iter()
            .find(|p| matches_endpoint(p, server, share))
            .cloned()
            .unwrap_or_else(|| smb_endpoint_profile(server, share));
        profiles.retain(|p| !matches_endpoint(p, server, share));
        store.save_all(&profiles)?;
        store.delete_credential(&target)?;

        Ok(())
    }

    pub(crate) fn reconnect_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // 保存済み資格情報を優先。無ければ username + 空パスワードで接続を試みる
        // （旧実装踏襲: パスワード未保存でも username 付きで接続する）。後者は［再接続］だけの代替で、
        // 自動接続（`auto_connect_impl`）は使わない——あちらはログオン中の資格情報での接続を優先する。
        let credential = Self::saved_credential_impl(store, server, share).or_else(|| {
            store
                .load_all()
                .into_iter()
                .find(|p| matches_endpoint_ignore_case(p, server, share))
                .and_then(|p| {
                    p.username.map(|username| Credential::UsernamePassword {
                        username,
                        domain: p.domain,
                        password: String::new(),
                    })
                })
        });

        driver.connect(server, share, credential.as_ref())
    }

    /// 接続先の保存済み（DPAPI）資格情報。［再接続］と UNC の自動接続が共有する唯一の解決口（#2478）。
    ///
    /// **プロファイルを引いてから読む。** .dat のファイルはキー（接続先だけ）で決まるが、旧形式の .dat
    /// （パスワードだけを持つ）は渡されたプロファイルの username / domain で資格情報を組み立て、新形式で
    /// **書き戻す**（`SmbConnectionRepository::load_credential`）。接続先だけの最小プロファイルで読むと、
    /// username が空のまま恒久的に移行される。プロファイルはサーバー名・共有名を大小文字を区別せずに
    /// 引き（アドレスバーの入力は保存時と大小文字が揃うとは限らない）、無いときだけ最小プロファイルで読む。
    pub(crate) fn saved_credential_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> Option<Credential> {
        let profile = store
            .load_all()
            .into_iter()
            .find(|p| matches_endpoint_ignore_case(p, server, share))
            .unwrap_or_else(|| smb_endpoint_profile(server, share));
        store.load_credential(&profile)
    }

    pub(crate) fn auto_connect_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        rejected: &Mutex<HashSet<String>>,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        let key = endpoint_key(server, share);
        let skip_saved = rejected.lock().is_ok_and(|set| set.contains(&key));
        let saved = if skip_saved {
            None
        } else {
            Self::saved_credential_impl(store, server, share)
        };
        if let Some(credential) = saved {
            log::info!(
                "SMB auto-connect attempt (saved credentials): \\\\{}\\{}",
                server,
                share
            );
            match driver.connect(server, share, Some(&credential)) {
                Ok(()) => {
                    Self::remember_after_auto_connect(store, server, share);
                    return Ok(());
                }
                Err(e)
                    if is_saved_credential_rejected(&e) || is_session_credential_conflict(&e) =>
                {
                    if is_saved_credential_rejected(&e)
                        && let Ok(mut set) = rejected.lock()
                    {
                        set.insert(key);
                    }
                    log::info!(
                        "SMB auto-connect with saved credentials failed, retrying with default credentials: \\\\{}\\{}: {}",
                        server,
                        share,
                        e
                    );
                }
                Err(e) => return Err(e),
            }
        }

        log::info!(
            "SMB auto-connect attempt (default credentials): \\\\{}\\{}",
            server,
            share
        );
        driver.connect(server, share, None)?;
        Self::remember_after_auto_connect(store, server, share);
        Ok(())
    }

    /// 自動接続の成功を記録する。`add` ではなく記録だけで、既存の username と保存済み資格情報に
    /// 触らない（#2480）。保存済みで通った場合も呼ぶ——.dat だけが残ってプロファイルが無いと、接続一覧に
    /// 行が無く［削除］で .dat を消す入口が無くなる。
    fn remember_after_auto_connect(store: &dyn SmbStore, server: &str, share: &str) {
        if let Err(e) = Self::remember_auto_connected_impl(store, server, share) {
            log::error!("Failed to persist SMB connection: {}", e);
        }
    }
}

// ── ユニットテスト ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    // ── モック実装 ────────────────────────────────────────────────────────────

    #[derive(Default)]
    struct MockSmbStore {
        profiles: RefCell<Vec<ConnectionProfile>>,
        credentials: RefCell<HashMap<String, Credential>>,
        /// 旧形式の .dat（パスワードだけ）。本番の `load_credential` と同じく、読み手が渡した
        /// プロファイルの username / domain で資格情報を組み立てて新形式へ書き戻す。
        legacy_passwords: RefCell<HashMap<String, String>>,
    }

    /// 資格情報のキーは小文字へ畳む。本番の .dat は Windows のファイル名比較（大小文字を区別しない）
    /// で引かれるので、`smb_SRV_DOCS` と `smb_srv_docs` は同じファイルを指す。それを模す（#2480）。
    fn mock_key(profile: &ConnectionProfile) -> String {
        profile.credential_key().to_lowercase()
    }

    impl SmbStore for MockSmbStore {
        fn load_all(&self) -> Vec<ConnectionProfile> {
            self.profiles.borrow().clone()
        }
        fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
            *self.profiles.borrow_mut() = profiles.to_vec();
            Ok(())
        }
        fn save_credential(
            &self,
            profile: &ConnectionProfile,
            credential: &Credential,
        ) -> Result<(), AppError> {
            self.credentials
                .borrow_mut()
                .insert(mock_key(profile), credential.clone());
            Ok(())
        }
        fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
            if let Some(password) = self
                .legacy_passwords
                .borrow_mut()
                .remove(&mock_key(profile))
            {
                let migrated = Credential::UsernamePassword {
                    username: profile.username.clone().unwrap_or_default(),
                    domain: profile.domain.clone(),
                    password,
                };
                self.credentials
                    .borrow_mut()
                    .insert(mock_key(profile), migrated);
            }
            self.credentials.borrow().get(&mock_key(profile)).cloned()
        }
        fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
            self.credentials.borrow_mut().remove(&mock_key(profile));
            Ok(())
        }
    }

    struct MockSmbDriver {
        connect_result: Option<String>,
        disconnect_result: Option<String>,
        connect_calls: RefCell<Vec<(String, String)>>,
        last_credential: RefCell<Option<(String, String)>>,
        /// 呼ばれるたびに先頭から返す結果。空なら `connect_result` に従う。
        script: RefCell<std::collections::VecDeque<Result<(), AppError>>>,
        /// 各呼び出しで渡された資格情報の (username, password)。資格情報なしは `None`。
        credentials: RefCell<Vec<Option<(String, String)>>>,
    }

    impl MockSmbDriver {
        fn succeeds() -> Self {
            Self {
                connect_result: None,
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }

        fn connect_fails(msg: &str) -> Self {
            Self {
                connect_result: Some(msg.to_string()),
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }

        fn scripted(results: Vec<Result<(), AppError>>) -> Self {
            let driver = Self::succeeds();
            *driver.script.borrow_mut() = results.into();
            driver
        }

        fn disconnect_fails(msg: &str) -> Self {
            Self {
                connect_result: None,
                disconnect_result: Some(msg.to_string()),
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }
    }

    impl SmbDriver for MockSmbDriver {
        fn connect(
            &self,
            server: &str,
            share: &str,
            credential: Option<&Credential>,
        ) -> Result<(), AppError> {
            self.connect_calls
                .borrow_mut()
                .push((server.to_string(), share.to_string()));
            *self.last_credential.borrow_mut() = credential.and_then(|c| match c {
                Credential::UsernamePassword {
                    username, password, ..
                } => Some((username.clone(), password.clone())),
                _ => None,
            });
            self.credentials
                .borrow_mut()
                .push(self.last_credential.borrow().clone());
            if let Some(result) = self.script.borrow_mut().pop_front() {
                return result;
            }
            match &self.connect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string().into(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
        fn disconnect(&self, _server: &str, _share: &str) -> Result<(), AppError> {
            match &self.disconnect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string().into(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
    }

    fn make_connect_result(server: &str, share: &str) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: None,
            save_credentials: false,
        }
    }

    fn make_connect_result_with_creds(
        server: &str,
        share: &str,
        username: &str,
        password: &str,
    ) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: Some(Credential::UsernamePassword {
                username: username.to_string(),
                domain: None,
                password: password.to_string(),
            }),
            save_credentials: true,
        }
    }

    fn saved_password(store: &MockSmbStore, server: &str, share: &str) -> Option<String> {
        let profile = smb_endpoint_profile(server, share);
        match store.load_credential(&profile) {
            Some(Credential::UsernamePassword { password, .. }) => Some(password),
            _ => None,
        }
    }

    // ── テストケース ──────────────────────────────────────────────────────────

    /// add(): 新規接続の追加と永続化が成功するケース
    #[test]
    fn add_new_connection_is_persisted() {
        let store = MockSmbStore::default();
        let result = make_connect_result("myserver", "docs");

        SmbConnectionService::add_impl(&store, &result).unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "myserver");
        assert_eq!(profiles[0].path.as_deref(), Some("docs"));
        assert!(profiles[0].username.is_none());
    }

    /// add(): 同一ホスト名で重複登録したとき既存エントリが上書きされるケース
    #[test]
    fn add_duplicate_server_share_overwrites_existing() {
        let store = MockSmbStore::default();
        let first = make_connect_result_with_creds("srv", "data", "alice", "pass1");
        SmbConnectionService::add_impl(&store, &first).unwrap();

        let second = make_connect_result_with_creds("srv", "data", "bob", "pass2");
        SmbConnectionService::add_impl(&store, &second).unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1, "重複エントリは1件に上書きされるべき");
        assert_eq!(profiles[0].username.as_deref(), Some("bob"));
        assert_eq!(
            saved_password(&store, "srv", "data").as_deref(),
            Some("pass2")
        );
    }

    /// remove(): 存在しない接続を削除しようとしたとき、エラーにならず設定も変化しないケース
    #[test]
    fn remove_nonexistent_connection_is_noop() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::disconnect_fails("no connection");

        // 事前に別のエントリを1件追加
        SmbConnectionService::add_impl(&store, &make_connect_result("other", "share")).unwrap();

        // 存在しないエントリの削除はエラーにならない
        SmbConnectionService::remove_impl(&store, &driver, "ghost", "void").unwrap();

        // 既存エントリは保持されている
        assert_eq!(store.load_all().len(), 1);
    }

    /// remove(): 資格情報も削除されるケース
    #[test]
    fn remove_deletes_credential() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        assert!(saved_password(&store, "srv", "docs").is_some());

        SmbConnectionService::remove_impl(&store, &driver, "srv", "docs").unwrap();

        assert!(store.load_all().is_empty());
        assert!(saved_password(&store, "srv", "docs").is_none());
    }

    /// reconnect(): 認証情報が正しい場合の再接続成功
    #[test]
    fn reconnect_with_saved_credentials_succeeds() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("fileserver", "projects", "user1", "secret"),
        )
        .unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "fileserver", "projects").unwrap();

        let calls = driver.connect_calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], ("fileserver".to_string(), "projects".to_string()));

        // 保存済みの username / password が実際に渡されたことを検証する
        let cred = driver.last_credential.borrow();
        let (username, password) = cred.as_ref().expect("credential が渡されていない");
        assert_eq!(username, "user1");
        assert_eq!(password, "secret");
    }

    /// reconnect(): username 有り・パスワード未保存なら空パスワードで接続する（旧実装踏襲）
    #[test]
    fn reconnect_username_without_saved_password_uses_empty_password() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        // save_credentials=false（パスワードは保存しない）だが username は持つ
        let mut result = make_connect_result_with_creds("srv", "share", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "srv", "share").unwrap();

        let cred = driver.last_credential.borrow();
        let (username, password) = cred.as_ref().expect("credential が渡されていない");
        assert_eq!(username, "alice");
        assert_eq!(password, "");
    }

    /// is_smb_auth_failure(): ログオン失敗とアクセス拒否だけが認証系。67 は共有消失なので含めない
    #[test]
    fn is_smb_auth_failure_classifies_logon_and_access_denied() {
        let conn = |code: Option<u32>| AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        };
        assert!(is_smb_auth_failure(&AppError::SmbAuthError {
            server: "s".into()
        }));
        assert!(is_smb_auth_failure(&conn(Some(5))));
        assert!(!is_smb_auth_failure(&conn(Some(67))));
        assert!(!is_smb_auth_failure(&conn(Some(1244))));
        assert!(!is_smb_auth_failure(&conn(Some(31))));
        assert!(!is_smb_auth_failure(&conn(Some(53))));
        assert!(!is_smb_auth_failure(&conn(None)));
        assert!(!is_smb_auth_failure(&AppError::SmbTimeout {
            server: "s".into()
        }));
    }

    /// needs_connect_dialog(): 認証系に加え、共有名の誤り（67 / 1244, #2491）と、その直後の失敗の残り
    /// （31, #2497）も接続ダイアログへ回す
    #[test]
    fn needs_connect_dialog_includes_share_not_found_not_authenticated_and_gen_failure() {
        let conn = |code: Option<u32>| AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        };
        assert!(needs_connect_dialog(&AppError::SmbAuthError {
            server: "s".into()
        }));
        for code in [5, 31, 67, 1244] {
            assert!(needs_connect_dialog(&conn(Some(code))), "{code}");
        }
        for code in [53, 64, 1219, 1231] {
            assert!(!needs_connect_dialog(&conn(Some(code))), "{code}");
        }
        assert!(!needs_connect_dialog(&conn(None)));
        assert!(!needs_connect_dialog(&AppError::SmbTimeout {
            server: "s".into()
        }));
    }

    /// add(): 保存しない再入力は、古い保存済み資格情報を消す
    #[test]
    fn add_without_save_deletes_stale_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "old"),
        )
        .unwrap();
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("old")
        );

        let mut again = make_connect_result_with_creds("srv", "share", "alice", "new");
        again.save_credentials = false;
        SmbConnectionService::add_impl(&store, &again).unwrap();

        assert_eq!(saved_password(&store, "srv", "share"), None);
    }

    /// add(): 資格情報なしでの再接続成功も、古い保存済み資格情報を消す
    #[test]
    fn add_without_credential_deletes_stale_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "old"),
        )
        .unwrap();

        SmbConnectionService::add_impl(&store, &make_connect_result("srv", "share")).unwrap();

        assert_eq!(saved_password(&store, "srv", "share"), None);
    }

    /// remember_auto_connected(): 既存プロファイルがあれば username も保存済み資格情報も残す
    #[test]
    fn auto_connect_keeps_existing_profile_and_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "saved"),
        )
        .unwrap();

        SmbConnectionService::remember_auto_connected_impl(&store, "srv", "share").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].username.as_deref(), Some("alice"));
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("saved")
        );
    }

    /// remember_auto_connected(): 大小文字だけ違う UNC（`\\SRV\SHARE`）でも既存の接続先とみなし、
    /// 保存済み資格情報を消さず行も増やさない（PR#2484 レビュー P2）
    #[test]
    fn auto_connect_case_variant_keeps_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "saved"),
        )
        .unwrap();

        SmbConnectionService::remember_auto_connected_impl(&store, "SRV", "SHARE").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].username.as_deref(), Some("alice"));
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("saved")
        );
    }

    /// remember_auto_connected(): 未登録の接続先なら username 無しのプロファイルを追加する
    #[test]
    fn auto_connect_adds_profile_when_absent() {
        let store = MockSmbStore::default();

        SmbConnectionService::remember_auto_connected_impl(&store, "srv", "share").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].username.is_none());
    }

    /// has_saved_credential(): 保存済みなら true、「保存しない」で入れ直した後は false
    #[test]
    fn has_saved_credential_reflects_store() {
        let store = MockSmbStore::default();
        assert!(!SmbConnectionService::has_saved_credential_impl(
            &store, "srv", "share"
        ));
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "pw"),
        )
        .unwrap();
        assert!(SmbConnectionService::has_saved_credential_impl(
            &store, "srv", "share"
        ));
    }

    /// reconnect(): username 無しなら credential 無し（ログオンセッションの既定の資格情報）で接続する
    #[test]
    fn reconnect_without_username_passes_no_credential() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(&store, &make_connect_result("srv", "public")).unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "srv", "public").unwrap();

        assert!(driver.last_credential.borrow().is_none());
    }

    /// reconnect(): 接続失敗時にエラーが返却される
    #[test]
    fn reconnect_propagates_connect_error() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::connect_fails("unreachable");

        SmbConnectionService::add_impl(&store, &make_connect_result("badserver", "data")).unwrap();

        let result = SmbConnectionService::reconnect_impl(&store, &driver, "badserver", "data");

        assert!(result.is_err(), "接続失敗時はエラーを返すべき");
        // 設定は変化しない
        assert_eq!(store.load_all().len(), 1);
    }

    fn win32(code: u32) -> AppError {
        AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: Some(code),
        }
    }

    fn pair(username: &str, password: &str) -> Option<(String, String)> {
        Some((username.to_string(), password.to_string()))
    }

    /// auto_connect(): 保存済み資格情報があれば、最初の接続でそれを渡す（#2478）
    #[test]
    fn auto_connect_uses_saved_credential_first() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
    }

    /// auto_connect(): 保存済みが認証で弾かれたら、資格情報なしで試し直す
    /// （ログオン中の資格情報で通る共有を、古い保存済みのせいで開けなくしない）
    #[test]
    fn auto_connect_falls_back_to_no_credential_on_auth_failure() {
        for failure in [AppError::SmbAuthError { server: "s".into() }, win32(5)] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "stale"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(failure), Ok(())]);

            SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
                .unwrap();

            assert_eq!(
                *driver.credentials.borrow(),
                vec![pair("alice", "stale"), None]
            );
            // 何も宣言していない自動接続は、保存済みの username と資格情報に触らない（#2480）
            assert_eq!(store.load_all()[0].username.as_deref(), Some("alice"));
            assert_eq!(
                saved_password(&store, "srv", "docs").as_deref(),
                Some("stale")
            );
        }
    }

    /// auto_connect(): 同じサーバーへ別の資格情報の接続が既にある（1219）なら資格情報なしへ進む
    #[test]
    fn auto_connect_falls_back_on_1219() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::scripted(vec![Err(win32(1219)), Ok(())]);

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(
            *driver.credentials.borrow(),
            vec![pair("alice", "secret"), None]
        );
    }

    /// auto_connect(): 資格情報で直らない失敗は 2 回目を試さずに返す（UI スレッドの待ちを倍にしない）
    #[test]
    fn auto_connect_returns_other_errors_without_retry() {
        for code in [31, 53, 67, 1231, 1244] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(win32(code)), Ok(())]);

            let result = SmbConnectionService::auto_connect_impl(
                &store,
                &driver,
                &no_rejected(),
                "srv",
                "docs",
            );

            assert!(
                matches!(result, Err(AppError::SmbConnectionError { win32_code: Some(c), .. }) if c == code),
                "{code}: {result:?}"
            );
            assert_eq!(driver.credentials.borrow().len(), 1, "{code}");
        }
    }

    /// auto_connect(): 保存済みが無ければ従来どおり資格情報なしで 1 回だけ試し、成功を記録する
    #[test]
    fn auto_connect_without_saved_uses_no_credential_and_remembers() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![None]);
        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "srv");
    }

    /// auto_connect(): username だけ保存されてパスワードが無いときは、［再接続］の
    /// 「username + 空パスワード」を使わず資格情報なしで試す
    #[test]
    fn auto_connect_ignores_username_without_saved_password() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "docs", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![None]);
    }

    /// auto_connect(): アドレスバーの入力の大小文字が保存時と違っても保存済みを引く
    #[test]
    fn auto_connect_matches_endpoint_ignoring_case() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "SRV", "DOCS")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
        assert_eq!(store.load_all().len(), 1, "行を増やさない");
    }

    /// auto_connect(): 保存済みで成功したらプロファイルと資格情報はそのまま
    #[test]
    fn auto_connect_saved_success_keeps_profile_and_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let before = store.load_all();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(store.load_all(), before);
        assert_eq!(
            saved_password(&store, "srv", "docs").as_deref(),
            Some("secret")
        );
    }

    fn no_rejected() -> Mutex<HashSet<String>> {
        Mutex::default()
    }

    /// auto_connect(): アカウント側の状態で弾かれた失敗（期限切れ・ロックアウト等）でも資格情報なしへ進む
    #[test]
    fn auto_connect_falls_back_on_account_state_failures() {
        for code in [1327, 1330, 1331, 1793, 1909] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "expired"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(win32(code)), Ok(())]);

            SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
                .unwrap_or_else(|e| panic!("{code}: {e:?}"));

            assert_eq!(
                *driver.credentials.borrow(),
                vec![pair("alice", "expired"), None],
                "{code}"
            );
        }
    }

    /// auto_connect(): 弾かれた保存済みは同じプロセスでは二度と送らない（誤ったパスワードの試行を
    /// 積み上げてドメインのロックアウトを誘発しない）。大小文字違いの入力でも同じ接続先とみなす
    #[test]
    fn auto_connect_does_not_resend_rejected_saved_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "stale"),
        )
        .unwrap();
        let rejected = no_rejected();
        let first = MockSmbDriver::scripted(vec![
            Err(AppError::SmbAuthError { server: "s".into() }),
            Ok(()),
        ]);
        SmbConnectionService::auto_connect_impl(&store, &first, &rejected, "srv", "docs").unwrap();

        let second = MockSmbDriver::succeeds();
        SmbConnectionService::auto_connect_impl(&store, &second, &rejected, "SRV", "DOCS").unwrap();

        assert_eq!(*second.credentials.borrow(), vec![None]);
    }

    /// auto_connect(): 1219 は保存済みが誤っている証拠ではないので、次も保存済みを試す
    #[test]
    fn auto_connect_1219_does_not_mark_saved_as_rejected() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let rejected = no_rejected();
        let first = MockSmbDriver::scripted(vec![Err(win32(1219)), Ok(())]);
        SmbConnectionService::auto_connect_impl(&store, &first, &rejected, "srv", "docs").unwrap();

        let second = MockSmbDriver::succeeds();
        SmbConnectionService::auto_connect_impl(&store, &second, &rejected, "srv", "docs").unwrap();

        assert_eq!(*second.credentials.borrow(), vec![pair("alice", "secret")]);
    }

    /// auto_connect(): 旧形式の .dat はプロファイルの username で読む（接続先だけの最小プロファイルで
    /// 読むと username が空のまま新形式へ書き戻され、以後［再接続］も通らなくなる）
    #[test]
    fn auto_connect_reads_legacy_credential_with_profile_username() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "docs", "alice", "unused");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let profile = store.load_all()[0].clone();
        store
            .legacy_passwords
            .borrow_mut()
            .insert(mock_key(&profile), "legacy".into());
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "SRV", "DOCS")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "legacy")]);
    }

    /// auto_connect(): .dat だけ残ってプロファイルが無い接続先へ保存済みで通ったら、接続一覧に行を足す
    /// （行が無いと［削除］で .dat を消す入口が無い）
    #[test]
    fn auto_connect_saved_success_remembers_missing_profile() {
        let store = MockSmbStore::default();
        store
            .save_credential(
                &smb_endpoint_profile("srv", "docs"),
                &Credential::UsernamePassword {
                    username: "alice".into(),
                    domain: None,
                    password: "secret".into(),
                },
            )
            .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
        assert_eq!(store.load_all().len(), 1);
    }

    /// reconnect(): username の代替（パスワード未保存）も接続先を大小文字を区別せずに引く
    #[test]
    fn reconnect_username_fallback_ignores_case() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "share", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::reconnect_impl(&store, &driver, "SRV", "SHARE").unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "")]);
    }
}
