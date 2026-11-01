//! Creation of Windows shortcuts (`.lnk`) (#590) and resolution of their targets (#1054).
//!
//! The implementation of [`ShortcutResolver`] ([`NativeShortcutResolver`]) is also the entry point
//! for link files in general, and dispatches `.url` (internet shortcuts, #1055) to
//! [`crate::infrastructure::internet_shortcut`].
//!
//! It creates a `.lnk` that points at the target path with `IShellLinkW` and saves it with
//! `IPersistFile::Save`. In the opposite direction, it reads where an existing `.lnk` points with
//! `IPersistFile::Load` + `IShellLinkW::Resolve`. Call it from a thread on which COM (an
//! apartment thread) is initialized (job execution threads are initialized by
//! [`ComScope`](crate::infrastructure::com_scope::ComScope), and the UI thread has called
//! `OleInitialize`).
//!
//! Only a local physical path can be handed to the shell API (a URL-style path of a cloud /
//! archive is not allowed), so a link file on any other FS is handled by
//! [`ShortcutResolver::resolve_remote`] through the route `open_read()` → temporary file → the
//! same interpretation (#1062).

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};
use crate::infrastructure::temp_spill::spill_to_temp;
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SLGP_UNCPRIORITY, SLR_NO_UI, SLR_NOUPDATE, ShellLink,
};
use windows::core::{Interface, PCWSTR};

/// Converts to a NUL-terminated wide string.
fn wide(s: &OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// Creates a shortcut `.lnk` pointing at `target` at `lnk_path`. The working directory is set to
/// the parent of the target.
pub fn create_shortcut(target: &Path, lnk_path: &Path) -> Result<(), AppError> {
    let target_w = wide(target.as_os_str());
    let lnk_w = wide(lnk_path.as_os_str());
    let to_err = |e: windows::core::Error| {
        AppError::InternalError(ErrorDetail::key_with(
            "error-detail-shortcut-create-failed",
            vec![("message", e.to_string())],
        ))
    };
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        link.SetPath(PCWSTR(target_w.as_ptr())).map_err(to_err)?;
        if let Some(parent) = target.parent() {
            let dir_w = wide(parent.as_os_str());
            let _ = link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()));
        }
        let persist: IPersistFile = link.cast().map_err(to_err)?;
        persist.Save(PCWSTR(lnk_w.as_ptr()), true).map_err(|e| {
            // This is a direct write, so it cannot be elevated. Access denied goes to a dedicated
            // wording (#2343). What was not mapped, for example for a network location, keeps the
            // conventional wording.
            let mapped = crate::infrastructure::local_filesystem::write_denied::admin_required_or(
                AppError::Io(e.clone().into()),
                lnk_path,
            );
            if matches!(mapped, AppError::WriteAccessDenied(_)) {
                mapped
            } else {
                to_err(e)
            }
        })?;
    }
    Ok(())
}

/// The timeout (milliseconds) passed to `IShellLinkW::Resolve`.
///
/// `SLR_NO_UI` interprets the upper 16 bits as the timeout, and 0 gives the default of 3000ms.
/// Resolution runs in a background job, so the UI does not stop, but there is nothing to gain by
/// waiting on a target that does not respond, so it is cut short.
const RESOLVE_TIMEOUT_MS: u32 = 1000;

/// The buffer length for `GetPath`. The target a `.lnk` holds is effectively limited to
/// `MAX_PATH`, but a wider buffer is taken to prepare for long UNC paths (`GetPath` does not write
/// beyond `cch`).
const PATH_BUF_LEN: usize = 1024;

/// The [`ShortcutResolver`] implementation for link files. `.lnk` is dispatched to `IShellLinkW`
/// (#1054), and `.url` to reading INI text (#1055).
///
/// It includes confirming the real entity of the target (`std::fs::metadata`) and reading the
/// link file, so it can block for a long time on a network share that does not respond. Call it
/// from a background job, not the UI thread.
pub struct NativeShortcutResolver;

impl ShortcutResolver for NativeShortcutResolver {
    fn resolve(&self, link_path: &Path) -> ShortcutTarget {
        let is_url = link_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("url"));
        if is_url {
            crate::infrastructure::internet_shortcut::resolve_internet_shortcut(link_path)
        } else {
            resolve_shortcut(link_path)
        }
    }

    fn resolve_remote(
        &self,
        fs: &dyn FileSystem,
        link_path: &Path,
        kind: LinkKind,
    ) -> ShortcutTarget {
        let Some(bytes) = read_link_bytes(fs, link_path) else {
            return ShortcutTarget::Unresolved;
        };
        // The name is built only from fixed values derived from `LinkKind` (the display name is
        // not used).
        let (_guard, temp_path) = match spill_to_temp(&bytes, "link", kind.extension()) {
            Ok(spilled) => spilled,
            Err(error) => {
                log::debug!("failed to spill remote link file to temp: {error}");
                return ShortcutTarget::Unresolved;
            }
        };
        match kind {
            // For a remote link, a general web URL is also brought back as the result (the `.url`
            // itself cannot be handed to the shell, so falling to `Unresolved` would open the
            // `.url` item itself rather than the link target).
            LinkKind::Internet => {
                crate::infrastructure::internet_shortcut::resolve_remote_internet_shortcut(
                    &temp_path,
                )
            }
            // Even if the target is a file, the temporary copy of the `.lnk` cannot be executed
            // (`ShellExecuteW` returns asynchronously, so it races with the temporary directory
            // that disappears right after). Return the resolved path and have the caller execute
            // it directly.
            LinkKind::Shell => resolve_lnk(&temp_path, FileTargetMode::ExecuteTarget),
        }
    }
}

/// The maximum number of bytes handled when a remote real entity is written to a temporary file.
///
/// A real `.lnk` is a few KB and a `.url` a few hundred bytes. The limit exists so that, when a
/// huge file that merely has the `.lnk` extension is handed over, it is neither pulled whole from
/// the cloud nor extracted whole from an archive.
const MAX_REMOTE_LINK_BYTES: u64 = 1024 * 1024;

/// Reads the real entity of a link file up to [`MAX_REMOTE_LINK_BYTES`]. If it cannot be read or
/// exceeds the limit, `None` (i.e. the caller falls to the conventional route as `Unresolved`).
///
/// The limit takes effect in two stages.
///
/// 1. **A pre-check by the size from `get_item()`** (the fast route that avoids going to read).
///    If it is rejected here, neither a download request to the cloud nor the extraction of an
///    archive happens.
/// 2. **A cap on the amount read by [`FileSystem::open_read_bounded`]**. The declared size cannot
///    be trusted (zip reads to the end without looking at the declaration in the header, the ISIZE
///    of `.gz` is a remainder modulo 2^32, and the listed size of a single-file compressed
///    `.bz2` / `.xz` / `.zst` / `.lz4` is `0`), so a declaration that is nonzero but smaller than
///    the actual size slips through the earlier stage. On some FSs `open_read()` + `take()` is too
///    late (an archive extracts the whole entry before returning a `Cursor`), so the limit is
///    passed to the FS-side entry point (#1091).
///
/// **A size of `0` is not rejected.** `FileItem::size` has no value for "unknown" and `0` is
/// substituted (for a single-file compressed `.bz2` / `.xz` / `.zst` / `.lz4`,
/// [`GzArchiveProvider`](crate::infrastructure::gz_provider) and the like list `size = 0`), but
/// the extracted amount can be held down by 2., so it is safe to go and read, and a link file
/// directly in such an archive can also be resolved.
///
/// When `get_item()` fails (not signed in, no such item, an API error), `None` without going to
/// read.
fn read_link_bytes(fs: &dyn FileSystem, link_path: &Path) -> Option<Vec<u8>> {
    match fs.get_item(link_path) {
        Ok(item) if item.size > MAX_REMOTE_LINK_BYTES => {
            log::debug!(
                "remote link file {} is {} bytes, over the {MAX_REMOTE_LINK_BYTES} byte cap; falling back",
                link_path.display(),
                item.size
            );
            return None;
        }
        Ok(_) => {}
        Err(error) => {
            log::debug!(
                "failed to stat remote link file {}: {error}",
                link_path.display()
            );
            return None;
        }
    }
    // Read up to the limit + 1 byte, and if that much could be read, judge it as exceeding.
    // The token is `None` because `ShortcutResolver::resolve_remote` has no slot for it (#2108).
    let mut reader = match fs.open_read_bounded(link_path, MAX_REMOTE_LINK_BYTES + 1, None) {
        Ok(reader) => reader,
        Err(error) => {
            log::debug!(
                "failed to read remote link file {}: {error}",
                link_path.display()
            );
            return None;
        }
    };
    let mut buf = Vec::new();
    if let Err(error) = reader.read_to_end(&mut buf) {
        log::debug!(
            "failed to read remote link file {}: {error}",
            link_path.display()
        );
        return None;
    }
    if buf.len() as u64 > MAX_REMOTE_LINK_BYTES {
        log::debug!(
            "remote link file {} exceeds {MAX_REMOTE_LINK_BYTES} bytes; falling back",
            link_path.display()
        );
        return None;
    }
    Some(buf)
}

/// Resolves the target of the `.lnk` that `lnk_path` points at (#1054).
///
/// `Resolve` **requires `SLR_NO_UI`**. Without it, when the target cannot be found the shell's
/// repair dialog appears and the UI thread freezes waiting for an operation. `SLR_NOUPDATE` is to
/// avoid updating the `.lnk` by writing the tracking information back.
///
/// `GetPath` returns an empty string with S_FALSE (= treated as success) for a `.lnk` that points
/// at a namespace item, so the decision is made by the contents of the buffer, not the HRESULT.
///
/// The decision between directory / file / broken link is made by **the real entity of the
/// target, not the return value of `Resolve`**. The job of `Resolve` is to update the target by
/// tracking, and even when it fails `GetPath` returns the saved path. Cutting by the return value
/// would treat a `.lnk` whose real entity exists, where only the tracking did not work, as a
/// broken link and make it unopenable.
pub fn resolve_shortcut(lnk_path: &Path) -> ShortcutTarget {
    resolve_lnk(lnk_path, FileTargetMode::ExecuteLink)
}

/// "How to execute" a file target. It is decided by **where the `.lnk` is located** (#1062).
enum FileTargetMode {
    /// Execute the `.lnk` itself with the shell (arguments, working directory and show state
    /// take effect). For a `.lnk` on a local physical path whose path can be handed to the shell.
    ExecuteLink,
    /// Execute the resolved target path directly. A `.lnk` on a remote FS cannot be handed to
    /// the shell, so this is used (arguments and working directory are lost).
    ExecuteTarget,
}

/// Reads the target of a `.lnk` and decides the destination by the kind of the real entity.
fn resolve_lnk(lnk_path: &Path, file_mode: FileTargetMode) -> ShortcutTarget {
    let Some(target) = read_link_target(lnk_path) else {
        return ShortcutTarget::Unresolved;
    };
    match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => ShortcutTarget::Directory(target),
        Ok(_) => match file_mode {
            FileTargetMode::ExecuteLink => ShortcutTarget::File,
            FileTargetMode::ExecuteTarget => ShortcutTarget::LocalFile(target),
        },
        Err(_) => ShortcutTarget::Broken(target.display().to_string()),
    }
}

/// Reads the target path that a `.lnk` points at. `None` when it cannot be read as a `.lnk` and
/// when it has no path.
///
/// It **does not decide the kind** of the target (that is the job of [`resolve_lnk`]). The "recent
/// files" of the Home screen (#681) want only the targets of the `.lnk`s lined up in the shell's
/// Recent folder, so they use this directly.
///
/// Call it with COM initialized and from **a thread other than the UI thread**. On a share whose
/// target does not respond, `Resolve` waits up to [`RESOLVE_TIMEOUT_MS`].
pub(crate) fn read_link_target(lnk_path: &Path) -> Option<PathBuf> {
    let lnk_w = wide(lnk_path.as_os_str());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        // Open read-only. A file that is not a `.lnk` fails here.
        persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).ok()?;

        // If the target has moved, track and update it. Even on failure the saved path can be
        // read, so ignore it.
        let flags = (SLR_NO_UI.0 | SLR_NOUPDATE.0) as u32 | (RESOLVE_TIMEOUT_MS << 16);
        let _ = link.Resolve(HWND::default(), flags);

        let mut buf = vec![0u16; PATH_BUF_LEN];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_UNCPRIORITY.0 as u32)
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            // A `.lnk` that points at a namespace item ("Control Panel", etc.). It has no path, so
            // it cannot be judged.
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Arc;

    #[test]
    fn creates_lnk_file_pointing_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        let _com = ComScope::new();
        let r = create_shortcut(&target, &lnk);
        assert!(r.is_ok(), "create_shortcut failed: {r:?}");
        assert!(lnk.exists(), ".lnk was not created");
    }

    /// A create → resolve round trip. A file target is `File` (= the `.lnk` itself is executed
    /// rather than the resolved path, so no path is returned).
    #[test]
    fn resolves_shortcut_to_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        assert_eq!(resolve_shortcut(&lnk), ShortcutTarget::File);
    }

    /// A directory target is returned with the resolved path (it becomes the destination of an
    /// in-pane navigation).
    #[test]
    fn resolves_shortcut_to_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let lnk = dir.path().join("sub - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        match resolve_shortcut(&lnk) {
            ShortcutTarget::Directory(resolved) => {
                // The shell may normalize case, so compare using the normalized paths.
                assert_eq!(
                    resolved.canonicalize().unwrap(),
                    target.canonicalize().unwrap()
                );
            }
            other => panic!("should resolve as a directory target: {other:?}"),
        }
    }

    /// A `.lnk` whose target was removed is `Broken`. It is distinguished from `Unresolved` (=
    /// fall back to the conventional route) so that the caller can notify without handing it to
    /// the shell.
    #[test]
    fn resolves_broken_shortcut_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("gone.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("gone.txt - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        std::fs::remove_file(&target).unwrap();
        match resolve_shortcut(&lnk) {
            ShortcutTarget::Broken(shown) => {
                assert!(
                    shown.contains("gone.txt"),
                    "should contain the target path shown in the notification: {shown}"
                );
            }
            other => panic!("should resolve as a broken link: {other:?}"),
        }
    }

    /// The resolver dispatches `.lnk` and `.url` by extension (#1055). Handing a `.url` to
    /// `IShellLinkW` always fails at `Load`, and a cloud `.url` could never be opened.
    #[test]
    fn dispatches_url_files_to_internet_shortcut_reader() {
        let dir = tempfile::tempdir().unwrap();
        let url_file = dir.path().join("team.url");
        std::fs::write(
            &url_file,
            "[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n",
        )
        .unwrap();

        let _com = ComScope::new();
        assert!(
            matches!(
                NativeShortcutResolver.resolve(&url_file),
                ShortcutTarget::Location(_)
            ),
            "`.url` should be dispatched to the INI reader"
        );
    }

    /// Builds a mock that serves a link file on a remote FS with the given contents (#1062).
    ///
    /// The path is made a cloud-like URL form (a form that cannot be handed to
    /// `IPersistFile::Load`).
    fn remote_fs_serving(path: &str, bytes: Vec<u8>) -> Arc<MockFileSystem> {
        let fs = Arc::new(MockFileSystem::new(vec![path]));
        fs.set_read_data(PathBuf::from(path), bytes);
        fs
    }

    /// An FS that always returns `0` (= the substitute value for "unknown") as the size from
    /// `get_item()`. The contents are served by the inner `MockFileSystem`. It imitates the
    /// listing of a single-file compressed archive (`.bz2` / `.xz` / `.zst` / `.lz4`) (#1091).
    struct ZeroSizedFs(Arc<MockFileSystem>);

    impl FileSystem for ZeroSizedFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.0.list_directory(path, sink, cancel)
        }

        fn exists(&self, path: &Path) -> bool {
            self.0.exists(path)
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.0.list_drives()
        }

        fn get_item(&self, path: &Path) -> Result<crate::domain::FileItem, AppError> {
            let mut item = self.0.get_item(path)?;
            item.size = 0;
            Ok(item)
        }

        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(path)
        }

        fn open_read_bounded(
            &self,
            path: &Path,
            limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read_bounded(path, limit, cancel)
        }
    }

    /// If a `.lnk` on the cloud points at a folder, it is resolved via a temporary file and
    /// `Directory` is returned (#1062). A route that hands the path directly to
    /// `IPersistFile::Load` cannot resolve it.
    #[test]
    fn resolves_remote_shortcut_to_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let lnk = dir.path().join("sub - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/sub.lnk";
        let fs = remote_fs_serving(remote, std::fs::read(&lnk).unwrap());

        match NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell)
        {
            ShortcutTarget::Directory(resolved) => assert_eq!(
                resolved.canonicalize().unwrap(),
                target.canonicalize().unwrap()
            ),
            other => panic!("should resolve as a directory target: {other:?}"),
        }
    }

    /// The file target of a remote `.lnk` is returned **with a path** (#1062).
    ///
    /// Returning `File` (= execute the `.lnk` itself) would try to execute an `https://…` that
    /// cannot be handed to the shell, and nothing would happen.
    #[test]
    fn resolves_remote_shortcut_to_local_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/target.lnk";
        let fs = remote_fs_serving(remote, std::fs::read(&lnk).unwrap());

        match NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell)
        {
            ShortcutTarget::LocalFile(resolved) => assert_eq!(
                resolved.canonicalize().unwrap(),
                target.canonicalize().unwrap()
            ),
            other => panic!("should return with the target path: {other:?}"),
        }
    }

    /// A `.lnk` on the cloud often points at a local path specific to the machine that created
    /// it, so a broken link is the normal state (a caution of #1062). It is made a `Broken` with
    /// the target path and announced by a toast.
    #[test]
    fn resolves_remote_shortcut_with_missing_target_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("gone.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("gone.txt - shortcut.lnk");

        let _com = ComScope::new();
        create_shortcut(&target, &lnk).expect("create_shortcut failed");
        let bytes = std::fs::read(&lnk).unwrap();
        std::fs::remove_file(&target).unwrap();
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/gone.lnk";
        let fs = remote_fs_serving(remote, bytes);

        match NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell)
        {
            ShortcutTarget::Broken(shown) => assert!(
                shown.contains("gone.txt"),
                "should contain the target path shown in the notification: {shown}"
            ),
            other => panic!("should resolve as a broken link: {other:?}"),
        }
    }

    /// A remote `.url` is also read by the same route (a temporary file) (#1062). Since it is read
    /// differently from a `.lnk`, this confirms that it is dispatched by `LinkKind`.
    #[test]
    fn resolves_remote_internet_shortcut() {
        let _com = ComScope::new();
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/team.url";
        let fs = remote_fs_serving(
            remote,
            b"[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n".to_vec(),
        );

        assert!(
            matches!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Internet
                ),
                ShortcutTarget::Location(_)
            ),
            "`.url` should be dispatched to the INI reader"
        );
    }

    /// A file over the limit falls to `Unresolved` (= the conventional route) (#1062).
    ///
    /// When it can be rejected by the declared size, give up **before calling `open_read*()`**
    /// (the fast route that triggers neither a download request to the cloud nor the extraction of
    /// an archive).
    #[test]
    fn falls_back_without_opening_oversized_link_file() {
        let _com = ComScope::new();
        let remote = "archive://links.zip/huge.lnk";
        let fs = remote_fs_serving(remote, vec![0u8; (MAX_REMOTE_LINK_BYTES + 1) as usize]);

        assert_eq!(
            NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell),
            ShortcutTarget::Unresolved,
            "exceeding the limit should fall to the conventional route"
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
                    | crate::tests::mocks::file_system_mock::CallLog::OpenReadBounded(_, _)
            )),
            "exceeding the limit should give up before going to read: {:?}",
            fs.get_calls()
        );
    }

    /// When reading, **pass the limit to `open_read_bounded()`** (#1091).
    ///
    /// The declared size cannot be trusted (zip reads to the end without looking at the header,
    /// and the ISIZE of `.gz` is a remainder modulo 2^32). Even if `take()` is applied on the
    /// reading side after `open_read()`, it is too late, because an archive extracts the whole
    /// entry before returning a `Cursor`.
    #[test]
    fn reads_link_file_through_bounded_entry_point() {
        let _com = ComScope::new();
        let remote = "archive://links.zip/team.url";
        let fs = remote_fs_serving(
            remote,
            b"[InternetShortcut]\r\nURL=https://example.com/\r\n".to_vec(),
        );

        let _ = NativeShortcutResolver.resolve_remote(
            fs.as_ref(),
            Path::new(remote),
            LinkKind::Internet,
        );

        assert!(
            fs.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::OpenReadBounded(
                    _,
                    limit
                ) if *limit == MAX_REMOTE_LINK_BYTES + 1
            )),
            "should pass the limit + 1 to the FS-side entry point: {:?}",
            fs.get_calls()
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
            )),
            "must not use open_read() without a limit: {:?}",
            fs.get_calls()
        );
    }

    /// **It goes to read even with size 0 (= the substitute value for "unknown")** (#1091).
    ///
    /// For a single-file compressed `.bz2` / `.xz` / `.zst` / `.lz4`, `GzArchiveProvider` and the
    /// like list `size = 0`. The limit is enforced by `open_read_bounded()` on the extracted amount
    /// itself, so there is no need to give up because of 0, and a link file directly in such an
    /// archive can also be resolved.
    #[test]
    fn resolves_link_file_when_size_is_unknown_zero() {
        let _com = ComScope::new();
        let remote = "archive://single.bz2/team.url";
        let fs = Arc::new(MockFileSystem::new(vec![remote]));
        // The size from `get_item()` stays 0 (even if read_data is replaced later, size derives
        // from read_data, so here, instead of imitating a 0-size FS while putting in the
        // contents, wrap it in ZeroSizedFs).
        fs.set_read_data(
            PathBuf::from(remote),
            b"[InternetShortcut]\r\nURL=https://example.com/\r\n".to_vec(),
        );
        let fs = Arc::new(ZeroSizedFs(fs));

        assert!(
            matches!(
                NativeShortcutResolver.resolve_remote(
                    fs.as_ref(),
                    Path::new(remote),
                    LinkKind::Internet
                ),
                ShortcutTarget::WebUrl(_)
            ),
            "should resolve even with an unknown size (0)"
        );
    }

    /// It does not go to read either when the size cannot be fetched (not signed in, no such
    /// item, an API error) (#1062).
    #[test]
    fn falls_back_without_opening_when_size_is_unknown() {
        let _com = ComScope::new();
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/x.lnk";
        let fs = Arc::new(MockFileSystem::new(vec![remote]));
        fs.set_should_fail(true);

        assert_eq!(
            NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell),
            ShortcutTarget::Unresolved
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                crate::tests::mocks::file_system_mock::CallLog::OpenRead(_)
            )),
            "should not go to read if the size cannot be confirmed: {:?}",
            fs.get_calls()
        );
    }

    /// If a remote `.url` points at a general web URL, that URL is brought back (#1062).
    ///
    /// Falling to `Unresolved` makes the conventional route open the `.url` item itself (its
    /// `browser_url()` for the cloud, "no place to open it" for an archive), and the link target
    /// cannot be reached.
    #[test]
    fn resolves_remote_internet_shortcut_to_web_url() {
        let _com = ComScope::new();
        let remote = "archive://links.zip/site.url";
        let fs = remote_fs_serving(
            remote,
            b"[InternetShortcut]\r\nURL=https://example.com/docs\r\n".to_vec(),
        );

        assert_eq!(
            NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Internet
            ),
            ShortcutTarget::WebUrl("https://example.com/docs".to_string())
        );
    }

    /// A scheme that is not a web link is not brought back (to the conventional route). Handing
    /// the parsed result from here to `ShellExecuteW` is limited to `http` / `https`.
    #[test]
    fn falls_back_for_non_web_scheme_in_remote_internet_shortcut() {
        let _com = ComScope::new();
        let remote = "archive://links.zip/evil.url";
        let fs = remote_fs_serving(
            remote,
            b"[InternetShortcut]\r\nURL=file:///C:/Windows/System32\r\n".to_vec(),
        );

        assert_eq!(
            NativeShortcutResolver.resolve_remote(
                fs.as_ref(),
                Path::new(remote),
                LinkKind::Internet
            ),
            ShortcutTarget::Unresolved
        );
    }

    /// Even when the read itself fails (not signed in, an API error), it ends as `Unresolved`
    /// rather than leaving nothing happening.
    #[test]
    fn falls_back_when_remote_link_file_cannot_be_read() {
        let _com = ComScope::new();
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/x.lnk";
        let fs = Arc::new(MockFileSystem::new(vec![remote]));
        fs.set_should_fail(true);

        assert_eq!(
            NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell),
            ShortcutTarget::Unresolved
        );
    }

    /// Contents that cannot be read as a `.lnk` (a file of another format) are `Unresolved` (= the
    /// conventional route = the browser).
    #[test]
    fn falls_back_when_remote_bytes_are_not_a_shortcut() {
        let _com = ComScope::new();
        let remote = "https://contoso.sharepoint.com/sites/T/Docs/fake.lnk";
        let fs = remote_fs_serving(remote, b"not a shortcut".to_vec());

        assert_eq!(
            NativeShortcutResolver.resolve_remote(fs.as_ref(), Path::new(remote), LinkKind::Shell),
            ShortcutTarget::Unresolved
        );
    }

    /// A file that is not a `.lnk` or a path that does not exist is `Unresolved` (= fall back to
    /// the conventional route).
    #[test]
    fn resolves_non_shortcut_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let not_lnk = dir.path().join("plain.txt");
        std::fs::write(&not_lnk, b"not a shortcut").unwrap();

        let _com = ComScope::new();
        assert_eq!(resolve_shortcut(&not_lnk), ShortcutTarget::Unresolved);
        assert_eq!(
            resolve_shortcut(&dir.path().join("missing.lnk")),
            ShortcutTarget::Unresolved
        );
    }
}
