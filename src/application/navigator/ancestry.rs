//! Building the ancestor chain (#676).
//!
//! Builds the sequence "topmost ancestor → … → itself" from a given `VirtualPath`.
//! The tree view's auto-expansion (`sync_tree_with_current_path`) and the address bar's breadcrumb
//! (#676) need the **same sequence**, so it is gathered into a single pure function.
//!
//! Simply following [`VirtualPath::parent`] is not enough. `parent()` cuts off asymmetrically per
//! variant: the SharePoint library root and the OneDrive root do not connect to `cloud://` and
//! break off by returning `None` (`virtual_path/ops.rs`). Google Drive / Box / Dropbox, on the
//! other hand, connect all the way to `cloud://`. The job here is to fill this gap with the unified
//! scheme registry's [`root_vpath_for_service`] and an explicit addition of `cloud://`.
//!
//! Layer placement: it depends on the scheme registry (`scheme_registry`) and the pseudo-root
//! constants, so it cannot go in domain, and is placed in the application layer, the same as the
//! registry.

use super::root_vpath_for_service;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
};
use std::path::PathBuf;

/// Whether `path` is a SharePoint / OneDrive pseudo root (the `Physical` representation).
///
/// Their entity is `Physical`, so [`VirtualPath::is_cloud`] does not return true for them.
/// Used together only for deciding whether `cloud://` should be an ancestor.
fn is_pseudo_cloud_root(path: &VirtualPath) -> bool {
    matches!(path, VirtualPath::Physical(p) if {
        let s = p.to_string_lossy();
        s == SHAREPOINT_ROOT_PATH || s.starts_with(SHAREPOINT_SITE_PREFIX) || s == ONEDRIVE_ROOT_PATH
    })
}

/// Returns the ancestor chain of `current` in the order **topmost ancestor first, `current` itself
/// last**.
///
/// The return value always contains at least one element (at minimum `current` itself).
///
/// - Follow `parent()` as far as it goes (the parent `drives://` of a drive root `C:\` etc. enters
///   here)
/// - Under an ordinary SharePoint site, the intermediate "site" node is supplied
/// - Under a cloud, the service's own root pseudo node is supplied (because some variants have
///   `parent()` break off at `None`. OneDrive personal/business are folded into a synthetic root)
/// - Under a cloud, the "Cloud Drives" section heading `cloud://` is supplied as the topmost
pub fn ancestor_chain(current: &VirtualPath) -> Vec<VirtualPath> {
    let mut chain: Vec<VirtualPath> = vec![current.clone()];

    let mut temp_path = current.clone();
    while let Some(parent) = temp_path.parent() {
        chain.push(parent.clone());
        temp_path = parent;
    }

    // SharePoint has an intermediate "site" node, so only under an ordinary site is the site node
    // added as a parent (the root addition common to the clouds is gathered into the
    // service_type-driven code below, #780).
    if matches!(current, VirtualPath::SharePoint { .. }) {
        let url = current.to_canonical_url();
        if let Some((site_url, _, _)) = VirtualPath::parse_sharepoint_url_parts(&url)
            && site_url.contains('/')
        {
            chain.push(VirtualPath::Physical(PathBuf::from(format!(
                "{SHAREPOINT_SITE_PREFIX}{site_url}"
            ))));
        }
    }

    // Under a cloud, the service's own root pseudo node is added as an ancestor. The former
    // per-variant run of five `if`s (which had a record of missed additions, #657) is gathered into
    // a single root_vpath lookup in the unified scheme registry (#780).
    //
    // However, **do not add an ancestor that `parent()` already returned**. For Google Drive / Box
    // / Dropbox, `parent()` of the root returns `cloud://`, so the `while` above has already lined
    // up "root → cloud://", and adding unconditionally would duplicate the whole hierarchy as
    // `cloud > root > cloud > root > child`. The supplement is needed only for the SharePoint
    // library root and the OneDrive root, where `parent()` breaks off at `None`.
    if let Some(service) = current.service_type()
        && let Some(root) = root_vpath_for_service(service)
        && !chain.contains(&root)
    {
        chain.push(root);
    }

    // Under a cloud, the "Cloud Drives" section heading (cloud://, #656) is also included as an
    // ancestor. "Is it a cloud" is deferred to the single definition on VirtualPath (is_cloud,
    // #777), and only the pseudo roots of the Physical representation (SharePoint root/site,
    // OneDrive root) are additionally checked. Here too, for the same reason as above, it is not
    // added if already present.
    let cloud_root = VirtualPath::Physical(PathBuf::from(CLOUD_ROOT_PATH));
    if (current.is_cloud() || is_pseudo_cloud_root(current)) && !chain.contains(&cloud_root) {
        chain.push(cloud_root);
    }

    // Up to here the items were pushed in the order "self → ancestors", so reverse it so the
    // topmost comes first.
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::SearchQuery;

    /// Reduces the ancestor chain to a sequence of canonical URLs to make it easy to compare.
    fn urls(path: &VirtualPath) -> Vec<String> {
        ancestor_chain(path)
            .iter()
            .map(|p| p.to_canonical_url())
            .collect()
    }

    #[test]
    fn local_path_chains_up_to_drives_section() {
        let path = VirtualPath::from_string(r"C:\Users\test\Documents");
        let chain = ancestor_chain(&path);

        // The topmost is the "Drives" section, and the last is itself
        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("drives://".to_string())
        );
        assert_eq!(chain.last(), Some(&path));
        // drives:// > C:\ > C:\Users > C:\Users\test > C:\Users\test\Documents
        assert_eq!(chain.len(), 5);
    }

    #[test]
    fn drive_root_has_drives_section_as_only_ancestor() {
        let path = VirtualPath::from_string(r"C:\");
        // The canonical URL of a local path is in the file:/// form (display.rs)
        assert_eq!(
            urls(&path),
            vec!["drives://".to_string(), "file:///C:/".to_string()]
        );
    }

    /// The entity of WSL is a real UNC path, so just following `parent()` connects all the way to
    /// the "WSL" section (no completion like the clouds' is needed). #658.
    #[test]
    fn wsl_path_chains_up_to_wsl_section() {
        let path = VirtualPath::from_string(r"\\wsl.localhost\Ubuntu\home\user");
        let chain = ancestor_chain(&path);

        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("wsl://".to_string()),
            "the topmost is the WSL section: {:?}",
            urls(&path)
        );
        assert_eq!(chain.last(), Some(&path));
        // wsl:// > \\wsl.localhost\Ubuntu > ...\home > ...\home\user
        assert_eq!(chain.len(), 4, "chain={:?}", urls(&path));
        assert_no_duplicates(&path);
    }

    /// #1489: the parent of a general UNC share root is the server `\\server`, and its parent is
    /// the shell's "Network" node, so the chain starts from the Network node (it does not include
    /// `drives://`). In #2107 it started from the share root itself. That it does not include
    /// `drives://` is unchanged—— including it would make the tree sync (`sync_tree_to_current`)
    /// `Reload` the drive list on every UNC transition.
    #[test]
    fn unc_share_chain_starts_at_the_network_node() {
        let path = VirtualPath::from_string(r"\\server\share\a\b");
        let chain = ancestor_chain(&path);

        assert_eq!(
            urls(&path),
            vec![
                "shell://::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}".to_string(),
                "file://server".to_string(),
                "file://server/share/".to_string(),
                "file://server/share/a".to_string(),
                "file://server/share/a/b".to_string(),
            ],
            "chain={:?}",
            urls(&path)
        );
        assert_eq!(chain.len(), 5, "chain={:?}", urls(&path));
        assert_eq!(chain.last(), Some(&path));
        assert!(
            !urls(&path).contains(&"drives://".to_string()),
            "drives:// is a false level that contains only drive letters, so it is not included: {:?}",
            urls(&path)
        );
        assert_no_duplicates(&path);
    }

    /// A path inside a WPD device connects all the way to the "Devices" section `devices://` just
    /// by following `parent()` (unlike WSL, whose entity is `Physical`, no dedicated completion is
    /// needed). #1401.
    #[test]
    fn wpd_path_chains_up_to_devices_section() {
        let path = VirtualPath::from_string("wpd://dev/a");
        assert_eq!(
            urls(&path),
            vec![
                "devices://".to_string(),
                "wpd://dev/".to_string(),
                "wpd://dev/a".to_string(),
            ]
        );
        assert_eq!(ancestor_chain(&path).last(), Some(&path));
        assert_no_duplicates(&path);
    }

    #[test]
    fn section_root_is_its_own_chain() {
        // A section heading itself has no parent (None in ops.rs)
        for root in [
            "drives://",
            "cloud://",
            "pinned://",
            "sync://",
            "wsl://",
            "devices://",
        ] {
            let path = VirtualPath::from_string(root);
            assert_eq!(urls(&path), vec![root.to_string()], "root={root}");
        }
    }

    /// The same level must not appear twice in the chain.
    ///
    /// A test that looks only at the first and last would let through a case where an ancestor is
    /// duplicated wholesale in the middle (it actually missed `cloud > root > cloud > root >
    /// child`).
    fn assert_no_duplicates(path: &VirtualPath) {
        let chain = ancestor_chain(path);
        for (i, a) in chain.iter().enumerate() {
            for b in chain.iter().skip(i + 1) {
                assert_ne!(a, b, "there is a duplicated level: {:?}", urls(path));
            }
        }
    }

    #[test]
    fn google_drive_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("gdrive://root");
        let child = root
            .id_based_child("gdrive://abc123", "作業フォルダー")
            .expect("gdrive child");

        let chain = ancestor_chain(&child);

        // The parent() of the GD root already returns cloud://, so the completion must not stack on
        // top of it. The expectation is exactly three levels: cloud:// > Google Drive > working
        // folder.
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn box_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("box://0");
        let child = root.id_based_child("box://999", "案件").expect("box child");

        let chain = ancestor_chain(&child);
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn pcloud_chain_is_exactly_cloud_root_then_child() {
        let root = VirtualPath::from_string("pcloud://d0");
        let child = root
            .id_based_child("pcloud://d999", "案件")
            .expect("pcloud child");

        let chain = ancestor_chain(&child);
        assert_eq!(chain.len(), 3, "chain={:?}", urls(&child));
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain[1], root);
        assert_eq!(chain[2], child);
        assert_no_duplicates(&child);
    }

    #[test]
    fn cloud_roots_are_not_duplicated_for_any_service() {
        // In the kinds where parent() connects all the way to cloud:// (GD/Box/pCloud/Dropbox), the
        // completion must not be doubled
        for root in [
            "gdrive://root",
            "box://0",
            "pcloud://d0",
            "https://www.dropbox.com/home",
        ] {
            let path = VirtualPath::from_string(root);
            let chain = ancestor_chain(&path);
            assert_eq!(
                chain.len(),
                2,
                "root={root} should be two levels, cloud:// > itself: {:?}",
                urls(&path)
            );
            assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
            assert_no_duplicates(&path);
        }
    }

    #[test]
    fn onedrive_root_gets_service_root_supplemented() {
        // The parent() of the OneDrive drive root breaks off at None, so if the completion did not
        // work, the chain would be just the one item itself, and the breadcrumb would lose the
        // upper levels
        let path = VirtualPath::OneDrive {
            url: "https://onedrive.live.com".to_string(),
        };
        let chain = ancestor_chain(&path);

        assert!(
            chain.len() >= 2,
            "the completion of the parent() break is not working: {:?}",
            urls(&path)
        );
        assert_eq!(chain[0], VirtualPath::from_string("cloud://"));
        assert_eq!(chain.last(), Some(&path));
        assert_no_duplicates(&path);
    }

    /// Directly under the root of personal OneDrive, the chain connects to the pseudo root through
    /// the drive root `https://onedrive.live.com` (#2790). While `parent()` returned that the
    /// directly-under item has no parent, the drive root was missing and the chain was `cloud:// >
    /// onedrive-root:// > child`.
    #[test]
    fn onedrive_consumer_root_child_chains_through_drive_root() {
        let path = VirtualPath::from_string("https://onedrive.live.com/nf-verify-2781");
        assert_eq!(
            urls(&path),
            vec![
                "cloud://".to_string(),
                ONEDRIVE_ROOT_PATH.to_string(),
                "https://onedrive.live.com".to_string(),
                "https://onedrive.live.com/nf-verify-2781".to_string(),
            ]
        );
        assert_no_duplicates(&path);
    }

    #[test]
    fn cloud_section_is_topmost_for_pseudo_cloud_roots() {
        // A pseudo root of the Physical representation gets false from is_cloud(), so check that
        // the dedicated check works
        for root in [SHAREPOINT_ROOT_PATH, ONEDRIVE_ROOT_PATH] {
            let path = VirtualPath::from_string(root);
            let urls = urls(&path);
            assert_eq!(
                urls.first(),
                Some(&"cloud://".to_string()),
                "pseudo root={root} should hang under cloud://, got {urls:?}"
            );
        }
    }

    #[test]
    fn search_chain_hangs_under_its_base() {
        let base = VirtualPath::from_string(r"C:\Users\test");
        let search = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("report")),
        };

        let chain = ancestor_chain(&search);
        assert_eq!(chain.last(), Some(&search));
        // The parent of search:// is base, so the chain of base is prepended as it is
        assert_eq!(chain[chain.len() - 2], base);
        assert_eq!(
            chain.first().map(|p| p.to_canonical_url()),
            Some("drives://".to_string())
        );
    }

    /// **Do not line up nonexistent nodes** in the breadcrumb of a sharing link (#1796).
    ///
    /// While `parent()` broke the structure and wrote it back, the ancestor chain of a sharing link
    /// was `%3Af%3A > %3Af%3A/s > %3Af%3A/s/Team > itself` — all places that cannot be opened,
    /// where a breadcrumb click and the tree's auto-expansion would try to go. This is the **point
    /// reached from the pane side** ([`ancestor_chain`] is the only sequence shared by the
    /// breadcrumb and the tree sync).
    ///
    /// An implementation returning `Some(itself)` would never stop the `while let Some(parent)`
    /// above, so it must be this form (cut off with `None`).
    #[test]
    fn sharing_link_chain_has_no_fabricated_ancestors() {
        for (url, service_root) in [
            (
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
                SHAREPOINT_ROOT_PATH,
            ),
            (
                "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
                ONEDRIVE_ROOT_PATH,
            ),
            ("https://1drv.ms/f/s!abcd?e=xyz", ONEDRIVE_ROOT_PATH),
        ] {
            let path = VirtualPath::from_string(url);
            let chain = urls(&path);
            assert_eq!(
                chain,
                vec![
                    CLOUD_ROOT_PATH.to_string(),
                    service_root.to_string(),
                    url.to_string(),
                ],
                "the ancestors of a sharing link are only 'cloud > service root > itself': {url}"
            );
            assert_no_duplicates(&path);
        }
    }

    #[test]
    fn chain_is_never_empty() {
        // Whatever the variant, at least "itself" is returned
        let path = VirtualPath::from_string("pinned://");
        assert_eq!(ancestor_chain(&path).len(), 1);
    }
}
