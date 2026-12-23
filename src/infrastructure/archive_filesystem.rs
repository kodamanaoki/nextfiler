use crate::domain::archive_provider::{
    ArchiveFileSystemFactory, ArchiveProvider, is_archive_extension,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{ListingSink, ResourceKey};
use crate::domain::{FileItem, FileSystem, FileType};
use crate::infrastructure::transfer_utils::check_cancellation;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

mod writable;

use writable::WriteState;

/// The archive-internal path handed to the provider (the form with the leading and trailing
/// separators dropped and `/` as the separator, #1477).
///
/// **The same normalization as the write side (`writable.rs`) is applied to the read side too.**
/// The destination of a transfer is built as `"/name"` by `join_child("", name)`, and stays in
/// that form in the Undo record — the Undo of a move reads the recorded destination as the source,
/// so unless the read side drops the leading `/`, it fails with `entry not found: /y.txt`
/// (reproduced on a real machine).
fn entry_path(path: &Path) -> PathBuf {
    PathBuf::from(writable::normalize(path))
}

/// An adapter that handles an archive file as the `FileSystem` trait.
///
/// By delegating the work to `ArchiveProvider`, several compression formats such as ZIP / RAR /
/// 7z / the tar family can be navigated uniformly as a file system.
///
/// # Writing (#1477)
/// Only **a ZIP that is a physical archive** can be written (`ArchiveProvider::editor` is `Some`,
/// and it is not a nested temporary copy). Nested archives and non-ZIP archives remain read-only
/// as before (`as_writable` is `None`). Compression operations (`as_compressible`) are always
/// `None`.
///
/// An archive can be changed only by one rewrite, so the additive operations (`open_write` /
/// `create_dir` / `create_file` / `update_timestamps`) between `begin_write_batch` and
/// `commit_write_batch` are staged and applied at once at commit. Outside a batch each is applied
/// once on the spot. The rewriting operations (rename, delete, duplicate) are always applied on
/// the spot. A deletion inside an archive has no Recycle Bin and cannot be restored (it is outside
/// the scope of Undo).
///
/// # Path rules
/// A path inside the archive is expressed as a relative path separated by `/`.
/// The root is expressed by an empty string or `"."`.
pub struct ArchiveFileSystem {
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    /// A handle that manages the lifetime of the temporary directories extracted to open nested
    /// archives. The temporary directories are deleted along with it on Drop. Empty when a
    /// physical archive is opened directly.
    _temp_guards: Vec<tempfile::TempDir>,
    /// The claim ticket for registering the temporary path with the custodian as an alias of the
    /// archive's identity (#1972).
    ///
    /// **Held for the same lifetime as the temporary directories.** The provider looks up the key
    /// by `archive_path` (= the temporary path), so the key of the inner archive arrives only
    /// while this registration is alive.
    _password_alias: Option<crate::application::archive_password::ArchiveAliasGuard>,
    /// Where a key is stored temporarily (#2187).
    ///
    /// To deliver an input value to the provider,
    /// [`open_read_with_password`](Self::open_read_with_password) has no choice but to put it on
    /// the custodian — the provider receives a key only through
    /// `password_for(archive_path)`. `None` is for an FS that cannot ask for a key (directly
    /// assembled in tests, etc.).
    password: Option<Arc<crate::application::archive_password::ArchivePassword>>,
    /// The state of a write batch (#1477). The means of writing live independently of the FS, so
    /// it is an `Arc`.
    writes: Arc<WriteState>,
    /// The root physical archive from which the mark is inherited (#2896). The outer physical
    /// archive even when nested. `None` means the root is unknown.
    zone_origin: Option<PathBuf>,
}

impl ArchiveFileSystem {
    pub fn new(archive_path: PathBuf, provider: Arc<dyn ArchiveProvider>) -> Self {
        Self {
            zone_origin: Some(archive_path.clone()),
            archive_path,
            provider,
            _temp_guards: Vec::new(),
            _password_alias: None,
            password: None,
            writes: Arc::default(),
        }
    }

    /// Creates one with temporary directory guards (for nested archives).
    pub fn with_temp_guards(
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
    ) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: temp_guards,
            _password_alias: None,
            password: None,
            writes: Arc::default(),
            zone_origin: None,
        }
    }

    /// Creates one with a key alias registration (for nested archives, #1972).
    pub fn with_password_alias(
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        alias: crate::application::archive_password::ArchiveAliasGuard,
    ) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: temp_guards,
            _password_alias: Some(alias),
            password: None,
            writes: Arc::default(),
            zone_origin: None,
        }
    }

    /// Sets the root physical archive from which the mark is inherited (#2896).
    pub fn with_zone_origin(mut self, root: Option<PathBuf>) -> Self {
        self.zone_origin = root;
        self
    }

    /// Gives it the custodian of keys (#2187). `open_read_with_password` temporarily stores the
    /// input value here and then reopens the provider.
    pub fn with_password_store(
        mut self,
        store: Arc<crate::application::archive_password::ArchivePassword>,
    ) -> Self {
        self.password = Some(store);
        self
    }
}

impl FileSystem for ArchiveFileSystem {
    /// Enumerates the entries directly under `path`. A `".."` entry is always added at the start.
    ///
    /// When `path` is an empty string or `"."`, it is regarded as the root and the `path` field of
    /// `".."` is set to `".."`. Otherwise `path.parent()` is used as the path of `".."`.
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // Once the token is set, the reader (`ArchiveSource`) returns the original I/O failure
        // without resuming. Raising that as it is would make the failure of an old navigation an
        // error modal, so first check whether it has been canceled and only then return the
        // original error (the same rule as `local_filesystem/archive.rs::write_entry` on the
        // extraction side, #2090).
        let path = entry_path(path);
        let path = path.as_path();
        let entries = match self
            .provider
            .list_directory(&self.archive_path, path, cancel)
        {
            Ok(entries) => entries,
            Err(e) => {
                check_cancellation(cancel)?;
                return Err(e);
            }
        };

        let mut items = Vec::new();

        // Add the parent directory ".."
        // Decide whether it is the root (empty string or .)
        let is_root = path.as_os_str().is_empty() || path == Path::new(".");

        items.push(FileItem::new(
            "..".to_string(),
            if is_root {
                PathBuf::from("..")
            } else {
                path.parent().unwrap_or(Path::new("")).to_path_buf()
            },
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        for entry in entries {
            let file_type = if entry.is_dir {
                FileType::Directory
            } else if is_archive_extension(&entry.name) {
                // An archive inside an archive (nested) can also be entered, as on a physical FS.
                FileType::Archive
            } else {
                FileType::File
            };

            items.push(FileItem::new(
                entry.name,
                PathBuf::from(&entry.path),
                file_type,
                entry.size,
                entry.last_modified,
                0,
            ));
        }

        sink.push_batch(items);
        Ok(())
    }

    /// Returns whether the entry for `path` exists. The compatibility form that folds a failure
    /// into `false`. A caller that needs the distinction uses [`try_exists`](Self::try_exists).
    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// Returns whether the entry for `path` exists. The judgment is delegated to
    /// `ArchiveProvider`. During a write batch, the staged additions are looked at first
    /// (`writable.rs`, #1477).
    ///
    /// `FileSystem::exists` has no port for a token, so it is `None` (see the doc of `open_read`).
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        self.try_exists_impl(path)
    }

    /// Answers many paths with one call to the format's `exists_each` (#3461). Asking `try_exists`
    /// for each opens and scans the archive every time, which is quadratic for a long list; a ZIP
    /// answers all of them from one scan, by the same rule as `try_exists` (the names a listing
    /// leaves out, such as `__MACOSX/`, count too). The root and staged additions are present
    /// without asking the provider, and a failure comes back as the provider's answer for that
    /// path.
    fn try_exists_each(
        &self,
        paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
        answered: &dyn Fn(usize),
    ) -> Vec<Result<bool, AppError>> {
        let mut out: Vec<Option<Result<bool, AppError>>> = Vec::with_capacity(paths.len());
        let mut asked_at = Vec::new();
        let mut asked = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let key = writable::normalize(p);
            if key.is_empty() || self.is_staged(&key) {
                out.push(Some(Ok(true)));
            } else {
                out.push(None);
                asked_at.push(i);
                asked.push(PathBuf::from(key));
            }
        }
        // One scan answers all of them, so there is no count in between.
        answered(paths.len() - asked.len());
        if !asked.is_empty() {
            let answers = self
                .provider
                .exists_each(&self.archive_path, &asked, cancel);
            answered(
                answers
                    .iter()
                    .filter(|a| !matches!(a, Err(AppError::OperationCancelled)))
                    .count(),
            );
            for (i, answer) in asked_at.into_iter().zip(answers) {
                out[i] = Some(answer);
            }
        }
        out.into_iter()
            .map(|a| a.unwrap_or(Err(AppError::OperationCancelled)))
            .collect()
    }

    /// The check inside an archive is case-sensitive (because the provider's check is an exact
    /// match, #1477).
    fn name_equivalence(&self) -> crate::domain::file_system::NameEquivalence {
        crate::domain::file_system::NameEquivalence::Exact
    }

    /// Only the editable format of a physical archive (ZIP) can be written (#1477). A nested
    /// archive (a temporary copy) stays read-only, because rewriting it would not return to the
    /// original archive.
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        (self._temp_guards.is_empty() && self.provider.editor().is_some()).then_some(self)
    }

    /// The zone of a fetched copy follows the mark of the root physical archive (#2896). If the
    /// root has no mark, none is attached (the same as Explorer's extraction). A root that cannot
    /// be read (moved or locked) and a value that cannot be interpreted are Internet. When the
    /// root is unknown, the source cannot be trusted either, so it is Internet.
    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        use crate::domain::zone_identifier::ZoneId;
        match &self.zone_origin {
            // Do not read "could not be read" (the root was moved, is locked, etc.) as "no mark"
            // (PR#2905 review P2).
            Some(root) => crate::infrastructure::zone_identifier::read_as_origin(root),
            None => Some(ZoneId::Internet),
        }
    }

    /// For a physical archive, the path of the archive file (#1477). A nested archive (a temporary
    /// copy) cannot claim a physical identity, so it is `None`.
    fn backing_file(&self) -> Option<&std::path::Path> {
        self._temp_guards
            .is_empty()
            .then_some(self.archive_path.as_path())
    }

    /// There is no concept of a drive inside an archive, so it always returns an empty vector.
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    /// Returns the `FileItem` for `path`.
    ///
    /// `".."` is returned immediately as `ParentDir`. Otherwise it **enumerates the parent
    /// directory, looks up the entry of that name**, and judges `Directory` / `File` by the
    /// `is_dir` of that entry. `list_directory` returns both implicit and explicit directories
    /// with a `path` without a trailing slash, so judging by the presence of a trailing slash
    /// would misjudge an implicit directory as a File. Referring to the parent's entries matches
    /// `list_directory` structurally and causes no discrepancy in any provider. The size and
    /// modification date are also taken from the same `ArchiveEntry` (already enumerated), so
    /// there is no additional I/O and it returns the same values as `list_directory`. When
    /// dragging virtual files or using the clipboard, the size of `FILEDESCRIPTORW` is filled in
    /// (#1009).
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // Inside an archive, ".." need not be treated as a special ParentDir (it becomes the
        // parent's physical path or a folder inside the archive)
        // But keep it consistent with how list_directory builds ".."
        if path == Path::new("..") {
            return Ok(FileItem::new(
                "..".to_string(),
                PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        self.get_item_impl(path)
    }

    /// Returns the last component of the path as the display name.
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().to_string())
    }

    /// Reads the contents of an entry inside the archive as bytes and returns a read stream.
    ///
    /// When opening a nested archive, the router obtains the bytes of the inner archive through
    /// this route and extracts them to a temporary file. Delegates to
    /// `ArchiveProvider::read_entry`.
    ///
    /// `FileSystem::open_read` has no port for a token, so it is `None` (in #2108 too, the
    /// `open_read` side was left as it was; only the bounded side was wired through).
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let bytes = self
            .provider
            .read_entry(&self.archive_path, &entry_path(path), None)?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    /// Reads up to the first `limit` bytes (#1091).
    ///
    /// The default implementation (`open_read()` + `take()`) is no defense. `open_read()` extracts
    /// the whole entry into a `Vec<u8>` with [`ArchiveProvider::read_entry`] and then returns a
    /// `Cursor`, so even if the reading side cuts it off, the whole amount is already in memory by
    /// the time it comes back. Delegating to [`ArchiveProvider::read_entry_bounded`] bounds **the
    /// extracted amount itself**.
    ///
    /// `cancel` is passed to `read_entry_bounded`. A failure of the provider is folded into
    /// `OperationCancelled` if already canceled (the same rule as `list_directory`, #2090 /
    /// #2108).
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let bytes = match self.provider.read_entry_bounded(
            &self.archive_path,
            &entry_path(path),
            limit,
            cancel,
        ) {
            Ok(bytes) => bytes,
            Err(e) => {
                check_cancellation(cancel)?;
                return Err(e);
            }
        };
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    /// Delegates to [`ArchiveProvider::read_entries_bounded`] and decodes a solid archive in one
    /// pass (#2636). Calling `open_read_bounded` one entry at a time makes a solid 7z cost O(N²)
    /// for N entries.
    ///
    /// The failure of each entry follows the same rule as `open_read_bounded` — folded into
    /// `OperationCancelled` if already canceled.
    fn read_many_bounded(
        &self,
        paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        let normalized: Vec<PathBuf> = paths.iter().map(|p| entry_path(p)).collect();
        let paths: Vec<&Path> = normalized.iter().map(PathBuf::as_path).collect();
        self.provider.read_entries_bounded(
            &self.archive_path,
            &paths,
            limit,
            cancel,
            &mut |index, result| match result {
                Ok(bytes) => on_entry(index, Ok(bytes)),
                Err(e) => on_entry(index, Err(check_cancellation(cancel).err().unwrap_or(e))),
            },
        );
    }

    /// Opens while asking for the key of an encrypted archive (#2187). **This is the only entry
    /// point that asks for a key** — `open_read` / `open_read_bounded` fail silently as before
    /// (preview, content search and entering nested archives use those, so no modal pops up from
    /// a scan the user did not start).
    ///
    /// The provider receives a key only from the custodian (`self.password`; `password_for`), so
    /// the input value obtained from `source` is **temporarily stored and the archive is reopened**
    /// — unlike `with_archive_password` on the extraction side, which passes the key directly,
    /// here the custodian is the only route. If it passes, it is confirmed with
    /// [`ArchivePasswordSource::accept`], and if it does not, it is discarded. **If a key not yet
    /// known to have passed is left in the custodian, the next read of that archive keeps failing
    /// silently.** Between storing and rereading, another entry point that reads the same archive
    /// (preview, content search) may use the unverified key, but that is the same window as the
    /// navigation side's "store the input value before verification" (`open_archive_password`),
    /// and discarding it here when it does not pass is the same too.
    ///
    /// # What counts as "rejected"
    ///
    /// The `read_entry` of the first round **already uses a key that another entry point had
    /// stored, if there is one** (unlike the extraction side, which always tries the first round
    /// without a key). Whether a key was used in that round is measured with `key_in_play`, and if
    /// it failed, it is treated as **asking again from the start (`retry = true`)** — if it asked
    /// with `retry = false`, the source (`JobArchivePassword`) would return the remembered value
    /// as it is, and a round that is certain to be wasted with the same key would eat the frame of
    /// asking the user again (self-review medium).
    ///
    /// An `ArchiveError` in a round where a key was used is also treated the same as a rejection.
    /// The `-p` of RAR4 cannot reject a wrong key at the verification value and gives only a CRC
    /// mismatch of the decoding result (`BadData` → `ArchiveError`) (#2151), so ending immediately
    /// here would, although this route is "the only means of extracting contents from a `-p` rar",
    /// make a typo end in "the archive is corrupt" with no chance to ask again. An `ArchiveError`
    /// in a round where no key was used (RAR4 without a key returns `MissingPassword` →
    /// `Required`) is a genuine failure, so it does not ask.
    ///
    /// It asks **at most 2 times per entry** (the first time + 1 ask again; a round in which the
    /// stored key was rejected asks again from the first time). A 7z with a plain header and RAR4
    /// cannot in principle distinguish a wrong key from corruption (#1397), and the provider route
    /// has no "is this the key asked again" flag of the extraction side. ZIP / rar5 can be decided
    /// definitively by the verification value, but it is cut off at the same limit — the rest can
    /// be done by copying once more.
    ///
    /// Interruption (`source.password` is `None`) ends with [`AppError::ArchivePasswordRequired`]
    /// (the same as the extraction side). With `OperationCancelled` it could not show what was
    /// missing.
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (Some(source), Some(store)) = (source, &self.password) else {
            return self.open_read(path);
        };
        let path = entry_path(path);
        let path = path.as_path();
        let identity = store.identity_for(&self.archive_path);
        // The key this function stored (`accept` if it passes, discard if it does not).
        let mut tentative: Option<String> = None;
        let mut asks = 0usize;
        loop {
            // Whether there is a key the provider uses in this round — the `tentative` that this
            // function stored, or a key that another entry point (navigation, an explicit command,
            // another copy) had stored.
            let key_in_play =
                tentative.is_some() || store.password_for_identity(&identity).is_some();
            let rejected = match self.provider.read_entry(&self.archive_path, path, None) {
                Ok(bytes) => {
                    if let Some(pw) = &tentative {
                        source.accept(&self.archive_path, pw);
                    }
                    return Ok(Box::new(std::io::Cursor::new(bytes)));
                }
                Err(
                    e @ (AppError::ArchivePasswordRequired(_)
                    | AppError::ArchivePasswordIncorrect(_)),
                ) => e,
                // A wrong key of RAR4 is `BadData` → `ArchiveError` (#2151). In a round where a key
                // was passed it may be a wrong key, so ask again once, in the same frame as a
                // rejection (the doc above).
                Err(e @ AppError::ArchiveError(_)) if key_in_play => e,
                Err(other) => {
                    if tentative.take().is_some() {
                        store.set(&identity, None);
                    }
                    return Err(other);
                }
            };
            if tentative.take().is_some() {
                store.set(&identity, None);
            }
            if asks >= 2 {
                return Err(rejected);
            }
            // If a key was used and rejected, ask again — do not let the source return the
            // remembered value, and have it discard the stored key (the `retry` of
            // `JobArchivePassword::password`).
            let Some(pw) = source.password(&self.archive_path, key_in_play) else {
                let name = self
                    .archive_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Err(AppError::ArchivePasswordRequired(name));
            };
            store.set(&identity, Some(pw.clone()));
            tentative = Some(pw);
            asks += 1;
        }
    }

    /// The key is the volume the archive resides on (#1475). The `path` argument (the
    /// archive-internal path) is not looked at — only which volume the archive itself is on
    /// decides whether parallel execution is possible. A nested archive is extracted to a
    /// temporary directory (`_temp_guards`), so it becomes the volume of that.
    fn resource_key(&self, _path: &Path) -> Option<ResourceKey> {
        Some(
            crate::infrastructure::local_filesystem::resource_key::local_resource_key(
                &self.archive_path,
            ),
        )
    }
}

/// The production implementation of `ArchiveFileSystemFactory`.
///
/// Registered with `FileSystemRouter`, it creates an `ArchiveFileSystem` when an archive is
/// opened.
///
/// # The key alias is attached here (#1972)
///
/// A nested archive is written out to a temporary file and then handed to the provider, so the
/// path by which the provider looks up the key **changes every time it is opened**. The archive's
/// identity can be received at only one point, the creation, so here the temporary path is
/// registered as an alias of the identity and the claim ticket is given to the `FileSystem` that
/// was created.
pub struct ArchiveFileSystemFactoryImpl {
    /// The application's single
    /// [`ArchivePassword`](crate::application::archive_password::ArchivePassword).
    /// Held to attach the alias (#1972) and to give to the created FS (#2187; where
    /// `open_read_with_password` temporarily stores the input value). The key value is never read
    /// here.
    password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl ArchiveFileSystemFactoryImpl {
    /// Constructs by handing out the application's single custodian.
    pub fn new(password: Arc<crate::application::archive_password::ArchivePassword>) -> Self {
        Self { password }
    }

    /// A factory with a custodian that nobody looks at (**for tests only**).
    ///
    /// It is not made `Default` — if used by accident in production, the alias of a nested
    /// archive would be attached to **a custodian that is looked up from nowhere**, and silently
    /// revert to #1972 with the key never arriving. The only production entry point is
    /// [`new`](Self::new).
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self::new(Arc::new(
            crate::application::archive_password::ArchivePassword::new(),
        ))
    }
}

impl ArchiveFileSystemFactory for ArchiveFileSystemFactoryImpl {
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
    ) -> Arc<dyn FileSystem> {
        // The root from which the mark is inherited (#2896). If there is an identity, its root; if
        // there is none and temp_guards is empty too, it is a direct open of a physical archive, so
        // that path; otherwise (a temporary copy of unknown source) `None`.
        let zone_origin = match &identity {
            Some(identity) => Some(identity.root().to_path_buf()),
            None if temp_guards.is_empty() => Some(archive_path.clone()),
            None => None,
        };
        // No alias is needed for a direct open of a physical archive. The path the provider
        // receives is the identity as it is, so attaching one would only add an entry to the
        // table.
        let alias = identity
            .filter(|identity| !identity.is_physical())
            .map(|identity| {
                crate::application::archive_password::ArchivePassword::alias(
                    &self.password,
                    &archive_path,
                    &identity,
                )
            });
        // The custodian is the same `Arc` as the provider's (`archive_wiring`). If it is not given
        // here, `open_read_with_password` cannot ask, and only when the copy source is an archive
        // would the key no longer be asked for.
        match alias {
            Some(alias) => Arc::new(
                ArchiveFileSystem::with_password_alias(archive_path, provider, temp_guards, alias)
                    .with_zone_origin(zone_origin)
                    .with_password_store(self.password.clone()),
            ),
            None => Arc::new(
                ArchiveFileSystem::with_temp_guards(archive_path, provider, temp_guards)
                    .with_zone_origin(zone_origin)
                    .with_password_store(self.password.clone()),
            ),
        }
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(Self {
            password: self.password.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockArchiveProvider;

    #[test]
    fn test_list_directory_includes_parent_entry() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider returns empty entries, but ArchiveFileSystem adds ".."
        let items = crate::domain::file_system::collect_directory(&fs, Path::new("folder"))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].file_type, FileType::ParentDir);
    }

    #[test]
    fn test_list_directory_at_root() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        let items = crate::domain::file_system::collect_directory(&fs, Path::new(""))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].path, PathBuf::from(".."));
    }

    #[test]
    fn test_exists_delegates_to_provider() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider::exists always returns true
        assert!(fs.exists(Path::new("any/path")));
    }

    /// Guards that an archive of a provider without an editor (a non-ZIP format) stays read-only
    /// (`as_writable` / `as_compressible` are `None`). That a ZIP is writable is checked by the
    /// tests on the `archive_filesystem/writable.rs` side.
    #[test]
    fn test_read_only_operations_return_none() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        assert!(fs.as_writable().is_none());
        assert!(fs.as_compressible().is_none());
    }

    /// Verifies that, in a ZIP with an explicit directory entry (`folder/`), `get_item` judges
    /// Directory / File correctly even for a path without a trailing slash.
    #[test]
    fn test_get_item_directory_distinction() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("explicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        // list_directory returns the path of a directory without a trailing slash, so it is judged
        // Directory in that form too.
        let item_dir = fs
            .get_item(Path::new("folder"))
            .expect("Failed to get item");
        assert_eq!(item_dir.file_type, FileType::Directory);
        assert_eq!(item_dir.name, "folder");

        let item_file = fs
            .get_item(Path::new("folder/file.txt"))
            .expect("Failed to get item");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "file.txt");
    }

    /// A regression test for implicit directories (only `a/b/c.txt`, with no `a/` or `a/b/`
    /// entries). `get_item` judges an implicit directory as Directory (Issue #601).
    #[test]
    fn test_get_item_implicit_directory() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        let item_a = fs.get_item(Path::new("a")).expect("Failed to get item 'a'");
        assert_eq!(item_a.file_type, FileType::Directory);
        assert_eq!(item_a.name, "a");

        let item_ab = fs
            .get_item(Path::new("a/b"))
            .expect("Failed to get item 'a/b'");
        assert_eq!(item_ab.file_type, FileType::Directory);
        assert_eq!(item_ab.name, "b");

        let item_file = fs
            .get_item(Path::new("a/b/c.txt"))
            .expect("Failed to get item 'a/b/c.txt'");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "c.txt");

        // A path that does not exist is an error.
        assert!(fs.get_item(Path::new("a/nonexistent")).is_err());
    }

    /// `open_read_bounded()` delegates to `read_entry_bounded()` and **does not call
    /// `read_entry()`** (#1091).
    ///
    /// The verification is done at **the boundary of the call**, not by the number of bytes read.
    /// `read_entry()` has a contract of returning after extracting everything, so if it goes
    /// through there, the whole amount is in memory no matter how much is truncated later. A test
    /// that looks only at the number of bytes cannot detect this difference.
    #[test]
    fn bounded_read_delegates_to_bounded_provider_entry_point() {
        use std::sync::Mutex;

        /// A provider that fails if `read_entry()` is called and records the limit of
        /// `read_entry_bounded()`.
        struct SpyProvider {
            seen_limit: Mutex<Option<u64>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!(
                    "read_entry() extracts the whole entry, so it must not be called from the bounded route"
                );
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                limit: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                *self.seen_limit.lock().unwrap() = Some(limit);
                Ok(vec![b'a'; limit as usize])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_limit: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("bomb.zip"), provider.clone());

        let mut buf = Vec::new();
        fs.open_read_bounded(Path::new("huge.txt"), 16, None)
            .expect("bounded read failed")
            .read_to_end(&mut buf)
            .expect("read failed");

        assert_eq!(*provider.seen_limit.lock().unwrap(), Some(16));
        assert_eq!(buf.len(), 16);
    }

    /// `read_many_bounded()` calls `read_entries_bounded()` exactly once and does not decompose it
    /// into per-entry `read_entry_bounded()` calls (#2636).
    ///
    /// Decomposing it would bring a solid archive back to O(N²) for N entries. A test that looks
    /// only at the bytes cannot detect it, because the same result is returned even when
    /// decomposed.
    #[test]
    fn read_many_bounded_delegates_to_provider() {
        use std::sync::Mutex;

        struct SpyProvider {
            batch_calls: Mutex<Vec<(usize, u64)>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["7z"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!("read_entry() must not be called");
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                _: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!("must not be decomposed into read_entry_bounded()");
            }
            fn read_entries_bounded(
                &self,
                _: &Path,
                entry_paths: &[&Path],
                limit: u64,
                _: Option<&AtomicBool>,
                on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
            ) {
                self.batch_calls
                    .lock()
                    .unwrap()
                    .push((entry_paths.len(), limit));
                for index in (0..entry_paths.len()).rev() {
                    on_entry(index, Ok(vec![index as u8]));
                }
            }
        }

        let provider = Arc::new(SpyProvider {
            batch_calls: Mutex::new(Vec::new()),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("solid.7z"), provider.clone());

        let mut got: Vec<(usize, Vec<u8>)> = Vec::new();
        fs.read_many_bounded(
            &[Path::new("a"), Path::new("b"), Path::new("c")],
            16,
            None,
            &mut |index, result| got.push((index, result.expect("entry"))),
        );

        assert_eq!(*provider.batch_calls.lock().unwrap(), vec![(3, 16)]);
        got.sort();
        assert_eq!(got, vec![(0, vec![0]), (1, vec![1]), (2, vec![2])]);
    }

    /// Even with a provider that does not override the batch read (the trait's default
    /// implementation), if already canceled `OperationCancelled` reaches each index exactly once
    /// and nothing is read (#2636).
    #[test]
    fn read_many_bounded_default_provider_honours_cancel() {
        let fs = ArchiveFileSystem::new(PathBuf::from("a.zip"), Arc::new(MockArchiveProvider));
        let cancel = AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        fs.read_many_bounded(
            &[Path::new("x"), Path::new("y"), Path::new("z")],
            16,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        assert_eq!(got, vec![(0, true), (1, true), (2, true)]);
    }

    /// Even with a provider that does not support bounded reads, it does not fall back to the full
    /// extraction of `read_entry()` (#1091).
    ///
    /// `MockArchiveProvider` does not override `read_entry_bounded()` (= the trait's default
    /// implementation). That the default is an error prevents the accident of a provider that
    /// forgot to support bounded reads silently disabling the defense.
    #[test]
    fn bounded_read_errors_instead_of_falling_back_to_full_extraction() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // read_entry() returns Ok(vec![]), so a fallback would succeed.
        assert!(
            fs.open_read_bounded(Path::new("any.txt"), 16, None)
                .is_err(),
            "the default implementation must not fall back to read_entry()"
        );
    }

    fn make_zip(path: &Path) {
        use std::io::Write;
        use zip::write::FileOptions;
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();
    }

    fn mark(path: &Path, body: &str) {
        std::fs::write(format!("{}:Zone.Identifier", path.display()), body).unwrap();
    }

    #[test]
    fn fetched_copy_zone_follows_the_physical_archive() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        let fs = ArchiveFileSystem::new(zip_path.clone(), Arc::new(ZipArchiveProvider::default()));
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);

        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    /// A production physical archive goes through the factory with identity `None` and no
    /// temporary directory (the Physical arm of scheme_provider). Unless that arm decides the root
    /// to be the archive itself, even the contents of an archive without a mark become Internet
    /// (Protected View and SmartScreen appear every time).
    #[test]
    fn factory_takes_the_zone_of_a_physical_archive_from_the_archive_itself() {
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        let fs = ArchiveFileSystemFactoryImpl::for_tests().create(
            zip_path.clone(),
            Arc::new(MockArchiveProvider),
            Vec::new(),
            None,
        );
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);

        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn fetched_copy_zone_reads_unparsable_mark_as_internet() {
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        make_zip(&zip_path);
        mark(&zip_path, "[ZoneTransfer]\r\nZoneId=abc\r\n");
        let fs = ArchiveFileSystem::new(zip_path, Arc::new(MockArchiveProvider));
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn nested_archive_takes_the_zone_of_the_root() {
        use crate::domain::archive_identity::ArchiveIdentity;
        use crate::domain::zone_identifier::ZoneId;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("outer.zip");
        make_zip(&root);
        // The temporary copy side has no mark.
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_path = temp_dir.path().join("inner.zip");
        make_zip(&temp_path);

        let factory = ArchiveFileSystemFactoryImpl::for_tests();
        let fs = factory.create(
            temp_path.clone(),
            Arc::new(MockArchiveProvider),
            vec![temp_dir],
            Some(ArchiveIdentity::nested(
                root.clone(),
                vec!["inner.zip".into()],
            )),
        );
        // Confirm that the root is being looked at (a different answer from the Internet given
        // when the root is unknown) with both the no-mark `None` and a zone other than Internet.
        assert_eq!(fs.fetched_copy_zone(Path::new("a.txt")), None);
        mark(&root, "[ZoneTransfer]\r\nZoneId=2\r\n");
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Trusted)
        );
        // Even if the root is moved after entering, "cannot be read" is not read as "no mark"
        // (PR#2905 review P2). The inside can keep being read from the retained temporary copy, so
        // None here would mean no warning.
        std::fs::remove_file(&root).unwrap();
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );

        // A temporary copy whose root is unknown does not trust its source.
        let temp_dir2 = tempfile::tempdir().unwrap();
        let fs = factory.create(
            temp_path,
            Arc::new(MockArchiveProvider),
            vec![temp_dir2],
            None,
        );
        assert_eq!(
            fs.fetched_copy_zone(Path::new("a.txt")),
            Some(ZoneId::Internet)
        );
    }

    #[test]
    fn test_factory_creates_archive_filesystem() {
        let factory = ArchiveFileSystemFactoryImpl::for_tests();
        let provider = Arc::new(MockArchiveProvider);
        let fs = factory.create(PathBuf::from("test.zip"), provider, Vec::new(), None);
        assert!(fs.list_drives().is_ok());
    }

    /// Verifies that the `cancel` passed to `ArchiveFileSystem::list_directory` reaches
    /// `ArchiveProvider::list_directory` as it is (#2090).
    #[test]
    fn list_directory_hands_the_cancel_token_to_the_provider() {
        use crate::domain::file_system::VecSink;
        use std::sync::Mutex;

        struct SpyProvider {
            seen_token: Mutex<Option<usize>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                cancel: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                *self.seen_token.lock().unwrap() = cancel.map(|c| c as *const AtomicBool as usize);
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_token: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider.clone());

        let token = AtomicBool::new(false);
        let mut sink = VecSink::default();
        fs.list_directory(Path::new(""), &mut sink, Some(&token))
            .expect("list_directory failed");

        let expected = &token as *const AtomicBool as usize;
        assert_eq!(*provider.seen_token.lock().unwrap(), Some(expected));
    }

    /// Verifies that a failure of the provider is converted to `OperationCancelled` if it is
    /// **after cancellation**, and comes out as the original `Io` if it is **before cancellation**
    /// (#2090). Once the token is set, the reader (`ArchiveSource`) returns the original I/O
    /// failure without resuming, so `list_directory` has to tell whether it has been canceled at
    /// the merge point of the error conversion.
    #[test]
    fn a_provider_failure_after_cancellation_is_reported_as_cancelled() {
        use crate::domain::file_system::VecSink;

        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        // (a) If already canceled, it is converted to OperationCancelled.
        let cancelled = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new(""), &mut sink, Some(&cancelled));
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "a failure after cancellation should be OperationCancelled: {result:?}"
        );

        // (b) If not canceled, it comes out as the original Io (it does not turn into
        // OperationCancelled).
        let not_cancelled = AtomicBool::new(false);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new(""), &mut sink, Some(&not_cancelled));
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "a failure without cancellation should be Io: {result:?}"
        );
    }

    /// Verifies that the `cancel` passed to `ArchiveFileSystem::open_read_bounded` reaches
    /// `ArchiveProvider::read_entry_bounded` as it is (#2108).
    #[test]
    fn bounded_read_hands_the_cancel_token_to_the_provider() {
        use std::sync::Mutex;

        struct SpyProvider {
            seen_token: Mutex<Option<usize>>,
        }

        impl ArchiveProvider for SpyProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                panic!(
                    "read_entry() extracts the whole entry, so it must not be called from the bounded route"
                );
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                limit: u64,
                cancel: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                *self.seen_token.lock().unwrap() = cancel.map(|c| c as *const AtomicBool as usize);
                Ok(vec![b'a'; limit as usize])
            }
        }

        let provider = Arc::new(SpyProvider {
            seen_token: Mutex::new(None),
        });
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider.clone());

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new("a.txt"), 16, Some(&token))
            .expect("bounded read failed");

        let expected = &token as *const AtomicBool as usize;
        assert_eq!(*provider.seen_token.lock().unwrap(), Some(expected));
    }

    /// A provider failure of `open_read_bounded` is also folded into `OperationCancelled` **if
    /// already canceled**, by the same rule as `list_directory` (#2108).
    #[test]
    fn a_bounded_read_failure_after_cancellation_is_reported_as_cancelled() {
        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Ok(true)
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
            fn read_entry_bounded(
                &self,
                _: &Path,
                _: &Path,
                _: u64,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        // (a) If already canceled, it is converted to OperationCancelled.
        let cancelled = AtomicBool::new(true);
        let result = fs
            .open_read_bounded(Path::new("a.txt"), 16, Some(&cancelled))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "a failure after cancellation should be OperationCancelled: {result:?}"
        );

        // (b) If not canceled, it comes out as the original Io (it does not turn into
        // OperationCancelled).
        let not_cancelled = AtomicBool::new(false);
        let result = fs
            .open_read_bounded(Path::new("a.txt"), 16, Some(&not_cancelled))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "a failure without cancellation should be Io: {result:?}"
        );
    }

    /// **`try_exists` passes the provider's failure on as it is, and `exists` folds it into
    /// `false`** (#2127). Fails with a mutation where `try_exists` folds it, or where `exists`
    /// panics via `unwrap` or the like.
    #[test]
    fn try_exists_propagates_the_provider_failure_and_exists_folds_it() {
        struct AlwaysFailingProvider;

        impl ArchiveProvider for AlwaysFailingProvider {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                Err(AppError::Io(std::io::Error::from_raw_os_error(59)))
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }

        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), Arc::new(AlwaysFailingProvider));

        let result = fs.try_exists(Path::new("a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.raw_os_error() == Some(59)),
            "try_exists should pass the provider's failure on as it is: {result:?}"
        );

        assert!(
            !fs.exists(Path::new("a.txt")),
            "exists should fold a failure into false"
        );
    }

    // ─── open_read_with_password (#2187) ─────────────────────────────

    use crate::application::archive_password::ArchivePassword;
    use crate::domain::file_system::ArchivePasswordSource;
    use std::collections::VecDeque;
    use std::io::Read;
    use std::sync::Mutex;

    /// A provider that imitates being readable / unreadable with the custodian's key. Only
    /// `read_entry` looks at the key.
    ///
    /// The answer per key: none → `Required`, `good` → the body, `corrupt` → `ArchiveError` (the
    /// same type as a wrong RAR4 key, #2151), `io` → `Io` (a failure on the environment's side),
    /// anything else → `Incorrect`. When `broken` is set, `ArchiveError` regardless of the key (a
    /// broken archive that needs no key).
    struct KeyedProvider {
        store: Arc<ArchivePassword>,
        calls: Mutex<usize>,
        broken: AtomicBool,
    }

    impl KeyedProvider {
        fn new(store: Arc<ArchivePassword>) -> Self {
            Self {
                store,
                calls: Mutex::new(0),
                broken: AtomicBool::new(false),
            }
        }
    }

    impl ArchiveProvider for KeyedProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            Ok(true)
        }
        fn read_entry(
            &self,
            archive_path: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            *self.calls.lock().unwrap() += 1;
            if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AppError::ArchiveError("broken".to_string().into()));
            }
            match self.store.password_for(archive_path).as_deref() {
                None => Err(AppError::ArchivePasswordRequired("a.zip".to_string())),
                Some("good") => Ok(b"secret".to_vec()),
                Some("corrupt") => Err(AppError::ArchiveError("bad data".to_string().into())),
                Some("io") => Err(AppError::Io(std::io::Error::other("network"))),
                Some(_) => Err(AppError::ArchivePasswordIncorrect("a.zip".to_string())),
            }
        }
    }

    /// A source that records the history of the `retry` it was asked with and returns the prepared
    /// answers in order.
    struct ScriptedSource {
        answers: Mutex<VecDeque<Option<String>>>,
        asked: Mutex<Vec<bool>>,
        accepted: Mutex<Vec<(PathBuf, String)>>,
    }

    impl ScriptedSource {
        fn new(answers: Vec<Option<&str>>) -> Self {
            Self {
                answers: Mutex::new(
                    answers
                        .into_iter()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
                asked: Mutex::new(Vec::new()),
                accepted: Mutex::new(Vec::new()),
            }
        }
    }

    impl ArchivePasswordSource for ScriptedSource {
        fn password(&self, _archive_path: &Path, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop_front().flatten()
        }

        fn accept(&self, archive_path: &Path, password: &str) {
            self.accepted
                .lock()
                .unwrap()
                .push((archive_path.to_path_buf(), password.to_string()));
        }
    }

    /// **Asks only once, and the key that passed remains stored.**
    #[test]
    fn open_read_with_password_asks_once_and_keeps_the_accepted_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("it should be readable")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false]);
        assert_eq!(
            *source.accepted.lock().unwrap(),
            vec![(archive_path.clone(), "good".to_string())]
        );
        assert_eq!(
            store.password_for_identity(
                &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path)
            ),
            Some("good".to_string())
        );
    }

    /// **After a wrong key it asks again with `retry = true`, and if that succeeds the correct key
    /// remains.**
    #[test]
    fn open_read_with_password_reasks_with_retry_after_incorrect() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("bad"), Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("it should be readable the second time")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false, true]);
        assert_eq!(
            store.password_for(&PathBuf::from("a.zip")),
            Some("good".to_string())
        );
    }

    /// **Asking again happens only once.** If all 3 are wrong keys it ends with
    /// `ArchivePasswordIncorrect`, and the number of asks is cut off at 2 (the first time + 1 ask
    /// again). No stored key is left either.
    #[test]
    fn open_read_with_password_stops_after_one_reask() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("bad"), Some("bad"), Some("bad")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordIncorrect(_))),
            "{result:?}"
        );
        assert_eq!(
            source.asked.lock().unwrap().len(),
            2,
            "should ask again only once"
        );
        assert_eq!(
            store.password_for(&archive_path),
            None,
            "a stored key remains"
        );
    }

    /// **An interruption (`None`) ends with `ArchivePasswordRequired` and stores nothing.**
    #[test]
    fn open_read_with_password_cancel_ends_with_required_and_keeps_nothing() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![None]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );
        assert_eq!(store.password_for(&archive_path), None);
        assert!(source.accepted.lock().unwrap().is_empty());
    }

    /// **Even for a failure other than the key (an `Io` on the environment's side), a key that has
    /// not passed is discarded.** It does not ask again either (changing the key does not fix it).
    #[test]
    fn open_read_with_password_drops_tentative_key_on_non_password_failure() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("io"), Some("good")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(matches!(result, Err(AppError::Io(_))), "{result:?}");
        assert_eq!(source.asked.lock().unwrap().len(), 1, "asked again on Io");
        assert_eq!(store.password_for(&archive_path), None);
    }

    /// **An `ArchiveError` in a round where a key was passed is the same as a rejection** (a wrong
    /// RAR4 key gives only `BadData` → `ArchiveError`, #2151) — it asks again once with
    /// `retry = true`, and if that passes the correct key remains. Fails if `ArchiveError` is
    /// turned back into an immediate end (self-review medium).
    #[test]
    fn open_read_with_password_reasks_once_after_archive_error_with_a_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.rar");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("corrupt"), Some("good")]);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("it should be readable with the key asked again")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(*source.asked.lock().unwrap(), vec![false, true]);
        assert_eq!(store.password_for(&archive_path), Some("good".to_string()));

        // If the key asked again gives the same, it ends as corruption (the limit is shared with
        // `Incorrect`). No stored key is left either.
        let store = Arc::new(ArchivePassword::new());
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("corrupt"), Some("corrupt"), Some("corrupt")]);
        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchiveError(_))),
            "{result:?}"
        );
        assert_eq!(source.asked.lock().unwrap().len(), 2);
        assert_eq!(store.password_for(&archive_path), None);
    }

    /// **An `ArchiveError` in a round where no key was used is a genuine failure** — returned as
    /// it is without asking. Fails if the `key_in_play` condition is removed (a key would be asked
    /// for every broken archive).
    #[test]
    fn open_read_with_password_does_not_ask_for_archive_error_without_a_key() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        provider
            .broken
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let source = ScriptedSource::new(vec![Some("good")]);

        let result = fs
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchiveError(_))),
            "{result:?}"
        );
        assert!(
            source.asked.lock().unwrap().is_empty(),
            "asked for a broken archive"
        );
    }

    /// A stand-in for the UI that goes through the real source (`JobArchivePassword`). Returns the
    /// answers in order and records `retry`.
    struct ScriptedUi {
        answers: Mutex<VecDeque<Option<String>>>,
        asked: Mutex<Vec<bool>>,
    }

    impl ScriptedUi {
        fn new(answers: Vec<Option<&str>>) -> Self {
            Self {
                answers: Mutex::new(
                    answers
                        .into_iter()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::domain::job_ui::JobUiDelegate for ScriptedUi {
        fn ask_overwrite(
            &self,
            _: &crate::domain::job_ui::ConflictInfo,
            _: bool,
        ) -> crate::domain::job_ui::OverwriteChoice {
            crate::domain::job_ui::OverwriteChoice::Overwrite
        }

        fn ask_archive_password(&self, _archive_name: &str, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop_front().flatten()
        }
    }

    /// **If a key that another entry point had stored is rejected, the user is asked twice, as
    /// asking again from the start.**
    ///
    /// The real `JobArchivePassword` returns the remembered value as it is when `retry = false`,
    /// so asking with `retry = false` in the rejected round makes a wasted round with the same key
    /// eat the frame of asking again, and the user is asked only once (self-review medium). An
    /// implementation that does not pass `key_in_play` to `retry` (always starting from `false`)
    /// fails because `asked` becomes only `[true]`.
    #[test]
    fn open_read_with_password_reasks_twice_when_a_stored_key_is_rejected() {
        use crate::application::archive_password::JobArchivePassword;
        use crate::domain::archive_identity::ArchiveIdentity;

        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");
        // A key that another entry point (navigation, an explicit command) had stored, which does
        // not pass for this entry.
        store.set(
            &ArchiveIdentity::physical(archive_path.clone()),
            Some("stale".to_string()),
        );
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider)
            .with_password_store(store.clone());
        let ui = ScriptedUi::new(vec![Some("typo"), Some("good")]);
        let source = JobArchivePassword::new(&store, &ui);

        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("it should be readable with the second input")
            .read_to_end(&mut buf)
            .unwrap();

        assert_eq!(buf, b"secret");
        assert_eq!(
            *ui.asked.lock().unwrap(),
            vec![true, true],
            "a round in which the stored key was rejected asks again from the start (Retry wording), asking the user twice"
        );
        assert_eq!(store.password_for(&archive_path), Some("good".to_string()));
    }

    /// **An FS with no `source`, or with no custodian, does not ask.**
    #[test]
    fn open_read_with_password_without_source_or_store_never_asks() {
        let store = Arc::new(ArchivePassword::new());
        let archive_path = PathBuf::from("a.zip");

        // (a) With a store, and source is None.
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = ArchiveFileSystem::new(archive_path.clone(), provider).with_password_store(store);
        let result = fs
            .open_read_with_password(Path::new("x.txt"), None)
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );

        // (b) An FS without a custodian (`ArchiveFileSystem::new`), with a source.
        let store2 = Arc::new(ArchivePassword::new());
        let provider2 = Arc::new(KeyedProvider::new(store2));
        let fs2 = ArchiveFileSystem::new(archive_path, provider2);
        let source = ScriptedSource::new(vec![Some("good")]);
        let result = fs2
            .open_read_with_password(Path::new("x.txt"), Some(&source))
            .map(|_| ());
        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "{result:?}"
        );
        assert!(
            source.asked.lock().unwrap().is_empty(),
            "an FS without a custodian asked"
        );
    }

    /// **A nested archive stores its key by the archive's identity, not by the temporary path**
    /// (the same discipline as #1972).
    #[test]
    fn open_read_with_password_keys_nested_archive_by_identity_not_temp_path() {
        use crate::domain::archive_identity::ArchiveIdentity;

        let store = Arc::new(ArchivePassword::new());
        let temp_path = PathBuf::from(r"C:\Temp\abc123\inner.zip");
        let nested_identity = ArchiveIdentity::physical(PathBuf::from(r"C:\outer.zip"))
            .join(std::ffi::OsStr::new("inner.zip"));

        let factory = ArchiveFileSystemFactoryImpl::new(store.clone());
        let provider = Arc::new(KeyedProvider::new(store.clone()));
        let fs = factory.create(
            temp_path.clone(),
            provider,
            Vec::new(),
            Some(nested_identity.clone()),
        );

        let source = ScriptedSource::new(vec![Some("good")]);
        let mut buf = Vec::new();
        fs.open_read_with_password(Path::new("x.txt"), Some(&source))
            .expect("it should be readable")
            .read_to_end(&mut buf)
            .unwrap();
        assert_eq!(buf, b"secret");

        assert_eq!(
            store.password_for_identity(&nested_identity),
            Some("good".to_string()),
            "the key was not stored under the archive's identity"
        );
        assert_eq!(
            store.password_for_identity(&ArchiveIdentity::physical(temp_path)),
            None,
            "the key is pinned to the temporary path itself"
        );
    }

    // ─── try_exists_each (#3461) ─────────────────────────────────────

    /// A provider that counts how it was asked and delegates to the real ZIP provider.
    struct CountingZip {
        inner: crate::infrastructure::zip_provider::ZipArchiveProvider,
        listings: std::sync::atomic::AtomicUsize,
        lookups: std::sync::atomic::AtomicUsize,
        batches: std::sync::atomic::AtomicUsize,
    }

    impl ArchiveProvider for CountingZip {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(
            &self,
            a: &Path,
            c: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            self.listings
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.list_entries(a, c)
        }
        fn list_directory(
            &self,
            a: &Path,
            p: &Path,
            c: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
            self.inner.list_directory(a, p, c)
        }
        fn exists(&self, a: &Path, p: &Path, c: Option<&AtomicBool>) -> Result<bool, AppError> {
            self.lookups
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.exists(a, p, c)
        }
        fn exists_each(
            &self,
            a: &Path,
            p: &[PathBuf],
            c: Option<&AtomicBool>,
        ) -> Vec<Result<bool, AppError>> {
            self.batches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.exists_each(a, p, c)
        }
        fn read_entry(
            &self,
            a: &Path,
            p: &Path,
            c: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            self.inner.read_entry(a, p, c)
        }
    }

    /// `try_exists_each` answers like `try_exists` for a file, an implicit folder, an explicit
    /// folder, a name a listing leaves out (`__MACOSX/`), absent names (one differing only in
    /// case), and the root, with one `exists_each` call and no listing or per-path lookup. Fails
    /// when an answer differs from `try_exists`, when a case-only difference is taken as present,
    /// when a `__MACOSX/` name is taken as gone, or when the provider is asked per path.
    #[test]
    fn try_exists_each_matches_try_exists_in_one_pass() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("each.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.add_directory("explicit/", options).unwrap();
        zip.start_file("implicit/deep/file.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.start_file("top.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.start_file("__MACOSX/x", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();

        let provider = Arc::new(CountingZip {
            inner: Default::default(),
            listings: Default::default(),
            lookups: Default::default(),
            batches: Default::default(),
        });
        let fs = ArchiveFileSystem::new(zip_path, provider.clone());
        let paths: Vec<PathBuf> = [
            "top.txt",
            "implicit",
            "implicit/deep",
            "implicit/deep/file.txt",
            "explicit",
            "explicit/",
            "__MACOSX/x",
            "__MACOSX",
            "missing.txt",
            "implicit/deep/missing.txt",
            "TOP.txt",
            "Implicit",
            "implicit/deep/File.txt",
            "implicit/dee",
            "",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let want = [
            true, true, true, true, true, true, true, true, false, false, false, false, false,
            false, true,
        ];

        let ordering = std::sync::atomic::Ordering::Relaxed;
        let got: Vec<bool> = fs
            .try_exists_each(&paths, None, &|_| {})
            .into_iter()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(got, want);
        assert_eq!(provider.batches.load(ordering), 1, "one batch call");
        assert_eq!(provider.lookups.load(ordering), 0, "no per-path lookup");
        assert_eq!(provider.listings.load(ordering), 0, "no listing");

        let single: Vec<bool> = paths.iter().map(|p| fs.try_exists(p).unwrap()).collect();
        assert_eq!(single, want, "the same answers as try_exists");
    }

    /// The provider's own answers come back in the input order, one per path, with each failure
    /// kept; the root is present without asking. Fails when a failure is turned into an answer for
    /// every path, the order shifts around the root, or the length differs.
    #[test]
    fn try_exists_each_returns_the_provider_answers_in_order() {
        struct Scripted;
        impl ArchiveProvider for Scripted {
            fn supported_extensions(&self) -> &[&str] {
                &["zip"]
            }
            fn list_entries(
                &self,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn list_directory(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<crate::domain::ArchiveEntry>, AppError> {
                Ok(vec![])
            }
            fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
                unreachable!("the batch is answered by exists_each")
            }
            fn exists_each(
                &self,
                _: &Path,
                p: &[PathBuf],
                _: Option<&AtomicBool>,
            ) -> Vec<Result<bool, AppError>> {
                assert_eq!(p, [PathBuf::from("a.txt"), PathBuf::from("b.txt")]);
                vec![
                    Ok(false),
                    Err(AppError::Io(std::io::Error::from_raw_os_error(59))),
                ]
            }
            fn read_entry(
                &self,
                _: &Path,
                _: &Path,
                _: Option<&AtomicBool>,
            ) -> Result<Vec<u8>, AppError> {
                Ok(vec![])
            }
        }
        let fs = ArchiveFileSystem::new(PathBuf::from("t.zip"), Arc::new(Scripted));
        let paths = [
            PathBuf::from("a.txt"),
            PathBuf::from(""),
            PathBuf::from("b.txt"),
        ];
        let counted = std::cell::Cell::new(0);
        let count = |n: usize| counted.set(counted.get() + n);
        let got = fs.try_exists_each(&paths, None, &count);
        assert_eq!(counted.get(), 3, "the answers are counted (#3484)");
        assert_eq!(got.len(), 3);
        assert!(matches!(got[0], Ok(false)));
        assert!(matches!(got[1], Ok(true)));
        assert!(matches!(&got[2], Err(AppError::Io(e)) if e.raw_os_error() == Some(59)));
    }
}
