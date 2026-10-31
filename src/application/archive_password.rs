//! Passwords of encrypted archives (#1397).
//!
//! To extract or browse a password-protected ZIP / 7z / rar, a key that differs per archive has to
//! be carried around. This is the custodian for them, and the structure is exactly the same as
//! [`ArchiveEncoding`] — a resolver holds values **per archive**, and it is **handed out as the
//! same `Arc`** to the browsing side (the provider) and the extraction side (`LocalFileSystem`)
//! ("hand out one resolver" of #1502). This is the form that lets a key entered once for extraction
//! be used as is to read the list and the preview too. If it is handed to only one side,
//! "extraction works but the contents cannot be seen" (or the reverse) arises.
//!
//! [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
//!
//! # Only the routes the user started ask
//!
//! This **only holds and never asks**. The routes that show a prompt are the 4 that the user
//! explicitly started — the extract command and copy / move out of an archive (#2187; both are
//! handed an [`ArchivePasswordSource`](crate::domain::file_system::ArchivePasswordSource)),
//! navigation that tried to open `archive://` and failed with "a key is required", and the explicit
//! command "Enter Archive Password" (#2177) — and nothing else. The provider just silently uses the
//! key it holds, and if there is none it fails as before. For how each route deposits a key, see
//! [`ArchivePassword::set`].
//!
//! If the provider itself were made to ask, a modal would pop up from **scans the user did not
//! start**, such as thumbnail generation, content search, and entering a nested archive. All of
//! them pull `read_entry` from a worker thread, so a modal could appear regardless of "which folder
//! is being looked at now", any number of times, and without notice. The purpose of this division
//! of labor is to keep the routes that ask in a form that can be enumerated.
//!
//! # The value is written out nowhere
//!
//! - **Not written to the settings file.** Session only (the same treatment as the override of
//!   [`ArchiveEncoding`]). The mechanism for remembering permanently belongs to the credential
//!   store (DPAPI), and the requirements of a temporary key for a single archive are different.
//! - **Not output to the log.** This type does not implement [`std::fmt::Debug`]. If it were
//!   derived, a single `{:?}` would mix in plaintext, and one line of `log::debug!` would leak it.
//! - **Not used as a collation key.** The key that looks up the table is the archive path (kept as
//!   UTF-16), and the password appears only on the value side.
//!
//! # The key is the identity of the archive, not the physical path (#1972)
//!
//! The lookup key is the [`ArchiveIdentity`] made by [`identity_of`] — **a physical root and the
//! sequence of components that is traced inside it**. If a physical archive is opened directly the
//! component sequence is empty, and for `inner.7z` inside `outer.zip` the root is `outer.zip` and
//! the component sequence is `[inner.7z]`.
//!
//! **It is not folded into a single path** (PR#1976 review P1). The root is a Windows path, so case
//! is folded, but a name inside an archive is a string the archive decided and the provider
//! enumerates by exact match — both `secret.zip` and `SECRET.ZIP` can exist inside the same
//! `outer.zip` and be opened separately. The comparison rule is held in one place by
//! [`same_archive_identity`].
//!
//! [`ArchiveIdentity`]: crate::domain::archive_identity::ArchiveIdentity
//!
//! The reason it cannot be looked up by the physical path is that **an inner archive has no
//! physical path**. A nested archive is written out to a temporary file by `ArchiveSchemeProvider`
//! and then handed to the provider, so what the provider receives is a **different path** that
//! `tempfile::tempdir()` makes each time it is opened. Depositing against it does not work for the
//! next re-open, and even after entering the key it could not be opened and the same prompt kept
//! appearing (#1972).
//!
//! The contract of the provider ("look up by the physical path it received") is not changed — all 5
//! methods of [`ArchiveProvider`] receive one physical path, and all 11 production implementations
//! rely on it. Instead, **the custodian learns the temporary path as an alias of the identity**
//! ([`ArchivePassword::alias`]). The one that registers the alias is the one that wrote it out
//! ([`ArchiveFileSystemFactory`]), and its lifetime is the same as the `FileSystem` that reads that
//! archive. **The key itself is not duplicated**, so the places where plaintext lives do not
//! increase.
//!
//! [`ArchiveProvider`]: crate::domain::archive_provider::ArchiveProvider
//! [`ArchiveFileSystemFactory`]: crate::domain::archive_provider::ArchiveFileSystemFactory

use crate::domain::archive_identity::ArchiveIdentity;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// The **identity** of an archive (#1972). **The only way to make the key**, used by both the side
/// that deposits a key and the side that looks it up.
///
/// It holds the root (the physical path traced back to `Physical(p)`) and the component sequence
/// traced inside it separately
/// ([`ArchiveIdentity`](crate::domain::archive_identity::ArchiveIdentity)). For why they are not
/// folded, see [`same_archive_identity`].
///
/// # A name that cannot be expressed with normal components alone cannot hold a key
///
/// **A name inside an archive is decided by whoever made the archive.** If the internal path cannot
/// be expressed with normal components (`Component::Normal`) alone, this function returns `None` —
/// that archive is out of scope for keys (it is not asked and nothing can be deposited).
///
/// **Dropping (ignoring) is not enough** (PR#1976 review P1). Throwing away the `Prefix` and
/// `RootDir` from `C:/secret.zip` gives `secret.zip`, which becomes **the same key as a normal
/// `secret.zip` lined up in the same archive**. ZIP enumerates `C:` as a synthetic directory, so
/// both can be entered, and a key entered into the normal one is passed to the provider of the
/// crafted one — without even going outside the archive, the boundary that `#1563` guards, "do not
/// leak a key to an archive it does not point at", is broken from the inside. Including it by
/// escaping instead of folding is also a way, but **whether the result is collision-free depends on
/// the implementation of the escaping**. Here the line is drawn at "what cannot be expressed cannot
/// be held".
///
/// What is lost is only the ability to use a key on an entry whose name contains `./x` or `..`. In
/// the formats that support encryption (ZIP / 7z / rar), that spelling appears only in abnormal
/// archives.
///
/// **This is a different thing from [`ArchiveEncodingController::root_archive`]** (that one folds
/// down to the physical archive of the root). An override of the encoding (#1502) changes the
/// decoding result of the root and with it the inner names, so the root is right there; a key
/// differs for each archive, so here is right. If keys of different purposes were shared, the outer
/// key and the inner key would be folded as the same archive.
///
/// [`ArchiveEncodingController::root_archive`]:
///     crate::presentation::windows::window_state::ArchiveEncodingController::root_archive
pub fn identity_of(archive: &VirtualPath) -> Option<ArchiveIdentity> {
    match archive {
        VirtualPath::Physical(path) => Some(ArchiveIdentity::physical(path.clone())),
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => {
            let mut identity = identity_of(archive_path)?;
            for component in internal_path.components() {
                let std::path::Component::Normal(name) = component else {
                    return None;
                };
                identity = identity.join(name);
            }
            Some(identity)
        }
        _ => None,
    }
}

/// Whether two identities point at the **same archive** (PR#1976 review P1).
///
/// **The rule differs per domain.** The root is a Windows path, so it is compared ordinally and
/// case-insensitively ([`path_identity::same_path`]), and the components inside an archive are
/// names the archive decided, so they are compared **as they are**. `==` on `OsStr` is an exact
/// match of UTF-16 code unit sequences on Windows, so it distinguishes both case and unpaired
/// surrogates (#1563).
///
/// If the whole were folded into a single path and compared case-insensitively, `secret.zip` and
/// `SECRET.ZIP` lined up in the same `outer.zip` (the provider enumerates by exact match, so **both
/// can be opened**) would become the same archive, and the key of one would be passed to the other.
///
/// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
pub fn same_archive_identity(left: &ArchiveIdentity, right: &ArchiveIdentity) -> bool {
    use crate::infrastructure::path_identity;

    path_identity::same_path(left.root(), right.root()) && left.inside() == right.inside()
}

/// The custodian of per-archive passwords (#1397). Exactly **one** is made for the whole app.
///
/// [`Debug`](std::fmt::Debug) is **intentionally not implemented** (see the description of the
/// module).
#[derive(Default)]
pub struct ArchivePassword {
    /// Pairs of the UTF-16 sequence of a physical archive path (unconverted) and a password.
    ///
    /// **Not a `HashMap`.** "Whether it is the same archive" is decided by the Windows ordinal,
    /// case-insensitive comparator ([`path_identity::same_wide`]), and there is no way to make a
    /// hash consistent with it, so entries are matched linearly. The number of entries is **the
    /// number of archives the user entered a key for in this session** (normally 0 to a few), and
    /// if there is none the comparison itself never runs.
    ///
    /// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
    entries: RwLock<Vec<(ArchiveIdentity, String)>>,
    /// Pairs of the **temporary path** written out to read a nested archive and the identity of
    /// that archive (#1972).
    ///
    /// [`password_for`](Self::password_for) re-reads through here before looking up. **No key is in
    /// it** — the value side has only a path, and the place where plaintext lives stays `entries`
    /// alone.
    ///
    /// It does not keep growing: the registration lasts only as long as the guard returned by
    /// [`ArchivePassword::alias`], and that guard is held by the `FileSystem` that reads the
    /// archive. What lives at the same time is the number of open archives (about the number of
    /// tabs).
    ///
    /// The key side is a **real temporary path**, so it is looked up by the Windows rule
    /// (`same_wide`). The value side is the identity of the archive, and its comparison rule is
    /// held by [`same_archive_identity`].
    aliases: RwLock<Vec<(Vec<u16>, ArchiveIdentity)>>,
}

impl ArchivePassword {
    /// Makes an empty custodian.
    pub fn new() -> Self {
        Self::default()
    }

    /// The key held for `archive_path` (`None` if none).
    ///
    /// **It does not ask.** Regardless of whether the caller is a provider (which uses it silently)
    /// or a route that has a prompt, this just returns the value it remembers.
    ///
    /// The **physical path** the provider received is fine to pass. The temporary path of a nested
    /// archive is re-read to the identity registered by [`alias`](Self::alias) before looking up
    /// (#1972).
    pub fn password_for(&self, archive_path: &Path) -> Option<String> {
        if self.entries.read().ok()?.is_empty() {
            // Holding no key at all is the normal state. Leave without calling the comparator
            // (leave before the alias re-reading — there is no deposit at the re-read target
            // either).
            return None;
        }
        self.password_for_identity(&self.identity_for(archive_path))
    }

    /// The key held for `identity` (`None` if none).
    ///
    /// The entry point for the side that deposited a key (the prompt) to confirm "what was
    /// deposited". The provider side has only a physical path, so it uses
    /// [`password_for`](Self::password_for).
    pub fn password_for_identity(&self, identity: &ArchiveIdentity) -> Option<String> {
        let entries = self.entries.read().ok()?;
        entries
            .iter()
            .find(|(stored, _)| same_archive_identity(stored, identity))
            .map(|(_, password)| password.clone())
    }

    /// Re-reads the physical path the provider received (a temporary path if nested) to the
    /// identity of the archive if an alias is registered (#1972). If there is no re-reading, it
    /// becomes the identity that points at that physical path itself.
    ///
    /// The alias lives for the same period as the
    /// [`FileSystem`](crate::domain::file_system::FileSystem) that reads that archive (#1972), so
    /// **a caller that holds that FS always hits when it looks up** (the copy source of
    /// `open_read_with_password` into an archive within an archive is also looked up by the same
    /// FS, so it hits, #2187).
    ///
    /// **It follows only one step.** The identity is assembled by [`identity_of`] directly from the
    /// `VirtualPath`, so even with multi-level nesting one pair "temporary path → identity of that
    /// archive" is enough. If chained, something unrelated, the registration order of the aliases,
    /// would decide the answer.
    pub fn identity_for(&self, physical: &Path) -> ArchiveIdentity {
        use crate::infrastructure::path_identity;

        let fallback = || ArchiveIdentity::physical(physical.to_path_buf());
        let Ok(aliases) = self.aliases.read() else {
            return fallback();
        };
        let wide = path_identity::wide(physical);
        aliases
            .iter()
            .find(|(temp, _)| path_identity::same_wide(temp, &wide))
            .map(|(_, identity)| identity.clone())
            .unwrap_or_else(fallback)
    }

    /// Registers `physical` (the temporary path) that a nested archive was written out to as an
    /// alias of the `identity` of that archive (#1972). Valid **until the guard of the return value
    /// is dropped**.
    ///
    /// Only the one that wrote it out calls it ([`ArchiveFileSystemFactory::create`]). The guard is
    /// held by the `FileSystem` that reads that archive, so the alias disappears together with the
    /// temporary file.
    ///
    /// [`ArchiveFileSystemFactory::create`]:
    ///     crate::domain::archive_provider::ArchiveFileSystemFactory::create
    pub fn alias(
        store: &Arc<Self>,
        physical: &Path,
        identity: &ArchiveIdentity,
    ) -> ArchiveAliasGuard {
        use crate::infrastructure::path_identity;

        let physical = path_identity::wide(physical);
        if let Ok(mut aliases) = store.aliases.write() {
            // A temporary path is new on every open so normally it does not duplicate, but if the
            // same spelling remained twice which one hits would be left to the order (the same
            // discipline as `set`).
            aliases.retain(|(temp, _)| !path_identity::same_wide(temp, &physical));
            aliases.push((physical.clone(), identity.clone()));
        }
        ArchiveAliasGuard {
            store: store.clone(),
            physical,
        }
    }

    /// Removes an alias (from the `Drop` of [`ArchiveAliasGuard`]).
    fn remove_alias(&self, physical: &[u16]) {
        use crate::infrastructure::path_identity;

        if let Ok(mut aliases) = self.aliases.write() {
            aliases.retain(|(temp, _)| !path_identity::same_wide(temp, physical));
        }
    }

    /// Deposits the key of `archive_path` (`None` forgets it).
    ///
    /// **Pass only an identity ([`identity_of`])**. Unlike [`password_for`](Self::password_for),
    /// this does not re-read an alias (#1972) — if a temporary path were passed, **plaintext would
    /// be fixed to a path that never appears again** and remain in the table even after the alias
    /// disappears. An alias is "a re-reading only when looking up", and does not add a place to
    /// deposit to. A caller that has only a temporary path re-reads it with
    /// [`identity_for`](Self::identity_for) before passing it.
    ///
    /// # There are 2 ways to deposit depending on the route (#2188)
    ///
    /// If a wrong key remains, the next list and preview keep failing with that key, and "once
    /// mistaken, that archive stays unopenable". **A route that tries a key (extraction,
    /// enumeration, copy / move) must always discard by itself a key it tried and was rejected.**
    /// However, **when to deposit** splits depending on whether the means of trying a key goes
    /// through the custodian or not.
    ///
    /// - **Deposit after confirming** — extraction (`with_archive_password`). The key can be passed
    ///   directly to the format to try it, so only a key that passed is deposited with
    ///   `ArchivePasswordSource::accept`. A rejected key is discarded by
    ///   `JobArchivePassword::password` just before asking with `retry`.
    /// - **Try after depositing** — because the provider receives a key only from the custodian
    ///   ([`password_for`](Self::password_for)), the means of confirming is
    ///   exactly "deposit it and read once more" — these routes:
    ///   - The prompt that comes from an enumeration failure
    ///     (`DirectoryListingController::open_archive_password`) deposits and re-opens, and if the
    ///     next failure comes back as `ArchivePasswordIncorrect` it **discards just before asking**
    ///     (#1961. Discarding at the time of posting would also drag in a correct key that another
    ///     pane answered first).
    ///   - Copy / move out of an archive (`ArchiveFileSystem::open_read_with_password`, #2187)
    ///     deposits tentatively and re-reads, confirms with `accept` if it passes, and discards it
    ///     **in the same function** if rejected. A round that failed with a key that another entry
    ///     point had deposited is also treated as a rejection, and that key is discarded too.
    ///
    /// **Only the explicit command (`ArchivePasswordController::open_entry`, #2177) ends by
    /// depositing without trying** — the route that reads that archive next tries the key, and
    /// discarding is that route's job too. If the list reads it, the enumeration side discards on
    /// `Incorrect`; if copy reads it, it discards by the discipline above; but **the preview does
    /// not discard** (`read_entry` just fails silently). For ZIP / 7z / rar5, "The stored password
    /// for ... is incorrect" (`MetaReason::ArchivePasswordIncorrect`) appears and overwriting with
    /// the same command is enough. **Content-only encryption of RAR4 has no verification value**,
    /// so a wrong key becomes an `ArchiveError` (#2151), and the preview stays at the generic
    /// "Couldn't generate a preview" while the wrong key remains — the list passes regardless of
    /// the key since the header is plaintext, so it is not discarded until that archive is copied
    /// or the user overwrites it.
    pub fn set(&self, identity: &ArchiveIdentity, password: Option<String>) {
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        // If an existing spelling remains, it becomes unclear which one hits in the next lookup.
        // For both depositing and forgetting, first drop every entry that points at the same
        // archive, then put it in again.
        entries.retain(|(stored, _)| !same_archive_identity(stored, identity));
        if let Some(password) = password {
            entries.push((identity.clone(), password));
        }
    }

    /// Whether no key is held at all. **An entry point for tests to confirm "it remains nowhere"**,
    /// and not used for production decisions (production always specifies an archive and looks up
    /// with [`password_for`](Self::password_for)).
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.read().map(|e| e.is_empty()).unwrap_or(true)
    }

    /// The number of registered aliases. **An entry point for tests to confirm "it disappears
    /// together with the guard"**.
    #[cfg(test)]
    pub(crate) fn alias_count(&self) -> usize {
        self.aliases.read().map(|a| a.len()).unwrap_or(0)
    }
}

/// A claim ticket that keeps the registration of [`ArchivePassword::alias`] alive (#1972).
///
/// **Dropping it also removes the alias.** The temporary file of a nested archive disappears at the
/// same time as the `FileSystem` that reads it — if only the alias remained, entries for paths that
/// never appear again would pile up.
pub struct ArchiveAliasGuard {
    store: Arc<ArchivePassword>,
    /// The registered temporary path (kept as UTF-16; the same form as the key of
    /// [`ArchivePassword::aliases`]).
    physical: Vec<u16>,
}

impl Drop for ArchiveAliasGuard {
    fn drop(&mut self) {
        self.store.remove_alias(&self.physical);
    }
}

/// The procurement target (#1397) used by extraction jobs and by copy / move out of an archive
/// (#2187). **The only place that bundles the custodian and the one to ask.**
///
/// The extraction side (infrastructure) does not know "where the key is obtained from", so the
/// decision of whether to return a remembered value or ask the user exists only here. The decision
/// comes down to 2 lines:
///
/// - If `retry` is false, **the held key first**. If it asked here, it would ask every time even
///   though it remembers.
/// - If `retry` is true, **discard the held one and then ask**. If it did not discard, the rejected
///   key would keep being used in the next list and preview too, and that archive would stay
///   unopenable.
pub struct JobArchivePassword<'a> {
    store: &'a ArchivePassword,
    ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
}

impl<'a> JobArchivePassword<'a> {
    pub fn new(
        store: &'a ArchivePassword,
        ui: &'a dyn crate::domain::job_ui::JobUiDelegate,
    ) -> Self {
        Self { store, ui }
    }
}

impl crate::domain::file_system::ArchivePasswordSource for JobArchivePassword<'_> {
    fn password(&self, archive_path: &Path, retry: bool) -> Option<String> {
        // It is called from both extraction (a physical archive) and copy / move
        // (`ArchiveFileSystem`; a temporary path if nested, #2187), so it re-reads to the identity
        // with the alias of the custodian. For a physical archive the result is the same even if
        // re-read, so the behavior of extraction does not change from before.
        let identity = self.store.identity_for(archive_path);
        if !retry && let Some(stored) = self.store.password_for_identity(&identity) {
            return Some(stored);
        }
        if retry {
            self.store.set(&identity, None);
        }
        // What is passed when asking is **only the file name**. The dialog only needs to show which
        // archive it is, and showing the full path breaks the layout with a long path.
        let name = archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.ui.ask_archive_password(&name, retry)
    }

    fn accept(&self, archive_path: &Path, password: &str) {
        self.store.set(
            &self.store.identity_for(archive_path),
            Some(password.to_string()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::ArchivePasswordSource;
    use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// The identity that points at a physical archive (the key on the side that deposits a key).
    fn archive(path: &str) -> ArchiveIdentity {
        ArchiveIdentity::physical(PathBuf::from(path))
    }

    /// Decomposes an identity into a form that is easy to compare (the root, and the component
    /// sequence inside the archive).
    fn parts(identity: &ArchiveIdentity) -> (PathBuf, Vec<String>) {
        (
            identity.root().to_path_buf(),
            identity
                .inside()
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect(),
        )
    }

    #[test]
    fn nothing_is_remembered_until_something_is_stored() {
        let store = ArchivePassword::new();
        assert!(store.is_empty());
        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
    }

    /// A key is **per archive**. It does not leak to other archives.
    #[test]
    fn a_password_applies_only_to_the_archive_it_was_stored_on() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\secret.zip"), Some("hunter2".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\secret.zip")),
            Some("hunter2".to_string())
        );
        assert_eq!(store.password_for(Path::new(r"C:\other.zip")), None);
    }

    /// Forgetting is not "putting in an empty string" but **removing it from the table**. If an
    /// empty string were left, an archive that opens without a key could not be distinguished from
    /// "a key is held but empty".
    #[test]
    fn forgetting_removes_the_entry() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\a.zip"), Some("pw".to_string()));
        store.set(&archive(r"C:\a.zip"), None);

        assert_eq!(store.password_for(Path::new(r"C:\a.zip")), None);
        assert!(store.is_empty());
    }

    /// **Even if put in again under a different spelling, what it points at is kept to one.** The
    /// table is matched linearly, so if two entries pointing at the same archive remain, "which one
    /// hits" is left to the order.
    #[test]
    fn storing_again_with_different_casing_replaces_the_entry() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\Temp\A.zip"), Some("old".to_string()));
        store.set(&archive(r"c:\temp\a.zip"), Some("new".to_string()));

        assert_eq!(
            store.password_for(Path::new(r"C:\Temp\A.zip")),
            Some("new".to_string())
        );
        assert_eq!(
            store.password_for(Path::new(r"c:\temp\a.zip")),
            Some("new".to_string())
        );

        store.set(&archive(r"C:\TEMP\A.ZIP"), None);
        assert!(
            store.is_empty(),
            "An entry of one spelling remains although it was forgotten with a different spelling"
        );
    }

    /// The same archive must be found even if the spelling differs between the path the UI pointed
    /// at and the path the provider receives (the same material as `lookup_ignores_path_case` of
    /// #1502. Non-ASCII is folded too).
    #[test]
    fn lookup_ignores_path_case() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\ärchiv\a.zip"), Some("pw".to_string()));
        assert_eq!(
            store.password_for(Path::new(r"C:\Ärchiv\a.zip")),
            Some("pw".to_string()),
            "The key entered with the hand-typed spelling does not reach the extraction with the real spelling"
        );
    }

    /// A path that contains an unpaired surrogate. When `lead` is changed, in an implementation
    /// that goes through `String` it becomes different paths that **collapse into the same `U+FFFD`
    /// and become indistinguishable** (the material of #1563).
    fn lone_surrogate_archive(lead: u16) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;

        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(std::ffi::OsString::from_wide(&wide))
    }

    /// **Two archives that differ only in an unpaired surrogate are treated as different things**
    /// (the contract of #1563 × #1397).
    ///
    /// If the lookup key is made with `to_string_lossy()`, both collapse into `U+FFFD` and look
    /// like the same archive, and a key put into one **is also used for the extraction of the
    /// other**. A key is a value that can be mistyped, so it must not be allowed to create a state
    /// at the leaked destination of "it looks right but is actually the key of a different
    /// archive".
    #[test]
    fn archives_differing_only_in_a_lone_surrogate_are_distinct() {
        let a = lone_surrogate_archive(0xD800);
        let b = lone_surrogate_archive(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "Premise: two paths that cannot be told apart by lossy conversion"
        );

        let store = ArchivePassword::new();
        store.set(
            &ArchiveIdentity::physical(a.clone()),
            Some("pw".to_string()),
        );
        assert_eq!(store.password_for(&a), Some("pw".to_string()));
        assert_eq!(
            store.password_for(&b),
            None,
            "The key leaks to an archive that was not pointed at"
        );
    }

    /// An empty password (explicitly stating an archive without a key) can also be held as a value.
    /// Do not mix it with `None` (not held).
    #[test]
    fn an_empty_password_is_still_a_stored_value() {
        let store = ArchivePassword::new();
        store.set(&archive(r"C:\a.zip"), Some(String::new()));
        assert_eq!(
            store.password_for(Path::new(r"C:\a.zip")),
            Some(String::new())
        );
        assert!(!store.is_empty());
    }

    /// A delegate that records the asked `(name, retry)` and returns the prepared answers in order.
    struct RecordingUi {
        asked: Mutex<Vec<(String, bool)>>,
        answers: Mutex<Vec<Option<String>>>,
    }

    impl RecordingUi {
        fn new(answers: Vec<Option<String>>) -> Self {
            Self {
                asked: Mutex::new(Vec::new()),
                // Taken out from the front, so pile them up in reverse order.
                answers: Mutex::new(answers.into_iter().rev().collect()),
            }
        }

        fn asked(&self) -> Vec<(String, bool)> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl JobUiDelegate for RecordingUi {
        fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
            OverwriteChoice::Overwrite
        }

        fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> {
            self.asked
                .lock()
                .unwrap()
                .push((archive_name.to_string(), retry));
            self.answers.lock().unwrap().pop().flatten()
        }
    }

    /// **It does not ask while it has a remembered key.** If it asked, a prompt would appear every
    /// time the same archive is extracted or browsed in a row.
    #[test]
    fn a_stored_password_is_reused_without_asking() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("pw".to_string()),
        );

        let ui = RecordingUi::new(vec![]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, false), Some("pw".to_string()));
        assert!(ui.asked().is_empty(), "It asks although it remembers");
    }

    /// If it does not remember, it asks, and **the name it passes is the file name only** (not the
    /// whole path).
    #[test]
    fn an_unknown_archive_is_asked_about_by_file_name() {
        let store = ArchivePassword::new();
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(
            source.password(Path::new(r"C:\deep\path\secret.zip"), false),
            Some("typed".to_string())
        );
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), false)]);
    }

    /// **Merely asking does not make it remember.** If it remembered at the moment of input, a typo
    /// would be carried over to the next list and preview, and that archive would stay unopenable.
    #[test]
    fn asking_alone_does_not_store_the_answer() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        let ui = RecordingUi::new(vec![Some("typed".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        source.password(&archive, false);
        assert!(
            store.is_empty(),
            "A key that may not have passed is remembered"
        );

        source.accept(&archive, "typed");
        assert_eq!(store.password_for(&archive), Some("typed".to_string()));
    }

    /// **A rejected key is not asked about while remembered.** If it is not discarded, this archive
    /// keeps failing with the same key in later lists and previews too, and there is no means of
    /// specifying it again.
    #[test]
    fn a_rejected_password_is_forgotten_before_asking_again() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("wrong".to_string()),
        );

        let ui = RecordingUi::new(vec![Some("right".to_string())]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), Some("right".to_string()));
        assert_eq!(ui.asked(), vec![("secret.zip".to_string(), true)]);
        assert!(
            store.is_empty(),
            "A rejected key remains in the custodian (the next browsing also fails with the same key)"
        );
    }

    /// An abort (`None`) has nothing to remember. A key held before is not restored either.
    #[test]
    fn a_cancelled_prompt_leaves_nothing_stored() {
        let store = ArchivePassword::new();
        let archive = PathBuf::from(r"C:\secret.zip");
        store.set(
            &ArchiveIdentity::physical(archive.clone()),
            Some("wrong".to_string()),
        );

        let ui = RecordingUi::new(vec![None]);
        let source = JobArchivePassword::new(&store, &ui);

        assert_eq!(source.password(&archive, true), None);
        assert!(store.is_empty());
    }

    // ─── Identity of archives and aliases of temporary paths (#1972) ─────────────────────────────

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    /// A physical archive has its path as the identity as it is (the existing lookups do not
    /// change).
    #[test]
    fn a_physical_archive_is_identified_by_its_own_path() {
        let identity =
            identity_of(&physical(r"C:\work\a.zip")).expect("Identity of a physical archive");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\a.zip"), Vec::new())
        );
        assert!(identity.is_physical());
    }

    /// A nested one points at one archive **including the inner part**. If folded down to the root,
    /// the outer key and the inner key become the same archive.
    #[test]
    fn a_nested_archive_is_identified_down_to_the_inner_one() {
        let inner = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\outer.zip"),
            PathBuf::from("inner.7z"),
        );
        assert_eq!(
            parts(&identity_of(&inner).expect("Identity of a nested archive")),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["inner.7z".to_string()]
            )
        );
    }

    /// Even with multi-level nesting, each level is a different archive (each level can hold its
    /// own key).
    #[test]
    fn each_level_of_a_deeply_nested_chain_is_a_different_archive() {
        let mid = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\outer.zip"),
            PathBuf::from("mid.zip"),
        );
        let inner = VirtualPath::Archive {
            archive_path: Box::new(mid.clone()),
            internal_path: PathBuf::from("inner.7z"),
        };

        let mid_identity = identity_of(&mid).expect("An intermediate archive");
        let inner_identity = identity_of(&inner).expect("An inner archive");
        assert_eq!(
            parts(&mid_identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["mid.zip".to_string()]
            )
        );
        assert_eq!(
            parts(&inner_identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["mid.zip".to_string(), "inner.7z".to_string()]
            )
        );
        assert!(!same_archive_identity(&mid_identity, &inner_identity));
    }

    /// **A name inside an archive cannot carry the lookup key of a key out of the archive**
    /// (#1972).
    ///
    /// An entry name is decided by whoever made the archive. `PathBuf::join` is replaced by an
    /// absolute path, so if it stayed in the appending form, a single entry named `C:/secret.zip`
    /// would let a key that the user put into the real `C:\secret.zip` be used on the side of the
    /// crafted archive.
    #[test]
    fn an_absolute_entry_name_has_no_identity() {
        let crafted = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\evil.zip"),
            PathBuf::from(r"C:\secret.zip"),
        );

        assert!(
            identity_of(&crafted).is_none(),
            "A key is given to a name that cannot be expressed with normal components alone"
        );
    }

    /// `..` is treated the same (it could point at the key of the archive one level outside).
    #[test]
    fn a_parent_component_in_an_entry_name_has_no_identity() {
        let crafted = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\outer.zip"),
                PathBuf::from("mid.zip"),
            )),
            internal_path: PathBuf::from(r"..\..\secret.7z"),
        };

        assert!(identity_of(&crafted).is_none());
    }

    /// **If a parent level has an abnormal component, its inner part cannot hold a key either.** If
    /// it is judged per level and only the inner part is let through, the contents of a crafted
    /// intermediate archive fall to the same key as the normal route.
    #[test]
    fn an_abnormal_component_anywhere_in_the_chain_removes_the_identity() {
        let crafted = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\outer.zip"),
                PathBuf::from(r"C:/mid.zip"),
            )),
            internal_path: PathBuf::from("inner.7z"),
        };

        assert!(identity_of(&crafted).is_none());
    }
    /// **Even inside the same archive, a crafted name is not folded into the same key as a normal
    /// entry** (PR#1976 review P1).
    ///
    /// If `secret.zip` (normal) and `C:/secret.zip` (crafted) are lined up in `outer.zip`, the
    /// latter appears under a synthetic directory `C:` in the ZIP enumeration and **can be
    /// entered**. If non-normal components are merely dropped, the two become the same identity,
    /// and a key put into the normal one is passed to the provider of the crafted one — the
    /// boundary this function guards, "do not leak a key to an archive it does not point at", is
    /// broken from the inside without even going outside the archive.
    #[test]
    fn a_crafted_entry_name_does_not_share_a_key_with_a_sibling() {
        let outer = PathBuf::from(r"C:\work\outer.zip");
        let normal = identity_of(&VirtualPath::from_archive(
            outer.clone(),
            PathBuf::from("secret.zip"),
        ));
        let crafted = identity_of(&VirtualPath::from_archive(
            outer,
            PathBuf::from(r"C:/secret.zip"),
        ));

        assert_eq!(
            parts(&normal.expect("A normal entry can have an identity")),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["secret.zip".to_string()]
            )
        );
        assert!(
            crafted.is_none(),
            "A key is given to a crafted entry name (it could fold with a normal entry)"
        );
    }

    /// **Case is distinguished inside the same archive** (the second item of PR#1976 review P1).
    ///
    /// A physical path follows the Windows rule, so `C:\A.ZIP` and `c:\a.zip` are the same file,
    /// but a name inside an archive is a string the archive decided, and the provider enumerates
    /// and searches by exact match — that is, in the same `outer.zip`, `secret.zip` and
    /// `SECRET.ZIP` **both exist and can be opened separately**. If the whole were folded into a
    /// single path and compared case-insensitively, a key put into one would be passed to the
    /// provider of the other, and re-entering one would also erase the key of the other.
    #[test]
    fn two_entries_differing_only_in_case_do_not_share_a_key() {
        let outer = PathBuf::from(r"C:\work\outer.zip");
        let lower = identity_of(&VirtualPath::from_archive(
            outer.clone(),
            PathBuf::from("secret.zip"),
        ))
        .expect("A normal entry");
        let upper = identity_of(&VirtualPath::from_archive(
            outer,
            PathBuf::from("SECRET.ZIP"),
        ))
        .expect("An uppercase entry");

        assert!(
            !same_archive_identity(&lower, &upper),
            "Another entry in the same archive has the same key"
        );

        let store = ArchivePassword::new();
        store.set(&lower, Some("hunter2".to_string()));
        assert_eq!(
            store.password_for_identity(&upper),
            None,
            "The key leaks to an archive that was not pointed at"
        );

        // Even if one is forgotten, the key of the other remains (re-entering does not drag it in).
        store.set(&upper, Some("swordfish".to_string()));
        store.set(&upper, None);
        assert_eq!(
            store.password_for_identity(&lower),
            Some("hunter2".to_string()),
            "The key disappears when another entry is re-entered"
        );
    }

    /// **Spelling variation of the root is folded as before** (the same rule as #1502). Even if the
    /// inside is made distinguishing, the case-insensitivity on the physical path side is not lost.
    #[test]
    fn the_physical_root_still_folds_case_for_a_nested_archive() {
        let lower = identity_of(&VirtualPath::from_archive(
            PathBuf::from(r"c:\work\outer.zip"),
            PathBuf::from("inner.7z"),
        ))
        .unwrap();
        let upper = identity_of(&VirtualPath::from_archive(
            PathBuf::from(r"C:\WORK\OUTER.ZIP"),
            PathBuf::from("inner.7z"),
        ))
        .unwrap();

        assert!(
            same_archive_identity(&lower, &upper),
            "Two spellings that point at the same physical archive are treated as different archives"
        );
    }

    /// A path that is not an archive (cloud etc.) has no identity.
    #[test]
    fn a_path_that_is_not_an_archive_has_no_identity() {
        assert!(identity_of(&VirtualPath::Shell("::{GUID}".to_string())).is_none());
    }

    /// **A key deposited to an identity can be looked up from a temporary path with an alias** (the
    /// main point of #1972).
    #[test]
    fn a_temporary_path_resolves_to_the_archive_it_was_spilled_from() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        store.set(&identity, Some("hunter2".to_string()));

        assert_eq!(
            store.password_for(&temp),
            None,
            "It could be looked up before the alias was attached"
        );

        let guard = ArchivePassword::alias(&store, &temp, &identity);
        assert_eq!(store.password_for(&temp), Some("hunter2".to_string()));

        drop(guard);
        assert_eq!(
            store.password_for(&temp),
            None,
            "The alias remains even after the guard is dropped"
        );
    }

    /// **An alias does not duplicate the key.** What makes it forget is the one place of the
    /// identity, and if a copy remained on the alias side a rejected key would survive.
    #[test]
    fn forgetting_the_key_reaches_the_aliased_path_too() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        store.set(&identity, Some("wrong".to_string()));
        let _guard = ArchivePassword::alias(&store, &temp, &identity);

        store.set(&identity, None);

        assert_eq!(store.password_for(&temp), None);
        assert!(
            store.is_empty(),
            "A copy of the key remains on the alias side"
        );
    }

    /// An alias works only on the temporary path it was attached to (it does not leak to the
    /// temporary path of another archive).
    #[test]
    fn an_alias_applies_only_to_the_path_it_was_registered_for() {
        let store = Arc::new(ArchivePassword::new());
        let identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        store.set(&identity, Some("hunter2".to_string()));
        let _guard =
            ArchivePassword::alias(&store, Path::new(r"C:\Temp\abc123\inner.7z"), &identity);

        assert_eq!(
            store.password_for(Path::new(r"C:\Temp\def456\inner.7z")),
            None,
            "The key leaks to a temporary path made by another extraction"
        );
    }

    /// **`JobArchivePassword` looks up and deposits by re-reading a temporary path to the identity
    /// with the alias** (#2187).
    ///
    /// What copy / move passes is the temporary path of a nested archive
    /// (`ArchiveFileSystem::archive_path`), so depositing with
    /// `ArchiveIdentity::physical(temp_path)` would fix it to a path that never appears again (the
    /// note in the doc of [`ArchivePassword::set`]). By going through `identity_for`, this pins
    /// down that a key that passed is deposited to **the identity of the archive** and does not
    /// remain on the temporary path itself.
    #[test]
    fn job_password_resolves_alias_for_retry_and_accept() {
        let store = Arc::new(ArchivePassword::new());
        let nested_identity = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.zip"),
            vec![OsString::from("inner.7z")],
        );
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        let guard = ArchivePassword::alias(&store, &temp, &nested_identity);

        let ui = RecordingUi::new(vec![]);
        let source = JobArchivePassword::new(&store, &ui);
        source.accept(&temp, "k");

        assert_eq!(
            store.password_for_identity(&nested_identity),
            Some("k".to_string()),
            "The accepted key is not deposited to the identity of the archive"
        );
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(temp.clone())),
            None,
            "The key is fixed to the temporary path itself (a path that never appears again)"
        );

        let ui = RecordingUi::new(vec![None]);
        let source = JobArchivePassword::new(&store, &ui);
        assert_eq!(source.password(&temp, true), None, "The UI answers None");
        assert_eq!(
            store.password_for_identity(&nested_identity),
            None,
            "The rejected key remains in the deposit of the identity"
        );

        drop(guard);
    }

    /// Even if the same temporary path is attached again, there is still one entry (the lookup is
    /// not left to the order).
    #[test]
    fn registering_the_same_temporary_path_again_replaces_the_alias() {
        let store = Arc::new(ArchivePassword::new());
        let temp = PathBuf::from(r"C:\Temp\abc123\inner.7z");
        let first = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\a.zip"),
            vec![OsString::from("inner.7z")],
        );
        let second = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\b.zip"),
            vec![OsString::from("inner.7z")],
        );
        store.set(&second, Some("hunter2".to_string()));

        let _a = ArchivePassword::alias(&store, &temp, &first);
        let _b = ArchivePassword::alias(&store, &temp, &second);

        assert_eq!(store.alias_count(), 1);
        assert_eq!(store.password_for(&temp), Some("hunter2".to_string()));
    }
}
