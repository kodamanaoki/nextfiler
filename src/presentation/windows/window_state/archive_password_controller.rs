//! The route by which the user explicitly stores the password of an archive (#2177).
//! (Why it is needed: a `-p` rar passes listing, but it does not reach the merge point of the two
//!  routes of #1397 = the extraction job / opening archive://. Providers follow the convention of
//!  not asking, so one entry point that the user starts is added here. It also works as an entry
//!  point for reading a preview of zip / 7z archives that encrypt only their contents without
//!  extracting them. The key is stored with `ArchivePassword::set`, the same single place as the
//!  merge point.)
//! Unlike the encoding (#1502), the target is not folded to the root (#1972. A key differs from
//! one archive to the next).

use super::WindowState;
use crate::domain::FileItem;
use crate::domain::archive_identity::ArchiveIdentity;
use crate::domain::archive_provider::ArchiveProvider;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub struct ArchivePasswordController;

/// Why the command cannot run (the toast).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PasswordBlocked {
    /// The target archive is not determined (no archive is selected and the current location is
    /// not inside an archive).
    NoTarget,
    /// The target is determined, but its format does not accept a key (tar / lzh, etc.;
    /// `ArchiveProvider::accepts_password`).
    Unsupported,
    /// The current location is inside an archive, but the name of that archive (the internal path
    /// inside a nesting) cannot be expressed with ordinary components only, so it cannot have an
    /// identity ([`identity_of`](crate::application::archive_password::identity_of) returns
    /// `None`; #1972 "what cannot be expressed cannot be held").
    NotKeyable,
}

impl ArchivePasswordController {
    /// Decides the target archive (takes the current location, the selection and the providers
    /// from `WindowState` and passes them to [`target_of`](Self::target_of)).
    pub(crate) fn resolve_target(state: &WindowState) -> Result<ArchiveIdentity, PasswordBlocked> {
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let archive = Self::target_of(
            pane.get_current_path(),
            &pane.get_selected_file_items(),
            &state.services.archive_providers,
        )?;
        if !Self::accepts_password(&archive, &state.services.archive_providers) {
            return Err(PasswordBlocked::Unsupported);
        }
        Ok(archive)
    }

    /// A pure function that picks the identity of the target archive from the current location and
    /// the selection.
    ///
    /// - Inside an archive ([`VirtualPath::Archive`]) → the identity of that archive itself
    ///   (`archive_path`) ([`identity_of`](crate::application::archive_password::identity_of); the
    ///   innermost archive. If it is `None`, `NotKeyable` (an archive that cannot hold a key). The
    ///   selection is not looked at in this case — the items inside an archive hold
    ///   archive-internal relative paths, which cannot point at a physical archive.
    /// - A physical folder ([`VirtualPath::Physical`]) → the one item, only when exactly one is
    ///   selected, it is a file, and the `supports` of some provider is true.
    /// - Anything else (cloud, search results, multiple selection, no target) → `NoTarget`.
    pub(crate) fn target_of(
        current: &VirtualPath,
        selected: &[FileItem],
        providers: &[Arc<dyn ArchiveProvider>],
    ) -> Result<ArchiveIdentity, PasswordBlocked> {
        match current {
            VirtualPath::Archive { archive_path, .. } => {
                crate::application::archive_password::identity_of(archive_path)
                    .ok_or(PasswordBlocked::NotKeyable)
            }
            VirtualPath::Physical(_) => match selected {
                [only] if !only.is_dir() && providers.iter().any(|p| p.supports(&only.path)) => {
                    Ok(ArchiveIdentity::physical(only.path.clone()))
                }
                _ => Err(PasswordBlocked::NoTarget),
            },
            _ => Err(PasswordBlocked::NoTarget),
        }
    }

    /// Whether the provider that handles the archive of `identity` accepts a key. The provider is
    /// looked up with `provider.supports(&identity.display_path())` (decided by the extension of
    /// the innermost archive's name).
    ///
    /// **Do not copy the extensions here** (`accepts_password` is the only decision).
    fn accepts_password(
        identity: &ArchiveIdentity,
        providers: &[Arc<dyn ArchiveProvider>],
    ) -> bool {
        providers
            .iter()
            .find(|provider| provider.supports(&identity.display_path()))
            .is_some_and(|provider| provider.accepts_password())
    }

    /// Asks for a key with the explicit command and stores it (the delivery target of
    /// `ModalDialogKind::ArchivePasswordEntry`).
    ///
    /// The borrow has 3 segments (the same shape as
    /// [`DirectoryListingController::open_archive_password`], #1942):
    /// 1. **Before opening** — mark the ledger and take the dialog service **by value**.
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take it, store the key and clean up.
    ///
    /// # Stored before it is known whether the key works
    ///
    /// The same discipline as the prompt that comes from a listing failure. The only way to try a
    /// key is "reading once more", so it is stored here without checking. If it is wrong, for a
    /// listing the next failure comes back as `ArchivePasswordIncorrect` and the key is dropped
    /// just before asking again (#1961), and for a preview "The stored password for … is
    /// incorrect" (`MetaReason::ArchivePasswordIncorrect`) is shown, and this command can
    /// overwrite it. **Content-only encryption of RAR4 has no verification value**, so a wrong key
    /// looks like `ArchiveError` (a generic failure) (#2151) — it can be overwritten in that case
    /// too.
    ///
    /// # What is redrawn after storing
    ///
    /// The list is not redrawn — an archive that encrypts only its contents has plaintext
    /// headers, and the names do not change with or without a key (the opposite of the encoding
    /// #1502, which sweeps to the archive root). What changes is the **preview**, and since the
    /// entry point that redraws the same target is rejected by the identity check
    /// (`preview_shown`) of [`PreviewController::update_for_selection`], the check is dropped
    /// before calling it. **When there is nothing to redraw** — the tab is not inside the target
    /// archive (an archive was selected in a physical folder and its key was stored) or the
    /// preview is collapsed — nothing on the screen changes, so the fact that the key was stored
    /// is answered with a toast. Ending silently would leave it unclear whether it went in, and
    /// the same operation would be repeated.
    ///
    /// # If a listing of the same archive is running
    ///
    /// A failure of the same archive that arrives while the dialog is open is queued as a
    /// follower by the ledger (`ArchivePromptState`), and after the settlement
    /// [`DirectoryListingController::settle_explicit_prompt`] handles it as the answer says. A
    /// listing that was running at the moment of settlement is noted as settled and is not asked
    /// about again even if its failure arrives late (#1961. The rule "do not ask while a
    /// remembered key exists" is applied to the explicit command as well). **A cancel is also a
    /// settlement**, and is handed over as `Declined` — a failure that arrives late is only
    /// displayed, without asking again. The explicit command did not decline after seeing "is
    /// password protected", but a prompt for the same archive appearing right after closing is the
    /// same experience as being asked again right after answering that the key is not wanted, so
    /// they are aligned.
    ///
    /// [`DirectoryListingController::open_archive_password`]:
    ///     super::DirectoryListingController::open_archive_password
    /// [`PreviewController::update_for_selection`]:
    ///     super::PreviewController::update_for_selection
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub(crate) unsafe fn open_entry(window: HWND, archive: ArchiveIdentity) {
        use super::{DirectoryListingController, PreviewController, popup_host};
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt;

        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        DirectoryListingController::begin_explicit_prompt(state, &archive);
        let archive_name = archive.display_name();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. During the modal: zero borrows of `WindowState` ---
        // Passing null for h_font makes the dialog side create the default font (Body 14px).
        let password = dialog_service.show_archive_password_dialog(
            window,
            &archive_name,
            ArchivePasswordPrompt::Explicit,
            windows::Win32::Graphics::Gdi::HFONT(std::ptr::null_mut()),
        );

        // --- 3. After closing: re-take it, then do the rest ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(password) = password else {
            DirectoryListingController::settle_explicit_prompt(state, window, &archive, false);
            return;
        };
        state
            .services
            .archive_password
            .set(&archive, Some(password));
        DirectoryListingController::settle_explicit_prompt(state, window, &archive, true);

        let pane_index = state.ui.pane_manager.active_pane_index();
        let redraws_preview = Self::is_inside(
            state.ui.pane_manager.panes[pane_index].get_current_path(),
            &archive,
        ) && PreviewController::is_active(state);
        if redraws_preview {
            state.ui.layout_state.preview_shown = None;
            PreviewController::update_for_selection(state, pane_index);
        } else if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-archive-password-stored",
                name = archive_name.as_str()
            )));
        }
    }

    /// Whether `path` is inside `archive` **itself** (the inside of a nesting is not included).
    ///
    /// A key differs from one archive to the next, so storing the key of `outer.zip` does not
    /// change a preview being viewed inside `outer.zip!/inner.7z!/`. The identity check uses the
    /// same rule as the custodian
    /// ([`same_archive_identity`](crate::application::archive_password::same_archive_identity)).
    fn is_inside(path: &VirtualPath, archive: &ArchiveIdentity) -> bool {
        use crate::application::archive_password::{identity_of, same_archive_identity};

        match path {
            VirtualPath::Archive { archive_path, .. } => identity_of(archive_path)
                .is_some_and(|current| same_archive_identity(&current, archive)),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
    use crate::domain::error::AppError;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    /// A provider for tests. Only the extensions and the declaration of `accepts_password` can be
    /// pinned.
    struct StubProvider {
        extensions: &'static [&'static str],
        password: bool,
    }

    impl ArchiveProvider for StubProvider {
        fn supported_extensions(&self) -> &[&str] {
            self.extensions
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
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
        fn accepts_password(&self) -> bool {
            self.password
        }
    }

    fn rar_provider() -> Arc<dyn ArchiveProvider> {
        Arc::new(StubProvider {
            extensions: &["rar"],
            password: true,
        })
    }

    fn tar_provider() -> Arc<dyn ArchiveProvider> {
        Arc::new(StubProvider {
            extensions: &["tar"],
            password: false,
        })
    }

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    fn inside(archive: &str, internal: &str) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(physical(archive)),
            internal_path: PathBuf::from(internal),
        }
    }

    fn file(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::File, 0, None, 0)
    }

    fn dir(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::Directory, 0, None, 0)
    }

    /// Decomposes an identity into a form that is easy to compare (the root and the sequence of
    /// components inside the archive).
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

    /// Inside a multi-level nesting, the target is the **innermost** archive (not folded to the
    /// root, #1972).
    #[test]
    fn inside_a_nested_archive_the_innermost_archive_is_the_target() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.7z")),
            internal_path: PathBuf::from("dir"),
        };

        let identity = ArchivePasswordController::target_of(&current, &[], &[])
            .expect("inside a nesting the innermost archive is the target");
        assert_eq!(
            parts(&identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["inner.7z".to_string()]
            )
        );
    }

    /// Inside an archive, the target is that archive, not the selection.
    #[test]
    fn inside_an_archive_the_selection_is_ignored() {
        let current = inside(r"C:\work\src.zip", "docs");
        let selected = vec![file("docs/other.zip")];

        let identity = ArchivePasswordController::target_of(&current, &selected, &[])
            .expect("inside an archive the current archive is the target");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\src.zip"), Vec::new())
        );
    }

    /// Even inside an archive, when the name of that archive cannot be expressed with ordinary
    /// components only (`identity_of` returns `None`, #1972), it is rejected as "cannot hold a
    /// key" rather than "no target" (#2190). If both were folded into the same `NoTarget`, the
    /// user would be told "run this inside an archive".
    #[test]
    fn inside_an_archive_whose_name_cannot_be_keyed_is_blocked_as_not_keyable() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "../inner.7z")),
            internal_path: PathBuf::new(),
        };

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[], &[]),
            Err(PasswordBlocked::NotKeyable)
        ));
    }

    /// In a physical folder, the target is determined only when exactly one item with an extension
    /// supported by a provider that can handle keys is selected.
    #[test]
    fn in_a_physical_folder_exactly_one_selected_archive_file_is_the_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        let identity =
            ArchivePasswordController::target_of(&current, &[file(r"C:\work\a.rar")], &providers)
                .expect("one item with a supported extension selected is the target");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\a.rar"), Vec::new())
        );
    }

    /// **A directory is not made a target.** A folder named `assets.rar` passes the provider's
    /// extension check, so unless it is dropped here, it becomes the target of a key that cannot
    /// exist.
    #[test]
    fn a_directory_named_like_an_archive_is_not_a_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(
                &current,
                &[dir(r"C:\work\assets.rar")],
                &providers
            ),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// An extension that no provider supports (`.txt`) is not a target.
    #[test]
    fn a_selected_file_no_provider_supports_is_not_a_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider(), tar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[file(r"C:\work\a.txt")], &providers),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// With multiple selection it is not decided which to apply it to.
    #[test]
    fn multiple_selection_has_no_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(
                &current,
                &[file(r"C:\work\a.rar"), file(r"C:\work\b.rar")],
                &providers
            ),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// In places that are neither physical nor an archive, such as the cloud and search results,
    /// no target is determined.
    #[test]
    fn non_physical_locations_have_no_target() {
        let current = VirtualPath::from_string("gdrive://root");
        let providers = vec![rar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[file("a.rar")], &providers),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// A format that does not accept a key (`accepts_password() == false`) is rejected even though
    /// the target is determined (`resolve_target` needs a `WindowState`, so this is pinned on the
    /// pure-function side).
    #[test]
    fn a_format_without_password_support_is_blocked() {
        let identity = ArchiveIdentity::physical(PathBuf::from(r"C:\work\a.tar"));
        let providers = vec![tar_provider()];

        assert!(!ArchivePasswordController::accepts_password(
            &identity, &providers
        ));
    }

    // ---- open_entry (the body that spans the modal) ----

    use crate::application::job_manager::{JobId, ListDirCompletion};
    use crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state_observing_dialogs,
    };
    use crate::tests::modal_pump::with_modal_pump;

    fn secret_rar() -> ArchiveIdentity {
        ArchiveIdentity::physical(PathBuf::from(r"C:\secret.rar"))
    }

    fn secret_rar_root() -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(physical(r"C:\secret.rar")),
            internal_path: PathBuf::new(),
        }
    }

    fn state_with_dialogs() -> (WindowState, Arc<crate::tests::mocks::MockDialogService>) {
        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        (state, dialogs)
    }

    /// **The explicit command asks with the "Enter the password for …" wording, and stores the
    /// entered key as it is.**
    ///
    /// Asking with "… is password protected" (`Required`) would be a lie when the command is
    /// pressed after selecting an archive that is not encrypted. The place where it is stored is
    /// the same custodian as for the prompt that comes from a listing failure, so it takes effect
    /// on the preview, the content search and copying without any change on the provider side.
    #[test]
    fn the_explicit_entry_asks_with_the_explicit_prompt_and_stores_the_key() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![("secret.rar".to_string(), ArchivePasswordPrompt::Explicit)],
            "it did not ask with the wording of the explicit command"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            Some("hunter2".to_string()),
            "the entered key was not stored"
        );
    }

    /// **On cancel, nothing is stored and the ledger is closed too.**
    ///
    /// If the ledger (`ArchivePromptState`) were left open, failures of the same archive that
    /// arrive afterward would keep being queued as "followers of the open prompt" and never be
    /// handed to anyone — no asking and no error display, and the list would stay frozen at
    /// "loading". That it was closed is seen by **the next failure asking normally**.
    #[test]
    fn cancelling_the_entry_stores_nothing_and_closes_the_ledger() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(None);
        dialogs.push_archive_password_result(Some("later".to_string()));

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            None,
            "a key was stored even though it was canceled"
        );

        // If a listing submitted **after** the cancel (a job not noted in the ledger) fails, this
        // time it asks.
        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        with_modal_pump(&mut state, |state, window| {
            super::super::DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: secret_rar_root(),
                    result: Err(AppError::ArchivePasswordRequired("secret.rar".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![
                ("secret.rar".to_string(), ArchivePasswordPrompt::Explicit),
                ("secret.rar".to_string(), ArchivePasswordPrompt::Required),
            ],
            "the canceled prompt stays in the ledger; the next failure is swallowed as a follower"
        );
    }

    /// **Even if a listing of the same archive that was running at the moment the key was stored
    /// comes back failed, it does not ask again** (the discipline of #1961 is applied to the
    /// explicit command as well).
    ///
    /// That listing merely ran to the end with the key from before it was stored (no key); it
    /// does not mean the stored key was wrong. Asking again would make the user enter the same key
    /// twice, and, being treated as a `retry`, it would **drop the correct key**.
    #[test]
    fn a_listing_in_flight_when_the_key_is_entered_does_not_ask_again() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // At the moment the explicit command was pressed, a listing of that archive was running.
        let job = JobId::from_raw(3);
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });
        // Later, the failure of that listing arrives.
        with_modal_pump(&mut state, |state, window| {
            super::super::DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: secret_rar_root(),
                    result: Err(AppError::ArchivePasswordRequired("secret.rar".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "it asked again for the failure of a listing that did not run with the stored key"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            Some("hunter2".to_string()),
            "a failure that arrived late dropped the key that was just stored"
        );
    }

    /// **If the tab is inside that archive and a preview is shown, the preview is redrawn after
    /// the key is stored** (the identity check `preview_shown` of #1569 is dropped and the call is
    /// passed through to `update_for_selection`). Unless it is dropped, the call is rejected as
    /// "the same target" and, although the key was entered, the preview stays at "… is password
    /// protected".
    ///
    /// What happens in real use is the case where **what is shown does not change** (entering the
    /// key with the cursor left on the same file), so the identity before the key is entered is
    /// set to **the same value** as "what should be shown now". That it was redrawn is seen from
    /// the generation of preview requests (`preview_generation`) having advanced — the value of
    /// the identity is the same before and after, so the values cannot tell them apart.
    #[test]
    fn entering_the_key_inside_the_archive_redraws_the_same_preview() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.layout_state.preview_visible = true;
        // The list is empty (the mock list view), so there is no target = the "current folder"
        // display. If that identity is set beforehand, an implementation that does not drop the
        // check has `update_for_selection` reject the call and the generation does not advance.
        state.ui.layout_state.preview_shown = Some(PreviewShown::CurrentFolder {
            url: secret_rar_root().to_canonical_url(),
            item_count: 0,
        });
        let before = state.ui.layout_state.preview_generation;

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_ne!(
            state.ui.layout_state.preview_generation, before,
            "the key was stored inside the archive, but the preview was not redrawn"
        );
        assert!(
            state.ui.layout_state.preview_shown.is_some(),
            "the identity was not rebuilt after the redraw"
        );
    }

    /// When the preview is collapsed there is nothing to redraw — the identity check is left
    /// alone, and the fact that the key was stored falls to a toast (`update_for_selection` does
    /// nothing when hidden, so merely dropping the check would change nothing on the screen and
    /// leave it unclear whether the key went in).
    #[test]
    fn entering_the_key_with_the_preview_hidden_leaves_the_identity_alone() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.layout_state.preview_visible = false;
        let shown = PreviewShown::CurrentFolder {
            url: secret_rar_root().to_canonical_url(),
            item_count: 1,
        };
        state.ui.layout_state.preview_shown = Some(shown.clone());

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            state.ui.layout_state.preview_shown,
            Some(shown),
            "the identity check was dropped even though the preview is collapsed"
        );
    }

    /// Even for a nested archive, whether it accepts a key is decided by the provider looked up by
    /// **the name of the innermost archive** (the last component of `display_path()`). Looking it
    /// up by the extension of the root would show the key route for `inner.tar` inside `outer.zip`
    /// (or the reverse).
    #[test]
    fn a_nested_archive_is_judged_by_its_innermost_name() {
        let providers = vec![rar_provider(), tar_provider()];
        let root = PathBuf::from(r"C:\work\outer.tar");

        let inner_rar = ArchiveIdentity::nested(root.clone(), vec!["inner.rar".into()]);
        assert!(
            ArchivePasswordController::accepts_password(&inner_rar, &providers),
            "inner.rar inside outer.tar accepts a key"
        );

        let inner_tar = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.rar"),
            vec!["inner.tar".into()],
        );
        assert!(
            !ArchivePasswordController::accepts_password(&inner_tar, &providers),
            "inner.tar inside outer.rar does not accept a key"
        );
    }

    /// Conversely, **if it was elsewhere (an archive was selected in a physical folder and its key
    /// stored), the preview is not touched**. If the check were dropped, the preview of an
    /// unrelated file would be redrawn with a "loading" state in between.
    #[test]
    fn entering_the_key_elsewhere_leaves_the_preview_alone() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let shown = PreviewShown::CurrentFolder {
            url: "file:///C:/work".to_string(),
            item_count: 2,
        };
        state.ui.layout_state.preview_shown = Some(shown.clone());

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            state.ui.layout_state.preview_shown,
            Some(shown),
            "the identity check was dropped even though the key was stored outside the archive"
        );
    }
}
