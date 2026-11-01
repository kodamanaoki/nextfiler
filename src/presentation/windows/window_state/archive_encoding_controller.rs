//! Specifying the file-name encoding of an archive (#1502).
//!
//! The entry names of a ZIP depend on the code page unless the UTF-8 flag is set, and the single
//! value of the `zip_filename_encoding` setting cannot rescue a case like "opening a ZIP from a
//! Chinese-speaking region on Japanese Windows". This is the UI side of that rescue: it writes an
//! override for **one archive at a time** into [`ArchiveEncoding`] and sweeps the tabs that have
//! that archive open.
//!
//! # The specification takes effect on both listing and extraction at once
//!
//! The [`ArchiveEncoding`] that holds the overrides is the same `Arc` that was handed to the
//! browsing side (`ZipArchiveProvider`) and the extraction side (`LocalFileSystem`). Once it is
//! rewritten here, the next enumeration and the next extraction both run with the new code page,
//! so "the names in the list differ from the file names that get extracted" (#1283) cannot happen
//! structurally.
//!
//! # Only physical archives are targets
//!
//! An archive inside an archive (nested) is opened after its inner archive is written out to a
//! temporary file, so the path the provider receives is a temporary path that changes on every
//! run and does not correspond to any path the user can point at. The target resolution
//! ([`target_archive`](ArchiveEncodingController::target_archive)) lets only physical paths
//! through and answers everything else with a toast.
//!
//! [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding

use super::popup_host::{self, PopupRequest};
use super::{FsInvalidationController, NavigationController, WindowState};
use crate::application::archive_encoding::{MENU_CANDIDATES, same_archive};
use crate::domain::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::MenuBuilder;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

pub struct ArchiveEncodingController;

/// Why the command cannot run (the toast of [`ArchiveEncodingController::open_menu`]).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EncodingBlocked {
    /// The target archive is not determined (no archive is selected and the current location is
    /// not inside an archive).
    NoTarget,
    /// The target is determined, but its format has no character encoding for file names (7z /
    /// tar, etc.).
    NotCodePageBased,
}

impl ArchiveEncodingController {
    /// "Pick Archive File Name Encoding" (`IDM_ARCHIVE_ENCODING`). Shows the popup of candidates
    /// and applies the chosen code page to **that archive only**.
    ///
    /// When no target is determined, it answers with a toast. The enabled condition
    /// (`Command::enabled`) does not block it, for the same reason as #867 / #1361: to keep
    /// "provider resolution of the selected item" out of `CommandContext` (it is evaluated every
    /// time the selection moves).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread (it does not take
    /// `WindowState` as an argument because it runs the popup's modal loop, #1725. Command
    /// dispatch calls it while holding `&mut WindowState`, so it arrives after being posted with
    /// `AppMessage::ShowPopupMenu`).
    pub unsafe fn open_menu(window: HWND) {
        use crate::presentation::components::menu_builder::MenuIconStyle;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let archive = match Self::resolve_target(state) {
                        Ok(archive) => archive,
                        Err(blocked) => {
                            if let Some(toast) = &mut state.ui.toast_manager {
                                toast.show(ToastOptions::warning(match blocked {
                                    EncodingBlocked::NoTarget => {
                                        crate::fl!("toast-archive-encoding-no-target")
                                    }
                                    EncodingBlocked::NotCodePageBased => {
                                        crate::fl!("toast-archive-encoding-unsupported")
                                    }
                                }));
                            }
                            return None;
                        }
                    };
                    let current = state.services.archive_encoding.override_for(&archive);
                    let default_code_page = Self::default_for_display(state, &archive);
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    let builder =
                        Self::build_encoding_menu(builder, &archive, current, default_code_page);
                    Some(PopupRequest::new(builder, window, anchor).with_data(archive))
                },
                |state, cmd, archive| {
                    if let Some(choice) =
                        menu::archive_encoding_cmd_index(cmd).and_then(Self::code_page_for_index)
                    {
                        Self::apply(state, window, &archive, choice);
                    }
                    || {}
                },
            );
        }
    }

    /// Decides the target archive.
    ///
    /// What it looks at is **whether the current location is a physical folder or inside an
    /// archive**, and it looks at the selection only in the former case. While inside an archive,
    /// the paths of the list items are archive-internal relative paths, so the physical archive
    /// cannot be taken out of the selection (even if a nested archive is selected, it is not a
    /// target, i.e. it is not physical).
    pub(crate) fn resolve_target(state: &WindowState) -> Result<PathBuf, EncodingBlocked> {
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let archive =
            Self::target_archive(pane.get_current_path(), &pane.get_selected_file_items())
                .ok_or(EncodingBlocked::NoTarget)?;
        if !Self::uses_code_page(state, &archive) {
            return Err(EncodingBlocked::NotCodePageBased);
        }
        Ok(archive)
    }

    /// Picks the target archive (a physical path) from the current location and the selection.
    ///
    /// It is a pure function because this is the only decision about "which archive to apply it
    /// to", and getting it wrong would **change how a different archive looks**. There are only two
    /// rules:
    ///
    /// - Inside an archive → that archive (in the case of multi-level nesting, **the physical
    ///   archive at the root**. The override takes effect on the root, and the inner names change
    ///   as a result of its decoding). The selection is not looked at in this case — the items
    ///   inside an archive hold archive-internal relative paths, which cannot point at a physical
    ///   archive
    /// - In a physical folder → the one item, only when there is exactly one target and it is a
    ///   **file**
    ///
    /// Anything else (cloud, search results, multiple selection, no target) is `None`.
    ///
    /// `selected` is the result of [`Pane::get_selected_file_items`], which holds **the one
    /// focused row when nothing is checked** (`..` is already removed centrally). It takes a
    /// sequence of `FileItem` rather than of paths in order to **drop directories** — a folder
    /// named `assets.zip` passes the extension check of `supports()`, writes an override for a
    /// place that is never opened, and even shows the "set" toast. Bringing the material for that
    /// decision in here lets the test pin that branch as well.
    ///
    /// [`Pane::get_selected_file_items`]:
    ///     crate::presentation::components::pane::Pane::get_selected_file_items
    pub(crate) fn target_archive(current: &VirtualPath, selected: &[FileItem]) -> Option<PathBuf> {
        match current {
            VirtualPath::Archive { archive_path, .. } => Self::root_archive(archive_path),
            VirtualPath::Physical(_) => match selected {
                [only] if !only.is_dir() => Some(only.path.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The physical path at the root of the archive chain. For multi-level nesting, the outermost
    /// one.
    ///
    /// This is the **only way to build the key** for looking up the code page override (#1502).
    /// If it were written out again elsewhere, implementations pointing at different archives
    /// under multi-level nesting would line up side by side.
    ///
    /// **Keys (#1397) do not use this** (#1972). The override changes the inner names as well as a
    /// result of decoding the root, so the root is right; but a key differs from one archive to
    /// the next, so it is looked up by the identity that includes the innermost archive
    /// ([`archive_password::identity_of`]).
    ///
    /// [`archive_password::identity_of`]: crate::application::archive_password::identity_of
    pub(crate) fn root_archive(archive_path: &VirtualPath) -> Option<PathBuf> {
        match archive_path {
            VirtualPath::Physical(path) => Some(path.clone()),
            VirtualPath::Archive { archive_path, .. } => Self::root_archive(archive_path),
            _ => None,
        }
    }

    /// Whether the provider that handles `archive` uses a file-name code page (#1502).
    ///
    /// **Do not copy the extensions here.** The decision belongs to the provider that actually
    /// does the decoding ([`ArchiveProvider::uses_filename_code_page`]). If they were copied, only
    /// the route's show/hide would be left behind when a supported format is added.
    ///
    /// [`ArchiveProvider::uses_filename_code_page`]:
    ///     crate::domain::archive_provider::ArchiveProvider::uses_filename_code_page
    fn uses_code_page(state: &WindowState, archive: &Path) -> bool {
        state
            .services
            .archive_providers
            .iter()
            .find(|provider| provider.supports(archive))
            .is_some_and(|provider| provider.uses_filename_code_page())
    }

    /// The code page shown next to "Default" at the top of the popup (#1633).
    ///
    /// **It is decided by the same rule as the decoding side** — the format's declared default if
    /// it declares one, otherwise the `zip_filename_encoding` setting
    /// ([`ArchiveEncoding::effective_default`]). If only this place looked at the setting value
    /// directly, an LZH would show "Default (1252)" while being read as CP932, and the user could
    /// not tell what to pick again.
    ///
    /// [`ArchiveEncoding::effective_default`]:
    ///     crate::application::archive_encoding::ArchiveEncoding::effective_default
    pub(crate) fn default_for_display(state: &WindowState, archive: &Path) -> u32 {
        let format_default = state
            .services
            .archive_providers
            .iter()
            .find(|provider| provider.supports(archive))
            .and_then(|provider| provider.filename_code_page_default());
        state
            .services
            .archive_encoding
            .effective_default(format_default)
    }

    /// Maps the popup's order index to a specification (#1502).
    ///
    /// The first entry is "reset to default", so it is `Some(None)`; the rest follow the order of
    /// [`MENU_CANDIDATES`]. Out of range (the band was obtained but there is no candidate) is
    /// `None`, and nothing happens.
    ///
    /// It is a pure function because this mapping is exactly the source of the discrepancy of
    /// "re-reading with a code page different from the chosen one" (band → index is watched
    /// separately by `menu::archive_encoding_cmd_index`).
    fn code_page_for_index(index: usize) -> Option<Option<u32>> {
        match index {
            0 => Some(None),
            n => MENU_CANDIDATES.get(n - 1).map(|c| Some(c.code_page)),
        }
    }

    /// Queues the candidate items. The display position is **the top left of the active pane's
    /// list** (the same decision as #867 / #1361. It is also opened from the command palette and
    /// from keys, so showing it at the mouse cursor position could open it somewhere on another
    /// monitor), and that is decided by [`popup_anchor`](Self::popup_anchor).
    ///
    /// It does not touch `WindowState`, so it can be called from the "before opening" segment of
    /// the popup (#1725).
    fn build_encoding_menu(
        builder: MenuBuilder,
        archive: &Path,
        current: Option<u32>,
        default_code_page: u32,
    ) -> MenuBuilder {
        let name = archive
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| archive.to_string_lossy().to_string());

        // Show the target archive name in the heading. What is chosen here is not "the setting of
        // the list being viewed" but "the setting of this archive", so show what it applies to
        // before the user presses anything. id 0 = treated as no selection.
        let mut builder = builder
            .add_disabled_item(0, &crate::fl!("archive-encoding-target", name = name))
            .add_separator();

        // The first entry is "reset to default". The default value is shown alongside, to show
        // what it becomes when reset.
        builder = builder.add_check_item(
            menu::ARCHIVE_ENCODING_CMD_FIRST,
            &crate::fl!(
                "archive-encoding-default",
                code_page = default_code_page.to_string()
            ),
            current.is_none(),
            true,
        );
        builder = builder.add_separator();
        for (index, choice) in MENU_CANDIDATES.iter().enumerate() {
            builder = builder.add_check_item(
                menu::ARCHIVE_ENCODING_CMD_FIRST + 1 + index,
                choice.label,
                current == Some(choice.code_page),
                true,
            );
        }
        builder
    }

    /// The screen coordinates at which to show the popup (slightly inside the top left of the
    /// active pane's list). When there is no list yet (right after startup, headless), it falls
    /// back to the top left of the window.
    fn popup_anchor(state: &WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let target = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|list_view| list_view.get_handle())
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or(window);

        let mut rect = RECT::default();
        // SAFETY: A valid window handle and the RECT to write into are passed.
        if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
            return (0, 0);
        }
        let offset = state.ui.theme_state.theme.scale(8);
        (rect.left + offset, rect.top + offset)
    }

    /// Sets the override and sweeps the tabs that have that archive open to the archive root
    /// (#1502).
    ///
    /// **It moves to the archive root rather than redisplaying the current location.** When the
    /// code page changes, the names that make up the internal paths change too, so the folder the
    /// tab is in does not exist under the new decoding (`表/` becomes a different name in CP437).
    /// The root is the only destination that always exists.
    pub(crate) fn apply(
        state: &mut WindowState,
        window: HWND,
        archive: &Path,
        code_page: Option<u32>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        state
            .services
            .archive_encoding
            .set_override(archive, code_page);

        let swept = Self::sweep_tabs(state, window, archive);

        // If not a single tab was swept, nothing on the screen changes (when it was specified for
        // an archive that was merely selected). Ending silently would leave it unclear whether it
        // took effect, so the result is answered with a toast.
        if !swept && let Some(toast) = &mut state.ui.toast_manager {
            let label = code_page
                .map(Self::label_of)
                .unwrap_or_else(|| crate::fl!("archive-encoding-default-short"));
            toast.show(ToastOptions::info(crate::fl!(
                "toast-archive-encoding-applied",
                encoding = label
            )));
        }
    }

    /// The display name of a code page number. A number that is not among the candidates (a value
    /// written by hand into the config file) is shown as the number.
    fn label_of(code_page: u32) -> String {
        MENU_CANDIDATES
            .iter()
            .find(|c| c.code_page == code_page)
            .map(|c| c.label.to_string())
            .unwrap_or_else(|| code_page.to_string())
    }

    /// Re-seats every tab of every pane that has the inside of `archive` open at the root of that
    /// archive.
    ///
    /// Returns `true` if it moved even one. The shape of the sweep is the same as
    /// [`FsInvalidationController`]: the active tab goes through ordinary navigation (with
    /// enumeration), and background tabs are re-seated without enumerating. Processing the
    /// background tabs first in each pane is for the same reason (putting the active tab's
    /// asynchronous enumeration in between would cross the state synchronization that assumes
    /// "which tab is active").
    fn sweep_tabs(state: &mut WindowState, window: HWND, archive: &Path) -> bool {
        let root = Self::archive_root(archive);
        let mut swept = false;

        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            let hits: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| Self::is_inside(tab.navigator.get_current_path(), archive))
                .map(|(index, _)| index)
                .collect();
            if hits.is_empty() {
                continue;
            }
            swept = true;

            for tab_index in hits.iter().copied().filter(|&i| i != active_index) {
                FsInvalidationController::relocate_background_tab(
                    state,
                    pane_index,
                    tab_index,
                    root.clone(),
                    "was open inside an archive whose filename encoding changed",
                );
            }

            if hits.contains(&active_index) {
                NavigationController::navigate_to_path_as_fallback(
                    state,
                    window,
                    pane_index,
                    root.clone(),
                    None,
                );
            }
        }
        swept
    }

    /// The root of `archive` (a [`VirtualPath::Archive`] whose `internal_path` is empty).
    fn archive_root(archive: &Path) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(archive.to_path_buf())),
            internal_path: PathBuf::new(),
        }
    }

    /// Whether `path` is inside `archive`. **This includes the inside of multi-level nesting**
    /// (because when the decoding of the root archive changes, the names leading to the inner
    /// archives change too).
    ///
    /// The identity check goes through **the same rule** as the lookup in the override table
    /// ([`same_archive`]). If the folding were rewritten here, they would drift apart in the form
    /// that the override takes effect but the tabs are not swept (= a list with the old names
    /// stays while only the extraction uses the new names).
    ///
    /// [`same_archive`]: crate::application::archive_encoding::same_archive
    pub(crate) fn is_inside(path: &VirtualPath, archive: &Path) -> bool {
        match path {
            VirtualPath::Archive { archive_path, .. } => {
                Self::root_archive(archive_path).is_some_and(|root| same_archive(&root, archive))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Inside an archive, the target is that archive, not the selection.
    ///
    /// The path of a selection inside an archive is an archive-internal relative path
    /// (`docs/a.txt`), so taking it as the target as it is would write an override for a physical
    /// path that does not exist.
    #[test]
    fn inside_an_archive_the_archive_itself_is_the_target() {
        let current = inside(r"C:\work\src.zip", "docs");
        let selected = vec![file("docs/a.txt")];

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &selected),
            Some(PathBuf::from(r"C:\work\src.zip"))
        );
    }

    /// Even with multi-level nesting the target is **the physical archive at the root**. An inner
    /// archive does not exist as a physical file.
    #[test]
    fn nested_archives_resolve_to_the_outermost_physical_archive() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.zip")),
            internal_path: PathBuf::from("docs"),
        };

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[]),
            Some(PathBuf::from(r"C:\work\outer.zip"))
        );
    }

    /// In a physical folder the target is determined only when there is exactly one.
    #[test]
    fn in_a_physical_folder_exactly_one_selected_item_is_the_target() {
        let current = physical(r"C:\work");

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[file(r"C:\work\a.zip")]),
            Some(PathBuf::from(r"C:\work\a.zip"))
        );
        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[]),
            None,
            "no target means nothing is determined"
        );
        assert_eq!(
            ArchiveEncodingController::target_archive(
                &current,
                &[file(r"C:\work\a.zip"), file(r"C:\work\b.zip")]
            ),
            None,
            "with multiple selection it is not decided which to apply it to"
        );
    }

    /// **A directory is not made a target.** A folder named `assets.zip` passes the provider's
    /// extension check (`supports`), so unless it is dropped here, the result is "writing an
    /// override for a place that is never opened, and even showing a toast saying it was set".
    #[test]
    fn a_directory_named_like_an_archive_is_not_a_target() {
        let current = physical(r"C:\work");

        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[dir(r"C:\work\assets.zip")]),
            None
        );
    }

    /// In places that are neither physical nor an archive, such as the cloud and search results,
    /// no target is determined.
    #[test]
    fn non_physical_locations_have_no_target() {
        let current = VirtualPath::from_string("gdrive://root");
        assert_eq!(
            ArchiveEncodingController::target_archive(&current, &[file("a.zip")]),
            None
        );
    }

    /// The sweep targets only "tabs inside that archive". Other archives and physical folders are
    /// not moved.
    #[test]
    fn is_inside_matches_only_the_target_archive() {
        let target = Path::new(r"C:\work\src.zip");

        assert!(ArchiveEncodingController::is_inside(
            &inside(r"C:\work\src.zip", "docs"),
            target
        ));
        assert!(
            ArchiveEncodingController::is_inside(&inside(r"c:\WORK\SRC.ZIP", ""), target),
            "path case differences are the same archive on Windows"
        );
        assert!(!ArchiveEncodingController::is_inside(
            &inside(r"C:\work\other.zip", "docs"),
            target
        ));
        assert!(!ArchiveEncodingController::is_inside(
            &physical(r"C:\work"),
            target
        ));
    }

    /// Tabs inside a nested archive are swept too (when the decoding of the root changes, the names
    /// leading to the inside change too).
    #[test]
    fn is_inside_reaches_tabs_in_nested_archives() {
        let nested = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.zip")),
            internal_path: PathBuf::from("docs"),
        };

        assert!(ArchiveEncodingController::is_inside(
            &nested,
            Path::new(r"C:\work\outer.zip")
        ));
    }

    /// The mapping from index to code page. The first entry is "reset to default", and the rest
    /// follow the order of the candidates.
    ///
    /// A discrepancy shows up as "re-reading with a code page different from the chosen one", so
    /// this pins both ends and the out-of-range case.
    #[test]
    fn code_page_for_index_maps_the_popup_order() {
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(0),
            Some(None),
            "the first entry resets to default"
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(1),
            Some(Some(MENU_CANDIDATES[0].code_page))
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(MENU_CANDIDATES.len()),
            Some(Some(MENU_CANDIDATES[MENU_CANDIDATES.len() - 1].code_page))
        );
        assert_eq!(
            ArchiveEncodingController::code_page_for_index(MENU_CANDIDATES.len() + 1),
            None,
            "outside the candidates does nothing"
        );
    }

    /// **The popup's "Default" matches the value with which that archive is actually read**
    /// (#1633).
    ///
    /// LZH is read with the format's default (CP932), not the `zip_filename_encoding` setting. If
    /// only the display looked at the setting value, it would show "Default (1252)" while reading
    /// with CP932, and a user looking at names that are not garbled would be misled into thinking
    /// "1252 is in effect". The material for the decision is **the declaration of the same
    /// provider as the decoding side**.
    #[test]
    fn the_popup_default_is_the_value_the_archive_is_read_with() {
        use crate::application::archive_encoding::ArchiveEncoding;
        use crate::infrastructure::lzh_provider::LzhArchiveProvider;
        use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        // The setting is 1252 (a non-Japanese environment). As in production, one resolver is
        // shared with the providers.
        let encoding = Arc::new(ArchiveEncoding::new(1252));
        state.services.archive_encoding = encoding.clone();
        state.services.archive_providers = vec![
            Arc::new(ZipArchiveProvider::new(encoding.clone())),
            Arc::new(LzhArchiveProvider::new(encoding.clone())),
            Arc::new(SevenZArchiveProvider::default()),
        ];

        let lzh = Path::new(r"C:\work\old.lzh");
        let zip = Path::new(r"C:\work\new.zip");

        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, lzh),
            932,
            "the default of LZH is the format's declaration, not the setting value"
        );
        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, zip),
            1252,
            "ZIP declares nothing, so the setting value is the default"
        );

        // The route's show/hide also follows the provider's declaration (it opens for LZH too, and
        // not for 7z).
        assert!(ArchiveEncodingController::uses_code_page(&state, lzh));
        assert!(ArchiveEncodingController::uses_code_page(&state, zip));
        assert!(!ArchiveEncodingController::uses_code_page(
            &state,
            Path::new(r"C:\work\a.7z")
        ));

        // An override shows up in the check position, not in the display ("Default" stays the
        // default).
        encoding.set_override(lzh, Some(65001));
        assert_eq!(
            ArchiveEncodingController::default_for_display(&state, lzh),
            932
        );
        assert_eq!(encoding.override_for(lzh), Some(65001));
    }

    /// A display name can be built even for a code page that is not among the candidates (a value
    /// written by hand into the config file).
    #[test]
    fn label_of_falls_back_to_the_number() {
        assert_eq!(ArchiveEncodingController::label_of(932), "Shift_JIS (932)");
        assert_eq!(ArchiveEncodingController::label_of(20932), "20932");
    }
}
