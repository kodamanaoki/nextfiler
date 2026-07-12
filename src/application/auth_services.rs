use crate::application::auth_service::AuthService;
use crate::domain::auth::ServiceType;
use std::collections::HashMap;
use std::sync::Arc;

/// アプリ全体で共有する `AuthService` レジストリ。
///
/// [`ServiceType`] をキーに、起動時に構築した各サービスの `AuthService` を保持し、
/// 全層（ルーター／ペイン／タブ／ナビゲーター／`WindowServices`）が単一の
/// `Arc<AuthServices>` を共有する。これにより、依存を 1 つ増やしても各層の
/// コンストラクタ・シグネチャを貫通修正する必要がなくなる（旧: 6 個の
/// `Option<Arc<AuthService>>` 引数を全層でバケツリレー）。
///
/// [`CloudFileSystems`](crate::application::navigator::CloudFileSystems) と同型の
/// 共有スロットだが、こちらは **起動時に構築後は不変**（ログイン／ログアウトは
/// `AuthService` 内部のトークン状態を変えるだけでレジストリの構成は変わらない）ため、
/// `RwLock` を持たない読み取り専用マップとする。
///
/// SharePoint と OneDrive for Business は同一の Azure AD テナントで認証できるため、
/// 単一の `AuthService` インスタンスを [`ServiceType::SharePoint`] と
/// [`ServiceType::OneDriveBusiness`] の 2 キーへ共有登録する（インスタンス同一性は
/// `Arc::ptr_eq` で保たれる）。
#[derive(Default)]
pub struct AuthServices {
    map: HashMap<ServiceType, Arc<AuthService>>,
}

impl AuthServices {
    pub fn new() -> Self {
        Self::default()
    }

    /// サービス種別に `AuthService` を登録する。同一 `Arc` を複数キーへ登録してよい
    /// （SharePoint / OneDriveBusiness の共有など）。
    pub fn insert(&mut self, service: ServiceType, auth: Arc<AuthService>) {
        self.map.insert(service, auth);
    }

    /// サービス種別に対応する `AuthService` を返す（未登録なら `None`）。
    pub fn get(&self, service: ServiceType) -> Option<Arc<AuthService>> {
        self.map.get(&service).cloned()
    }
}
