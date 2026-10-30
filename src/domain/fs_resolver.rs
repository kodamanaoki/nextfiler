//! A one-way entry point that resolves a location ([`VirtualPath`]) into a [`FileSystem`] that can
//! actually read that place (#652 / #1318).
//!
//! An implementation that reads only local files can just hold `local_fs` directly, but to read the
//! cloud (Google Drive / OneDrive / SharePoint / Dropbox / Box) or a connection file system, it needs
//! that FS with its authenticated token and connection cache. Creation is lazy and
//! authentication-dependent, and the `SchemeProvider` registry (application layer) already holds
//! that wiring. This trait is **the entry point for going back there to resolve**, so that the
//! pseudo FSes on the infrastructure side do not depend on the concrete registry of the application
//! layer.
//!
//! # There are three users
//!
//! - **The origin of a search** (the backend of `search://`, #652) ... resolved only once, and
//!   afterwards that one base FS is used for traversal and delegation.
//! - **Items of tag aggregation** (`tag://{id}`, #1318) ... resolved **per item**. The attached
//!   items are everywhere, so a single base cannot represent them. The entity is looked up by the
//!   following `get_item`, so it uses
//!   [`resolve_location_unverified`](LocationFileSystemResolver::resolve_location_unverified),
//!   which has no gatekeeper (#2142).
//! - **Tag cleanup** (#1319 / #2138) ... resolved per attachment key on a background thread, and
//!   the entity is confirmed with `try_exists`. For the same reason as the aggregation items, it
//!   uses `resolve_location_unverified` without a gatekeeper.
//!
//! Only the origin of a search calls the gatekeeper-equipped
//! [`resolve_location`](LocationFileSystemResolver::resolve_location).
//!
//! The reason a separate trait is not given to each user (it was once named `SearchBaseResolver`,
//! dedicated to search) is that **the same single implementation** (`SchemeLocationResolver`)
//! answers all of them. If the names and methods were split, fixing the contract of one would leave
//! the other behind.
//!
//! # Within one traversal, the FS of the same archive is shared (#2146)
//!
//! The trait itself does not pass the context of the current location (see below), but the
//! enumeration of tag aggregation and tag cleanup **traverse the attachment keys in bulk**, so if
//! there are N keys that point at the same archive (`archive_path`), the archive FS would be created
//! N times. The traversing side wraps with [`ScopedLocationResolver`], and **only within that
//! traversal** shares the FS per `archive_path`.
//!
//! What it helps is **nested archives** — without sharing, the parent is opened for each item and
//! the inner one is written out to a temporary file (`spill_to_temp`). Creating the FS of a physical
//! archive only selects a provider and assembles a struct, with no I/O, and the following
//! `get_item` / `try_exists` opening the archive for each item and enumerating the parent **does not
//! change even with sharing** (`ArchiveFileSystem` has no memory of entries). Reducing the reopening
//! of physical archives is a separate matter.

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;

/// Resolves a location into a [`FileSystem`] that can read it.
///
/// Resolution is treated the same as resolution "at a time when we are nowhere yet", and **the
/// context of the current location is not passed**. This is because the target is restored from a
/// URL regardless of the current location, and there is no basis for applying a context-dependent
/// optimization such as reusing an archive FS (the same reason as #1199).
pub trait LocationFileSystemResolver: Send + Sync {
    /// Returns an `FileSystem` that can read `location`. For a cloud that is not signed in or not
    /// configured, it returns **the same error** as when navigating directly to that place.
    fn resolve_location(&self, location: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>;

    /// Returns an `FileSystem` that can read the **place** of `location`, but does not confirm the
    /// existence of `location` itself (#2138). [`resolve_location`](Self::resolve_location) has a
    /// gatekeeper for "does that path exist" for archives (`archive://`) and the shell
    /// (`shell://`), and returns `PathNotFound` if it does not. When the caller looks up existence
    /// itself (`get_item` for tag aggregation items, `try_exists` for tag cleanup. #2142 / #2138),
    /// that gatekeeper is doubled, and for an archive the same archive is opened twice, and the
    /// distinction between the gatekeeper's `Err` and "certainly does not exist" does not reach the
    /// caller. The error contract is the same as `resolve_location` (not signed in / not configured
    /// give the same `Err`).
    fn resolve_location_unverified(
        &self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}

/// A resolution entry that shares the archive FS for keys pointing at the same archive within the
/// scope of one traversal (tag aggregation enumeration, tag cleanup) (#2146).
///
/// [`LocationFileSystemResolver`] has no context of the current location, so every time an
/// `archive://` key is resolved, `ArchiveSchemeProvider` recreates the archive FS. If one
/// traversal's worth is wrapped with this type, keys whose `archive_path` of `VirtualPath::Archive`
/// is **equal under `==`** (the same comparison the navigator uses when it reuses an FS for movement
/// within the same archive) get the FS resolved first, as is.
///
/// # Why `ResolveContext::current` is not filled in (the difference from #1199)
///
/// The accident of #1199 was the shape of "passing the resolution target itself as the current
/// location", where the reuse condition that looks only at the path became true and **an FS that is
/// not the FS of that archive** was returned. The FSes that enter the table here are only those
/// obtained by actually resolving a key having that `archive_path`, so what is returned is always
/// the FS of that archive.
///
/// # It is not kept across traversals
///
/// The lifetime of the table is the lifetime of this value = one traversal. It is recreated at every
/// enumeration so that it does not keep returning an old FS even if the archive file is replaced
/// (the same reason the navigator does not treat "no current location" as the same path). A failure
/// of resolution is not put into the table — the next key is resolved again, and its `Err` is
/// returned to the caller.
///
/// Conversely, during a traversal all the resolved archive FSes (together with the temporary
/// directories, for nested ones) stay alive. The simultaneous residence of temporary files increases
/// compared to before, when each was dropped per key, but it is by the number of archive kinds (not
/// the number of keys), and all of it disappears when the traversal ends.
///
/// Variants other than archives pass through. For cloud and connection file systems, the provider side
/// holds them per connection, and resolution is a table lookup, so there is no point in sharing.
pub struct ScopedLocationResolver<'a> {
    inner: &'a dyn LocationFileSystemResolver,
    /// `archive_path` → the FS of that archive. `VirtualPath` has no `Hash`, so a linear search is
    /// used (few kinds of archives appear in one traversal).
    archives: Vec<(VirtualPath, Arc<dyn FileSystem>)>,
}

impl<'a> ScopedLocationResolver<'a> {
    pub fn new(inner: &'a dyn LocationFileSystemResolver) -> Self {
        Self {
            inner,
            archives: Vec::new(),
        }
    }

    /// The same contract as [`LocationFileSystemResolver::resolve_location_unverified`], except that
    /// only archive keys share the FS already resolved within this traversal.
    pub fn resolve_unverified(
        &mut self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Archive { archive_path, .. } = location else {
            return self.inner.resolve_location_unverified(location);
        };
        if let Some((_, fs)) = self
            .archives
            .iter()
            .find(|(known, _)| known == archive_path.as_ref())
        {
            return Ok(fs.clone());
        }
        let fs = self.inner.resolve_location_unverified(location)?;
        self.archives
            .push((archive_path.as_ref().clone(), fs.clone()));
        Ok(fs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A resolution entry that creates and returns a new FS on every resolution and records the
    /// calls. A key that prefix-matches `fail` returns `Err`.
    struct FreshEveryTime {
        calls: Mutex<Vec<String>>,
        fail: Vec<String>,
    }

    impl FreshEveryTime {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail: Vec::new(),
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl LocationFileSystemResolver for FreshEveryTime {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            panic!(
                "a traversal does not go through the gatekeeper-equipped resolve_location: {}",
                location.to_canonical_url()
            );
        }
        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            let url = location.to_canonical_url();
            self.calls.lock().unwrap().push(url.clone());
            if self.fail.iter().any(|f| url.starts_with(f.as_str())) {
                return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
            }
            Ok(Arc::new(MockFileSystem::new(vec![])))
        }
    }

    const A_ZIP: &str = r"C:\x\a.zip";
    const B_ZIP: &str = r"C:\x\b.zip";
    const NAS_ZIP: &str = r"L:\nas\b.zip";

    fn in_zip(zip: &str, name: &str) -> VirtualPath {
        VirtualPath::from_archive(PathBuf::from(zip), PathBuf::from(name))
    }

    /// Keys of the same archive are resolved only once within one scope and return the same FS
    /// (#2146).
    ///
    /// It fails under the mutation that calls inner every time without consulting the table (5
    /// calls), and under the mutation that compares by the whole key rather than `archive_path` (also
    /// 5 calls). A different archive creates a different FS, and physical keys pass through.
    #[test]
    fn keys_in_the_same_archive_share_one_fs_within_a_scope() {
        let inner = FreshEveryTime::new();
        let mut scope = ScopedLocationResolver::new(&inner);

        let x = scope.resolve_unverified(&in_zip(A_ZIP, "x.txt")).unwrap();
        let y = scope.resolve_unverified(&in_zip(A_ZIP, "y.txt")).unwrap();
        let z = scope
            .resolve_unverified(&in_zip(A_ZIP, r"sub\z.txt"))
            .unwrap();
        let w = scope.resolve_unverified(&in_zip(B_ZIP, "w.txt")).unwrap();
        scope
            .resolve_unverified(&VirtualPath::Physical(PathBuf::from(r"C:\x\plain.txt")))
            .unwrap();

        assert!(
            Arc::ptr_eq(&x, &y) && Arc::ptr_eq(&x, &z),
            "the 3 items of a.zip are the same FS"
        );
        assert!(!Arc::ptr_eq(&x, &w), "b.zip is a different FS");
        assert_eq!(
            inner.calls(),
            vec![
                "archive:///C:/x/a.zip!/x.txt".to_string(),
                "archive:///C:/x/b.zip!/w.txt".to_string(),
                "file:///C:/x/plain.txt".to_string(),
            ],
            "each archive is resolved only once with its first key, and physical ones pass through"
        );
    }

    /// It is not shared across scopes. Even if the archive file is replaced, the next enumeration
    /// opens it again.
    #[test]
    fn a_new_scope_opens_the_archive_again() {
        let inner = FreshEveryTime::new();
        let key = in_zip(A_ZIP, "x.txt");

        let first = ScopedLocationResolver::new(&inner)
            .resolve_unverified(&key)
            .unwrap();
        let second = ScopedLocationResolver::new(&inner)
            .resolve_unverified(&key)
            .unwrap();

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(inner.calls().len(), 2);
    }

    /// A failure of resolution is not put into the table. The next key of the same archive is
    /// resolved again and returns its `Err`.
    #[test]
    fn a_failed_resolution_is_not_shared() {
        let mut inner = FreshEveryTime::new();
        inner.fail = vec!["archive:///L:/nas/b.zip".to_string()];
        let mut scope = ScopedLocationResolver::new(&inner);

        assert!(scope.resolve_unverified(&in_zip(NAS_ZIP, "x.txt")).is_err());
        assert!(scope.resolve_unverified(&in_zip(NAS_ZIP, "y.txt")).is_err());

        assert_eq!(
            inner.calls().len(),
            2,
            "an archive that failed is attempted to be resolved again with the next key"
        );
    }
}
