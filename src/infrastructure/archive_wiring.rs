//! Wiring around archives (#1972).
//!
//! The per-archive values — the encoding (#1502 / #1633) and the key (#1397) — work by
//! **handing the same `Arc` to the browsing-side provider and to the archive file system
//! factory**. The key of a nested archive is especially fragile: the factory registers the
//! temporary path as an alias of the identity ([`ArchivePassword::alias`]), and the provider looks
//! it up by that temporary path, so **if the two hold different `Arc`s, the key never arrives**.
//!
//! Passing a different `Arc` still compiles and the tests stay green, and the symptom quietly goes
//! back to "entering a key for a nested archive does not open it" = #1972 itself. The place where
//! the wiring is assembled is made this single spot, so that **production (`main`) and the tests
//! go through the same function**.
//!
//! [`ArchivePassword::alias`]: crate::application::archive_password::ArchivePassword::alias

use crate::application::archive_encoding::ArchiveEncoding;
use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use std::sync::Arc;

/// Builds the providers of all supported formats and the archive file system factory **from the
/// same custodian**.
///
/// The order is the one in which `FileSystemRouter` evaluates by first match, but the `supports()`
/// of the providers are mutually exclusive (the single-file compression side excludes compound
/// extensions such as `.tar.gz`), so the result does not depend on the order.
pub fn archive_wiring(
    encoding: Arc<ArchiveEncoding>,
    password: Arc<ArchivePassword>,
) -> (
    Vec<Arc<dyn ArchiveProvider>>,
    Box<dyn ArchiveFileSystemFactory>,
) {
    use crate::infrastructure::cab_provider::CabArchiveProvider;
    use crate::infrastructure::gz_provider::GzArchiveProvider;
    use crate::infrastructure::iso_provider::IsoArchiveProvider;
    use crate::infrastructure::lz4_provider::Lz4ArchiveProvider;
    use crate::infrastructure::lzh_provider::LzhArchiveProvider;
    use crate::infrastructure::rar_provider::RarArchiveProvider;
    use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
    use crate::infrastructure::tar_provider::TarArchiveProvider;
    use crate::infrastructure::xz_provider::XzArchiveProvider;
    use crate::infrastructure::zip_provider::ZipArchiveProvider;
    use crate::infrastructure::zst_provider::ZstArchiveProvider;

    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
        Arc::new(ZipArchiveProvider::new(encoding.clone()).with_password(password.clone())),
        Arc::new(SevenZArchiveProvider::new(password.clone())),
        Arc::new(TarArchiveProvider),
        Arc::new(RarArchiveProvider::new(password.clone())),
        Arc::new(GzArchiveProvider),
        Arc::new(XzArchiveProvider),
        Arc::new(ZstArchiveProvider),
        Arc::new(Lz4ArchiveProvider),
        Arc::new(CabArchiveProvider),
        Arc::new(IsoArchiveProvider),
        // LZH also does not carry the character encoding of entry names inside the archive, so
        // it is handed the same resolver (#1633). The default is not a setting value but the
        // CP932 the provider declares (`LZH_DEFAULT_CODE_PAGE`).
        Arc::new(LzhArchiveProvider::new(encoding)),
    ];
    // The factory holds the same custodian too. Registering the temporary path of a nested
    // archive as an alias of the identity happens at the single point of creation (#1972), so
    // unless the custodian is handed here, the key never reaches the inner archive.
    let factory: Box<dyn ArchiveFileSystemFactory> = Box::new(
        crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::new(password),
    );
    (providers, factory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_identity::ArchiveIdentity;
    use crate::domain::error::AppError;
    use std::path::{Path, PathBuf};

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    /// **The custodian the wiring hands to the rar provider is the same `Arc` the caller passed**
    /// (#2151). The provider's own tests pass a custodian they made themselves, so even if a
    /// different `Arc` (`RarArchiveProvider::default()`) were handed out here, those would stay
    /// green — the symptom is "rar does not open even after entering the key at the prompt", the
    /// same hole #1972 stepped into with zip / 7z. That a header-encrypted rar can be listed with
    /// a key stored after the wiring pins down that it looks at the same custodian.
    #[test]
    fn the_wiring_hands_the_rar_provider_the_shared_password_store() {
        let store = Arc::new(ArchivePassword::new());
        let (providers, _factory) =
            archive_wiring(Arc::new(ArchiveEncoding::default()), store.clone());
        let rar = providers
            .iter()
            .find(|p| p.supported_extensions() == ["rar"])
            .expect("the rar provider is missing from the wiring");
        let archive_path = fixture_path("rar5_encrypted_headers.rar");

        // Precondition: a key is needed before storing one (the material and the wiring have the
        // intended shape).
        assert!(matches!(
            rar.list_entries(&archive_path, None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        // After the wiring, store into the `Arc` the caller holds — if the provider looked at a
        // different custodian, it would not arrive.
        store.set(
            &ArchiveIdentity::physical(archive_path.clone()),
            Some("password".to_string()),
        );
        let entries = rar
            .list_entries(&archive_path, None)
            .expect("should be listable with the key stored after wiring");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![".gitignore"]
        );
        assert!(
            rar.exists(&archive_path, Path::new(".gitignore"), None)
                .unwrap()
        );
    }

    /// A source that returns the same fixed key every time it is asked.
    struct FixedKeySource(&'static str);

    impl crate::domain::file_system::ArchivePasswordSource for FixedKeySource {
        fn password(&self, _archive_path: &Path, _retry: bool) -> Option<String> {
            Some(self.0.to_string())
        }
        fn accept(&self, _archive_path: &Path, _password: &str) {}
    }

    /// **The factory `archive_wiring` builds gives the `ArchiveFileSystem` the same `Arc` as the
    /// `store` the caller passed** (#2187). If it held a different `Arc` here,
    /// `open_read_with_password` would keep asking every time without looking at the caller's
    /// custodian (a wiring mistake of the same type as #2151 / #1972).
    ///
    /// The material is rar4 (`-p`, plain-text headers) — listing passes without a key, and only
    /// `open_read_with_password`, which reads the body, demands one, so it can pin down that this
    /// entry point really consults the caller's custodian.
    #[test]
    fn factory_hands_the_shared_store_to_the_archive_fs() {
        let store = Arc::new(ArchivePassword::new());
        let (providers, factory) =
            archive_wiring(Arc::new(ArchiveEncoding::default()), store.clone());
        let rar_provider = providers
            .iter()
            .find(|p| p.supported_extensions() == ["rar"])
            .expect("the rar provider is missing from the wiring")
            .clone();
        let archive_path = fixture_path("rar4_encrypted_files.rar");

        let fs = factory.create(archive_path.clone(), rar_provider, Vec::new(), None);

        let source = FixedKeySource("unrar");
        let mut buf = Vec::new();
        std::io::Read::read_to_end(
            &mut fs
                .open_read_with_password(Path::new(".gitignore"), Some(&source))
                .expect("should ask for the key and be able to read"),
            &mut buf,
        )
        .expect("read failed");

        assert_eq!(buf, b"target\nCargo.lock\n");
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(archive_path)),
            Some("unrar".to_string()),
            "the key was not stored in the store the caller passed"
        );
    }

    /// **Pins down the lineup of formats that declare the key route (`accepts_password`)** (#2177)
    /// — it must match, with nothing missing or extra, the 3 of zip / 7z / rar that receive an
    /// `ArchivePassword` in the production wiring.
    ///
    /// What it looks at is the **declaration**, not whether the wiring actually handed over the
    /// custodian (that is measured for rar by
    /// `the_wiring_hands_the_rar_provider_the_shared_password_store` above). If a format is added
    /// and only the `accepts_password` override is forgotten, the route for entering a key (the
    /// explicit command / the preview guidance) loses the basis for showing or hiding it and
    /// silently stops appearing. Conversely, if a format that does not consult a key wrongly
    /// declares `true`, the route appears for an archive that cannot be opened. Either turns red
    /// by the mismatch with this pinned value.
    #[test]
    fn every_provider_that_reads_the_password_store_accepts_a_password() {
        let (providers, _factory) = archive_wiring(
            Arc::new(ArchiveEncoding::default()),
            Arc::new(ArchivePassword::new()),
        );
        let accepting: std::collections::BTreeSet<&str> = providers
            .iter()
            .filter(|p| p.accepts_password())
            .map(|p| p.supported_extensions()[0])
            .collect();
        assert_eq!(
            accepting,
            std::collections::BTreeSet::from(["zip", "7z", "rar"]),
            "the declarations of the providers that consult a key are off: {accepting:?}"
        );
    }
}
