//! A stand-in file system for a location that could not be resolved yet (#1802).
//!
//! Every tab holds a `current_fs: Arc<dyn FileSystem>`, so **it cannot express a state in which it
//! holds nothing**. A cloud / connection tab that was open at the last exit may be restored before
//! login / connection, and scheme resolution fails there.
//!
//! It used to fill that slot with `local_fs`. That is the last resort so as not to crash, but it
//! is **not the right answer** — the tab ends up in the state of "having a Dropbox URL as its
//! current location while holding the local file system", and
//!
//! - the tab name becomes the local file system's `Path::file_name()`, i.e. the spelling of the
//!   boundary path (`%E6%97%A5%E6%9C%AC%E8%AA%9E`). The address bar and breadcrumbs show `日本語`,
//!   so two spellings of one location are visible at the same time.
//! - listing and transfer fail with "The filename is invalid" on a Win32 forbidden character (`:`),
//!   because the local file system takes the URL as a local path. It is a **message that mentions
//!   neither that the user is not logged in nor that the input was a URL**, and it does not lead to
//!   the user's next move (login / connection).
//!
//! This file system instead holds **the reason for the failure itself**. It does not answer the
//! display name (it sends it down the single route of `VirtualPath::file_name()`, #1791), and every
//! operation stops with [`AppError::Unresolved`] — the content of the wrapper is the
//! scheme-specific reason (not logged in / not connected), so the wording the user sees is **the
//! same as when the same location is typed directly into the address bar**.
//!
//! The write capabilities (`as_writable` / `as_compressible` …) stay at the default `None`. There
//! is no reason that anything could be written to a location that has not been resolved.

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ListingSink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A read-only stand-in that waits holding a location whose scheme resolution failed, together
/// with the reason.
pub struct UnresolvedFileSystem {
    /// The reason the resolution failed. It is an `Arc` because `AppError` has `Io(io::Error)` and
    /// so cannot be `Clone`d — it has to be returned with ownership on every operation.
    cause: Arc<AppError>,
}

impl UnresolvedFileSystem {
    pub fn new(cause: AppError) -> Self {
        Self {
            cause: Arc::new(cause),
        }
    }

    /// Returns the reason it holds, wrapped in [`AppError::Unresolved`].
    fn error(&self) -> AppError {
        AppError::Unresolved(self.cause.clone())
    }
}

impl FileSystem for UnresolvedFileSystem {
    fn list_directory(
        &self,
        _path: &Path,
        _sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        Err(self.error())
    }

    /// It cannot say "exists". The point is that it is **not saying "does not exist" either**: the
    /// false of `exists` is used only by callers that ask "is it free", such as unique-name
    /// resolution. A caller that takes an irreversible action on the grounds of "does not exist"
    /// uses [`try_exists`](Self::try_exists), which answers with `Err` together with the reason.
    /// The vanished-folder check for the displayed folder (`fs_path_presence`, #2164) also looks at
    /// [`try_exists`](Self::try_exists) and sorts that `Err` with [`presence_from_app_error`] — the
    /// reason of this file system (not logged in etc.) falls to "cannot be determined" = the
    /// exists side.
    ///
    /// [`presence_from_app_error`]: crate::presentation::utils::presence_from_app_error
    fn exists(&self, _path: &Path) -> bool {
        false
    }

    /// It does not know, so `Err` together with the reason (#2163). The default
    /// `Ok(self.exists(path))` is `Ok(false)` = "definitely does not exist", which violates the
    /// `try_exists` contract (#2127). The current consumers — tag cleanup does not receive the
    /// stand-in through the resolver, and the Undo discard leaves earlier at the gate of
    /// `as_shell_actionable` — are not reached, but once a consumer that calls `try_exists` from a
    /// tab's `current_fs` is added, the tab of a cloud that is not logged in would become grounds
    /// for permanent deletion, so it is closed off beforehand. Consumers fall `Err` to "unknown"
    /// regardless of the reason (`matches!(…, Ok(false))` / `?`), so even if the reason it holds is
    /// `PathNotFound` (the archive file itself was missing at launch, etc.) it does not become
    /// "definitely does not exist" — the reason captured at resolution time did not measure the
    /// existence now.
    fn try_exists(&self, _path: &Path) -> Result<bool, AppError> {
        Err(self.error())
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Err(self.error())
    }

    fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
        Err(self.error())
    }

    /// **It does not answer the display name.** If the spelling of the boundary path were returned
    /// here, the same symptom as when the slot was filled with the local file system (only the tab
    /// shows `%E6%…`) would come back. It returns `None` and sends the caller to the next source of
    /// `Navigator::get_display_name`, i.e. `VirtualPath::file_name()` (#1791).
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    fn unresolved_cause(&self) -> Option<Arc<AppError>> {
        Some(self.cause.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;

    struct Discard;
    impl ListingSink for Discard {
        fn push_batch(&mut self, _items: Vec<FileItem>) {}
    }

    fn dropbox_not_logged_in() -> UnresolvedFileSystem {
        UnresolvedFileSystem::new(AppError::DropboxError(
            "Dropbox is not configured or not logged in"
                .to_string()
                .into(),
        ))
    }

    /// **Every entry point stops with the same reason.** If even one returned a different answer,
    /// that one alone would become an error that does not mention "not logged in" (or a silent
    /// success).
    #[test]
    fn every_operation_reports_the_reason_it_could_not_be_resolved() {
        let fs = dropbox_not_logged_in();
        let path = Path::new("https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E");

        let errors = [
            fs.list_directory(path, &mut Discard, None).unwrap_err(),
            fs.list_drives().unwrap_err(),
            fs.get_item(path).unwrap_err(),
            fs.try_exists(path).unwrap_err(),
        ];
        for err in errors {
            assert!(
                matches!(err, AppError::Unresolved(_)),
                "the type does not show that it did not go through resolution: {err:?}"
            );
            assert!(
                matches!(err.root_cause(), AppError::DropboxError(_)),
                "the reason has become a different one: {:?}",
                err.root_cause()
            );
        }
    }

    /// It does not answer the display name. If the spelling of the boundary path were returned
    /// here, the same symptom as when the slot was filled with the local file system (only the tab
    /// shows `%E6%…`) would come back (#1791 / #1802).
    #[test]
    fn it_does_not_answer_the_display_name() {
        let fs = dropbox_not_logged_in();
        assert_eq!(
            fs.get_display_name(Path::new(
                "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E"
            )),
            None
        );
    }

    /// That it is unresolved can be told from the file system itself (the re-resolution decision
    /// takes this as its only grounds).
    #[test]
    fn it_declares_itself_unresolved() {
        assert!(dropbox_not_logged_in().unresolved_cause().is_some());
        assert!(!dropbox_not_logged_in().exists(Path::new("anything")));
    }

    /// `try_exists` does not answer "definitely does not exist" (`Ok(false)`) (#2163). If the
    /// default `try_exists` wrapped the false of `exists` in `Ok`, the consumers of tag cleanup and
    /// the Undo discard (`matches!(…, Ok(false))`) would count the stand-in as "no real entity".
    /// **The same holds when the reason it holds is `PathNotFound`** — a tab whose archive file was
    /// missing at launch keeps holding the reason from resolution time even after the archive
    /// comes back, so that must not be taken as the answer to existence now. It stays `Err` even
    /// when passed through [`exists_from_lookup`] (if the wrapper were stripped and folded into
    /// `Ok(false)`, this guarantee would be lost one step beyond the consumer). The `Err` on the
    /// not-logged-in (`DropboxError`) side and the type of the wrapper are pinned by
    /// [`every_operation_reports_the_reason_it_could_not_be_resolved`].
    #[test]
    fn try_exists_does_not_claim_the_path_is_confirmed_missing() {
        use crate::domain::file_system::exists_from_lookup;

        let fs = UnresolvedFileSystem::new(AppError::PathNotFound(
            "Archive file not found: C:\\gone.zip".to_string(),
        ));
        let path = Path::new("archive:///C:/gone.zip!/dir");

        let result = fs.try_exists(path);
        assert!(
            matches!(result, Err(AppError::Unresolved(_))),
            "the type does not show that it did not go through resolution: {result:?}"
        );

        let folded = exists_from_lookup(fs.try_exists(path));
        assert!(
            matches!(folded, Err(AppError::Unresolved(_))),
            "the PathNotFound from resolution time was folded into a present \"definitely missing\": {folded:?}"
        );
    }
}
