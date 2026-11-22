use crate::application::auth_service::AuthService;
use crate::domain::auth::ServiceType;
use std::collections::HashMap;
use std::sync::Arc;

/// The `AuthService` registry shared across the whole app.
///
/// Keyed by [`ServiceType`], it holds the `AuthService` of each service built at startup, and
/// every layer (router / pane / tab / navigator / `WindowServices`) shares a single
/// `Arc<AuthServices>`. This removes the need to patch the constructors and signatures of every
/// layer when one more dependency is added (formerly: six `Option<Arc<AuthService>>` arguments
/// were passed hand to hand through every layer).
///
/// It is a shared slot of the same kind as
/// [`CloudFileSystems`](crate::application::navigator::CloudFileSystems), but this one is
/// **immutable once built at startup** (sign-in / sign-out only change the token state inside
/// `AuthService`; the composition of the registry does not change), so it is a read-only map
/// without an `RwLock`.
///
/// SharePoint and OneDrive for Business can authenticate against the same Azure AD tenant, so a
/// single `AuthService` instance is registered under both [`ServiceType::SharePoint`] and
/// [`ServiceType::OneDriveBusiness`] (instance identity is kept with
/// `Arc::ptr_eq`).
#[derive(Default)]
pub struct AuthServices {
    map: HashMap<ServiceType, Arc<AuthService>>,
}

impl AuthServices {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an `AuthService` for a service type. The same `Arc` may be registered under
    /// several keys (e.g. sharing between SharePoint / OneDriveBusiness).
    pub fn insert(&mut self, service: ServiceType, auth: Arc<AuthService>) {
        self.map.insert(service, auth);
    }

    /// Waits, up to `timeout` in all, for the sign-out clears of every service still running on
    /// their workers (#3181 review), and says whether they all finished. For the exit; see
    /// [`AuthService::wait_for_sign_out_clears`].
    ///
    /// Every service is visited even after one has run out of time: past the deadline the others
    /// return at once, and each records its own unfinished sign-outs — stopping at the first would
    /// leave the later services' signed-out sessions to be restored.
    pub fn wait_for_sign_out_clears(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let finished: Vec<bool> = self
            .map
            .values()
            .map(|auth| auth.wait_for_sign_out_clears(deadline))
            .collect();
        finished.into_iter().all(|f| f)
    }

    /// Returns the `AuthService` for a service type (`None` if unregistered).
    pub fn get(&self, service: ServiceType) -> Option<Arc<AuthService>> {
        self.map.get(&service).cloned()
    }
}
