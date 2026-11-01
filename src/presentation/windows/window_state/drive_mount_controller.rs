//! Mounting and unmounting a folder to a drive letter (the equivalent of `subst`, #1414).
//!
//! All entry points converge on one each.
//!
//! - Mounting: command → [`DriveMountController::mount_current_folder`] → the popup of free letters
//!   → `AppMessage::MountFolderRequested` → [`DriveMountController::mount`].
//! - Unmounting: command → [`DriveMountController::unmount_current_drive`] →
//!   `AppMessage::UnmountDriveRequested` → [`DriveMountController::unmount`].
//!
//! `DefineDosDeviceW` / `QueryDosDeviceW` (`infrastructure::dos_device`) return immediately, so
//! they may be called from the UI thread. A mount is left in place after NextFiler exits (no
//! cleanup at exit).
//!
//! # Resyncing the drive display
//!
//! When something is mounted or removed, the OS sends `WM_DEVICECHANGE` asynchronously, but with
//! consecutive operations it may be coalesced and not arrive. So after an operation, **it resyncs
//! all windows' drive display on its own** ([`DriveMountController::drives_changed_everywhere`]).
//! It does this regardless of success or failure — even on failure, how "free" looks may have
//! changed (another process mounted one just before, etc.).
//!
//! # Borrowing
//!
//! A popup is a modal loop, so it cannot be opened while holding `WindowState` (the top of
//! [`popup_host`]). The command's route only fixes the target folder and posts, and the opening
//! happens at the destination of the post ([`DriveMountController::open_letter_popup`]).

use super::popup_host::{self, PopupRequest};
use super::{FileOperationController, FsInvalidation, FsInvalidationController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::dos_device::{self, MountError, UnmountError};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::main_window::lifecycle::refresh_drive_views;
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

pub struct DriveMountController;

impl DriveMountController {
    /// Starts mounting the active pane's current folder (the command's entry point).
    ///
    /// If the current location is not a local real folder, it returns with a warning toast. The
    /// check shares the same single place (`local_physical_dest_ok`) as the command's enabled
    /// condition (`CommandContext::local_dest`). If satisfied, the popup of free letters is opened
    /// by **posting** (`&mut WindowState` is held here).
    pub fn mount_current_folder(state: &mut WindowState, window: HWND) {
        let index = state.ui.pane_manager.active_pane_index();
        let folder = if FileOperationController::local_physical_dest_ok(state, index) {
            state
                .ui
                .pane_manager
                .panes
                .get(index)
                .map(|pane| pane.get_current_path().fs_boundary_path())
        } else {
            None
        };
        match folder {
            Some(folder) => {
                post_app_message(window, AppMessage::ShowMountLetterMenu { folder });
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-mount-not-local")),
            ),
        }
    }

    /// Opens the popup of free letters. The chosen letter is posted as `MountFolderRequested`
    /// (`DefineDosDeviceW` is not called on the spot; all entry points are aligned through
    /// `AppMessage`).
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window, with a valid `WindowState` (or
    /// null) in `GWLP_USERDATA`.
    pub unsafe fn open_letter_popup(window: HWND, folder: PathBuf) {
        unsafe {
            popup_host::with_state(
                window,
                move |state| {
                    let anchor = popup_host::active_list_anchor(state, window);
                    // The free letters are a snapshot at the moment of opening. `mount`, after the
                    // choice, re-checks right before.
                    let letters = dos_device::free_drive_letters();
                    let Some(builder) = Self::letter_menu(state, &letters) else {
                        log::warn!("could not build the popup of mount-destination letters");
                        return None;
                    };
                    Some(PopupRequest::new(builder, window, anchor).with_data((folder, letters)))
                },
                move |_state, cmd, (folder, letters): (PathBuf, Vec<char>)| {
                    let letter = chosen_mount_letter(cmd, &letters);
                    move || {
                        if let Some(letter) = letter {
                            post_app_message(
                                window,
                                AppMessage::MountFolderRequested { folder, letter },
                            );
                        }
                    }
                },
            );
        }
    }

    /// A menu with the free letters added under `M:` labels. It uses the ids of
    /// `mount_letter_cmd_id`. With 0 letters, one disabled row (id 0 = the same as "nothing was
    /// chosen").
    ///
    /// Shared by both the opening popup and the file list's right-click submenu (passed to
    /// `add_submenu`).
    pub fn letter_menu(state: &WindowState, letters: &[char]) -> Option<MenuBuilder> {
        let theme = &state.ui.theme_state.theme;
        let builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));
        Some(Self::add_letter_items(builder, letters))
    }

    /// For the right-click menu's submenu. Passed to `add_submenu` (the style is inherited from the
    /// parent).
    pub fn letter_submenu(
        icon_style: Option<MenuIconStyle>,
        letters: &[char],
    ) -> Option<MenuBuilder> {
        let builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
        Some(Self::add_letter_items(builder, letters))
    }

    /// Adds the free-letter items (`M:`). With 0 letters, one disabled row. The part common to the
    /// popup and the submenu.
    fn add_letter_items(mut builder: MenuBuilder, letters: &[char]) -> MenuBuilder {
        let mut any = false;
        for &letter in letters {
            if let Some(id) = menu::mount_letter_cmd_id(letter) {
                builder = builder.add_item(id, &format!("{}:", letter.to_ascii_uppercase()));
                any = true;
            }
        }
        if !any {
            builder = builder.add_disabled_item(0, &crate::fl!("mount-letter-menu-empty"));
        }
        builder
    }

    /// Mounts `folder` to `letter:`. **The only junction of mounting.**
    pub fn mount(state: &mut WindowState, hwnd: HWND, folder: PathBuf, letter: char) {
        let label = format!("{}:", letter.to_ascii_uppercase());
        let result = dos_device::mount(letter, &folder);
        match &result {
            Ok(()) => log::info!("mounted {} as {label}", folder.display()),
            Err(error) => log::warn!("mount of {} as {label} failed: {error}", folder.display()),
        }
        let outcome = mount_outcome(&result);
        let message = toast_message(outcome.message_key(), &label, &folder.display().to_string());
        Self::toast(state, outcome.level.options(message));
        Self::drives_changed_everywhere(state, hwnd);
    }

    /// Unmounts `letter:`. **The only junction of unmounting.** A `subst` can be removed no matter
    /// who set it.
    ///
    /// The tabs that had the removed drive open are re-pointed in all windows to **the same place
    /// on the real-folder side** ([`on_unmounted`](Self::on_unmounted)). Removing a `subst` always
    /// succeeds even while in use, and the watching still holds the real folder, so no change
    /// notification comes either — left alone, the listing of the vanished path would remain and
    /// fail only at the next operation. For that reason the real path is read **before removing**.
    ///
    /// Running jobs are not stopped. Open handles point at the real entity, so files being written
    /// continue, but the items that job is about to open by a `letter:` path fail, and are reported
    /// as the job's failure.
    pub fn unmount(state: &mut WindowState, hwnd: HWND, letter: char) {
        let label = format!("{}:", letter.to_ascii_uppercase());
        let target = dos_device::subst_target(letter);
        let result = dos_device::unmount(letter);
        match &result {
            Ok(()) => log::info!("unmounted {label} (was {target:?})"),
            Err(error) => log::warn!("unmount of {label} failed: {error}"),
        }
        let outcome = unmount_outcome(&result);
        let message = toast_message(outcome.message_key(), &label, "");
        Self::toast(state, outcome.level.options(message));
        match (result, target) {
            (Ok(()), Some(target)) => {
                let letter = letter.to_ascii_uppercase();
                for other in window_registry::all() {
                    if other != hwnd {
                        post_app_message(
                            other,
                            AppMessage::DriveUnmounted {
                                letter,
                                target: target.clone(),
                            },
                        );
                    }
                }
                Self::on_unmounted(state, hwnd, letter, target);
            }
            _ => Self::drives_changed_everywhere(state, hwnd),
        }
    }

    /// Cleanup after `letter:` came off (for this window). Resyncs the drive display and re-points
    /// the tabs that had that drive open to the same place on the `target` side (the receiving side
    /// of [`AppMessage::DriveUnmounted`] is also here).
    pub fn on_unmounted(state: &mut WindowState, hwnd: HWND, letter: char, target: PathBuf) {
        refresh_drive_views(state, hwnd);
        FsInvalidationController::invalidate(
            state,
            hwnd,
            &FsInvalidation::UnmountedDrive { letter, target },
        );
    }

    /// Requests unmounting the drive that holds the active pane's current path (the command's entry
    /// point).
    ///
    /// If the drive letter cannot be obtained (cloud, UNC, pseudo roots, etc.), a warning toast. If
    /// it can, **posts** `UnmountDriveRequested` — the right-clicks of the drive bar and the tree
    /// converge on the same message, so whichever the entry point, the same single stage (the
    /// message) is passed before `unmount`.
    pub fn unmount_current_drive(state: &mut WindowState, hwnd: HWND) {
        let letter = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| match pane.get_current_path() {
                VirtualPath::Physical(p) => removable_drives::drive_letter_of_path(p),
                _ => None,
            });
        match letter {
            Some(letter) => {
                post_app_message(hwnd, AppMessage::UnmountDriveRequested { letter });
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-unmount-no-drive")),
            ),
        }
    }

    /// Resyncs the increase or decrease of drives to all windows. This window immediately, and the
    /// other windows by posting `DrivesChanged` (the same shape as
    /// `EjectController::reapply_everywhere`).
    pub(crate) fn drives_changed_everywhere(state: &mut WindowState, hwnd: HWND) {
        refresh_drive_views(state, hwnd);
        for other in window_registry::all() {
            if other != hwnd {
                post_app_message(other, AppMessage::DrivesChanged);
            }
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// The severity of a toast. A mirror to hold the result → wording key mapping as a pure function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    Success,
    Info,
    Warning,
    Error,
}

impl Level {
    pub(super) fn options(self, message: String) -> ToastOptions {
        match self {
            Self::Success => ToastOptions::success(message),
            Self::Info => ToastOptions::info(message),
            Self::Warning => ToastOptions::warning(message),
            Self::Error => ToastOptions::error(message),
        }
    }
}

/// The wording key and severity of the toast that reports a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) key: &'static str,
    pub(super) level: Level,
}

impl Outcome {
    pub(super) const fn new(key: &'static str, level: Level) -> Self {
        Self { key, level }
    }

    /// The wording key (does not touch the loader; the body is built by [`toast_message`]).
    pub(super) fn message_key(&self) -> &'static str {
        self.key
    }
}

/// The wording key and severity that report the result of mounting.
fn mount_outcome(result: &Result<(), MountError>) -> Outcome {
    match result {
        Ok(()) => Outcome::new("toast-mount-done", Level::Success),
        Err(MountError::LetterInUse(_)) => Outcome::new("toast-mount-in-use", Level::Warning),
        Err(MountError::InvalidLetter(_) | MountError::Os(_)) => {
            Outcome::new("toast-mount-failed", Level::Error)
        }
    }
}

/// The wording key and severity that report the result of unmounting.
fn unmount_outcome(result: &Result<(), UnmountError>) -> Outcome {
    match result {
        Ok(()) => Outcome::new("toast-unmount-done", Level::Success),
        Err(UnmountError::NotMounted) => Outcome::new("toast-unmount-not-mounted", Level::Info),
        Err(UnmountError::NotSubst) => Outcome::new("toast-unmount-not-subst", Level::Warning),
        Err(UnmountError::InvalidLetter(_) | UnmountError::Os(_)) => {
            Outcome::new("toast-unmount-failed", Level::Error)
        }
    }
}

/// Turns a wording key into the body (`fl!` takes only literal keys, so, like `eject_message`,
/// each key is written out separately). Only mount completion uses `path`.
fn toast_message(key: &str, drive: &str, path: &str) -> String {
    match key {
        "toast-mount-done" => crate::fl!("toast-mount-done", drive = drive, path = path),
        "toast-mount-in-use" => crate::fl!("toast-mount-in-use", drive = drive),
        "toast-mount-failed" => crate::fl!("toast-mount-failed", drive = drive),
        "toast-unmount-done" => crate::fl!("toast-unmount-done", drive = drive),
        "toast-unmount-not-mounted" => crate::fl!("toast-unmount-not-mounted", drive = drive),
        "toast-unmount-not-subst" => crate::fl!("toast-unmount-not-subst", drive = drive),
        _ => crate::fl!("toast-unmount-failed", drive = drive),
    }
}

/// Resolves the id chosen in the letter-band menu to the letter to mount (shared by the popup and
/// the file list's right-click).
///
/// The id mirrors the letter itself, so even if it drifts from the list at the time of opening it
/// does not turn into a different letter. Even so, **a letter not in the listed set is treated as
/// not chosen** (outside the band, the 0 of a disabled item, and a letter inside the band that was
/// not listed) — no route is left that mounts a letter that was not listed.
pub(crate) fn chosen_mount_letter(cmd: usize, letters: &[char]) -> Option<char> {
    menu::mount_letter_of_cmd(cmd).filter(|c| letters.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_mount_letter_only_resolves_listed_letters() {
        let listed = ['M', 'Z'];
        let id = |c| menu::mount_letter_cmd_id(c).unwrap();
        assert_eq!(chosen_mount_letter(id('M'), &listed), Some('M'));
        assert_eq!(chosen_mount_letter(id('Z'), &listed), Some('Z'));
        assert_eq!(
            chosen_mount_letter(id('N'), &listed),
            None,
            "a letter that was not listed"
        );
        assert_eq!(
            chosen_mount_letter(0, &listed),
            None,
            "a disabled item / cancel"
        );
        assert_eq!(chosen_mount_letter(menu::IDM_MOUNT_AS_DRIVE, &listed), None);
    }

    /// The wording and severity per result. Making "in use" a failure (error) would present a
    /// situation the user's own action can fix as abnormal. "Not mounted" is already the desired
    /// state, so info.
    #[test]
    fn outcomes_map_to_their_toasts() {
        let check = |outcome: Outcome, key: &str, level: Level| {
            assert_eq!(outcome.message_key(), key);
            assert_eq!(outcome.level, level, "{key}");
        };
        check(mount_outcome(&Ok(())), "toast-mount-done", Level::Success);
        check(
            mount_outcome(&Err(MountError::LetterInUse('M'))),
            "toast-mount-in-use",
            Level::Warning,
        );
        check(
            mount_outcome(&Err(MountError::InvalidLetter('1'))),
            "toast-mount-failed",
            Level::Error,
        );
        check(
            unmount_outcome(&Ok(())),
            "toast-unmount-done",
            Level::Success,
        );
        check(
            unmount_outcome(&Err(UnmountError::NotMounted)),
            "toast-unmount-not-mounted",
            Level::Info,
        );
        check(
            unmount_outcome(&Err(UnmountError::NotSubst)),
            "toast-unmount-not-subst",
            Level::Warning,
        );
        check(
            unmount_outcome(&Err(UnmountError::InvalidLetter('1'))),
            "toast-unmount-failed",
            Level::Error,
        );
    }
}
