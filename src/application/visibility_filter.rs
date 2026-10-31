//! The entry for applying the visibility filter at enumeration time (#835 hidden attribute + #1457
//! always-hidden patterns).
//!
//! The body of the rules ([`VisibilityFilter`], [`admits`](VisibilityFilter::admits)) is in
//! [`crate::domain::visibility_filter`] (placed on the domain side so that a recursive enumeration
//! can receive it via `ListingSink`, #2338). Here we hold the material for resolution (a
//! [`VisibilitySource`]) of which path and which settings to look up.
//!
//! The entrances that apply the enumeration filter are the list pane ([`StreamingSink::push_batch`]
//! (crate::application::navigator)), the tree expansion job
//! ([`TreeExpansionJob::new_for_directory`](crate::application::job_manager::jobs::TreeExpansionJob::new_for_directory)),
//! and the tree synchronous reload (`refresh_tree_path`), three places, and the decision is
//! gathered into this one function ([`admits`](VisibilityFilter::admits)) (the lesson of #835,
//! where fixing only one side leaked).

use crate::domain::config::AppConfig;
use crate::domain::name_matcher::NameMatcher;
use crate::domain::virtual_path::VirtualPath;
pub use crate::domain::visibility_filter::VisibilityFilter;
use std::sync::Arc;

/// The material for resolution, which leaves for later **which path** the enumeration filter is
/// looked up by (#2265).
///
/// The per-folder "show hidden files" is looked up by the canonical URL of the settled path (the
/// `folder_views` matching does fold case differences (#2302) but does not fold other notations
/// such as 8.3 short names). However, the settled path of Push / Settle is not known until the
/// worker-side `list_for_request` rewrites it to the real notation just before enumeration.
/// Correcting it on the UI thread (`canonicalize_path`) can stall for tens of seconds on SMB, so
/// the UI thread only gathers the material, and the lookup is done with [`resolve`](Self::resolve)
/// on the side where the path to enumerate has been decided.
///
/// Back when it was looked up on the UI thread in the notation as typed, typing `C:\TMP\NFCS60`
/// would settle with the notation corrected to `C:\tmp\NfCs60`, yet for that one listing the
/// per-folder setting was missed.
#[derive(Clone, Default)]
pub struct VisibilitySource {
    /// The setting that looks up `show_hidden` in the order per-folder -> global default. `None`
    /// means the setting is not wired in (tests etc.) = `false`.
    pub config: Option<Arc<AppConfig>>,
    /// A temporary override of the tab (the toggle for showing hidden files in search results). It
    /// affects only `show_hidden`, and only when the key's canonical URL matches the path being
    /// looked up.
    pub show_hidden_override: Option<(String, bool)>,
    /// The always-hidden patterns (#1457). Not per folder, so they are carried as they are.
    pub hide: Option<Arc<NameMatcher>>,
}

impl VisibilitySource {
    /// Settles the filter for listing `path`. The resolution of the enumeration filter is this one
    /// place.
    pub fn resolve(&self, path: &VirtualPath) -> VisibilityFilter {
        let url = path.to_canonical_url();
        let show_hidden = match &self.show_hidden_override {
            Some((key, value)) if *key == url => *value,
            _ => self
                .config
                .as_ref()
                .and_then(|c| c.resolved_show_hidden(&url))
                .unwrap_or(false),
        };
        VisibilityFilter {
            show_hidden,
            hide: self.hide.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The temporary override of a tab takes priority over the setting only when the URL matches,
    /// and when it does not match it falls to the setting (`false` if none). Failure condition: the
    /// override is applied without looking at the URL / the override loses to the setting.
    #[test]
    fn source_override_applies_only_to_matching_url() {
        let dir = VirtualPath::from_physical(PathBuf::from(r"C:\dir"));
        let url = dir.to_canonical_url();
        let mut config = AppConfig::default();
        config.set_folder_show_hidden(url.clone(), true);

        let none = VisibilitySource::default();
        assert!(!none.resolve(&dir).show_hidden, "no setting is false");

        let saved = VisibilitySource {
            config: Some(Arc::new(config)),
            ..Default::default()
        };
        assert!(
            saved.resolve(&dir).show_hidden,
            "the per-folder setting is looked up"
        );

        let overridden = VisibilitySource {
            show_hidden_override: Some((url, false)),
            ..saved.clone()
        };
        assert!(
            !overridden.resolve(&dir).show_hidden,
            "an override matching the URL takes priority over the setting"
        );

        let stale = VisibilitySource {
            show_hidden_override: Some(("search://other?q=x".to_string(), false)),
            ..saved
        };
        assert!(
            stale.resolve(&dir).show_hidden,
            "an override with a different URL is ignored"
        );
    }
}
