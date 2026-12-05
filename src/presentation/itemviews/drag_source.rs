//! Drags from NextFiler to the outside (Explorer, etc.) or to the other pane (#589, #590).
//!
//! Takes the **shell-made `IDataObject`** of the selected files from the `IShellFolder` of the drag
//! source (the current directory of the active pane) (`GetUIObjectOf`) and starts the drag with
//! `SHDoDragDrop`. A shell-made data object behaves exactly like Explorer's (`CF_HDROP` / `Shell
//! IDList Array` / the drag image protocol), so the OS-standard drag image from `IDropTargetHelper`
//! (a translucent ghost of the icon plus the file name) is drawn correctly even across switches of
//! the drop target view (to the other pane, re-entering from outside a view).
//!
//! The continue decision and the feedback are delegated to the OS defaults by [`FileDropSource`]
//! (`IDropSource`). From the `DROPEFFECT` returned by `SHDoDragDrop` and the optimized move
//! notification (`CFSTR_PERFORMEDDROPEFFECT`), it returns whether the source files should be
//! deleted when a move completes (`true`).
//!
//! This module (the shell-made `IDataObject` / `CF_HDROP`) is limited to the local FS (guaranteed
//! by the caller, `drag_source_local_paths`). Non-local sources such as cloud / archives handle
//! external and internal drops with their own lazily rendered `IDataObject`
//! ([`super::virtual_data_object`], #597).
//!
//! A drop onto the inside (NextFiler's own views) is handled by the `IDropTarget` registered in
//! Phase 2 (#588), which returns `DROPEFFECT_COPY` even for a move, so it does not double up with
//! this module's source deletion (the move decision).

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, S_OK,
};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource,
    IDropSource_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHDoDragDrop;
use windows::core::{BOOL, HRESULT, implement, w};

/// An `IDropSource` that delegates the continue decision and the feedback to the OS defaults.
/// `release_mask` is the button whose release confirms the drop (left drag = `MK_LBUTTON` / right
/// drag = `MK_RBUTTON`, #590).
///
/// It is left agile (the `#[implement]` default): only the drag loop of `DoDragDrop` /
/// `SHDoDragDrop` calls it, on the thread that started the drag, and it is never handed to another
/// process. #3365 measured every call of a local and a virtual drag to Explorer arriving on the UI
/// thread. Its only state is a `u32`.
#[implement(IDropSource)]
struct FileDropSource {
    release_mask: u32,
}

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & self.release_mask == 0 {
            // The drop is confirmed when the starting button (left or right) is released.
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        // The cursor (copy / move / forbidden) and the drag image are left to the OS / shell
        // helper.
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Builds a [`FileDropSource`], which confirms the drop on the release of the starting button (left
/// or right), as an `IDropSource`. The virtual file drag (#597, [`super::virtual_data_object`])
/// shares the same continue decision.
pub(crate) fn make_drop_source(right: bool) -> IDropSource {
    let release_mask = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
    FileDropSource { release_mask }.into()
}

/// Builds a shell-made `IDataObject` from the selected local paths (assumed to be in the same
/// folder) via the `IShellFolder` of their parent folder. `None` on failure. Binding to the parent
/// folder and getting the child PIDLs use [`super::shell_binding::shell_ui_object_of`], shared with
/// the shell context menu (#797).
fn create_shell_data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    unsafe { super::shell_binding::shell_ui_object_of::<IDataObject>(paths) }
}

/// Reads the effect actually performed (`CFSTR_PERFORMEDDROPEFFECT`) that the drop target notified
/// through `SetData`. For an optimized move it is `DROPEFFECT_NONE` (the target has already deleted
/// the source). `None` if it cannot be obtained.
fn read_performed_effect(data: &IDataObject) -> Option<DROPEFFECT> {
    let cf = unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let val = if p.is_null() {
            None
        } else {
            let v = Some(DROPEFFECT(*p));
            let _ = GlobalUnlock(medium.u.hGlobal);
            v
        };
        ReleaseStgMedium(&mut medium);
        val
    }
}

/// Decides "should the source files be deleted because the move completed".
///
/// `performed` is `CFSTR_PERFORMEDDROPEFFECT` (the authoritative route by which the target tells
/// the source the actual result through `SetData`). If present it takes top priority, and only
/// when it is absent does the decision fall back to `returned` (the `DROPEFFECT` returned by
/// `SHDoDragDrop`). It is `true` only for `MOVE` (a normal move = the target has already copied and
/// the source must be deleted). `NONE` (an optimized move = the target has already deleted the
/// source, or a cancel) and `COPY` do not delete (preventing wrongful deletion = data loss). A drop
/// onto the inside (NextFiler) is `false` because the `IDropTarget` returns `COPY`.
///
/// **A drag whose `ok_effects` lacks MOVE deletes nothing, whatever arrives** (#2447). If the drag
/// was started without allowing a move and the source is deleted because of a false MOVE report
/// from a drop target that does not follow the protocol, the gatekeeper (the root of a synced
/// folder cannot be moved, etc.) would be broken on the source side.
fn should_delete_source(
    ok_effects: DROPEFFECT,
    returned: DROPEFFECT,
    performed: Option<DROPEFFECT>,
) -> bool {
    ok_effects.0 & DROPEFFECT_MOVE.0 != 0 && performed.unwrap_or(returned) == DROPEFFECT_MOVE
}

/// Whether the drag "carried something" (#2463). The decision of whether to keep or discard the
/// note of the marks (#1394).
///
/// If `performed` (`CFSTR_PERFORMEDDROPEFFECT`) has arrived, it counts as a transfer even when the
/// value is `NONE` (in an optimized move the drop target has already deleted the source and
/// notifies `NONE`). A returned `NONE` with no `performed` either means Esc, no drop target, or a
/// drop target that did not accept (including a cancel of the right-click menu of our own drop
/// target), and nothing was carried. Both the local route ([`run_file_drag`]) and the virtual
/// drag ([`super::virtual_data_object`]) go through here.
///
/// **`performed = NONE` can also arrive on a cancel** (as the doc of [`should_delete_source`]
/// says). It cannot be told apart from an optimized move, so it falls to the keep side (the same as
/// before #2463) — falling to the discard side by mistake would erase the note of an operation that
/// actually carried something.
pub(crate) fn drag_transferred(returned: DROPEFFECT, performed: Option<DROPEFFECT>) -> bool {
    returned != DROPEFFECT_NONE || performed.is_some()
}

/// The result of [`run_file_drag`].
#[derive(Debug, PartialEq)]
pub struct FileDragOutcome {
    /// Whether the source files should be deleted because the move completed (decided by
    /// [`should_delete_source`]).
    pub delete_source: bool,
    /// Whether the drag carried something (decided by [`drag_transferred`]).
    pub transferred: bool,
}

/// The `dwOKEffects` of a file drag (#2447). Shared by the local (`CF_HDROP`) and virtual drags
/// (#597). If `allow_move` is false (a source that cannot be moved, such as the root of a synced
/// folder), only copy and link are allowed. The drop target (both Explorer and our own
/// `ExternalDropTarget`) narrows the effect with this permission, so the default becomes copy and a
/// Shift move becomes impossible.
///
/// **Link is always included** (a drop onto a tag node answers with `DROPEFFECT_LINK`, #1770).
/// Move is included because OLE masks the target effect with `dwOKEffects` (without it an internal
/// move becomes NONE).
pub fn file_drag_ok_effects(allow_move: bool) -> DROPEFFECT {
    if allow_move {
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    }
}

/// Makes the drop description that the drop target writes (the "Move to dstA" next to the cursor,
/// #1431) show in the drag image.
///
/// The description text is drawn only when the drag source initializes the drag image after setting
/// `IDragSourceHelper2::SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT)` (Explorer does so). If
/// `SHDoDragDrop` is left to prepare the image, this flag is not set, so the same
/// `InitializeFromWindow` that `SHDoDragDrop` does internally (the same window, the same data) is
/// done first, with the flag. If the data already carries an image, `SHDoDragDrop` does not rebuild
/// it. Even on failure `SHDoDragDrop` builds the image as before (only the description text does
/// not appear), so the result is discarded.
///
/// **The look of drags to the outside changes too.** This flag works for any drop target, so when
/// dragging from NextFiler to Explorer or the desktop, the description the other side writes ("Move
/// to: …" and the like) also appears below the image (the same as a drag between Explorer windows).
/// The virtual drag (#597) does not go through here.
fn allow_drop_description(hwnd: HWND, data: &IDataObject) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        CLSID_DragDropHelper, DSH_ALLOWDROPDESCRIPTIONTEXT, IDragSourceHelper2,
    };
    unsafe {
        let Ok(helper) = CoCreateInstance::<_, IDragSourceHelper2>(
            &CLSID_DragDropHelper,
            None,
            CLSCTX_INPROC_SERVER,
        ) else {
            return;
        };
        if helper
            .SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT.0 as u32)
            .is_ok()
        {
            let _ = helper.InitializeFromWindow(Some(hwnd), None, data);
        }
    }
}

/// Starts `SHDoDragDrop` for the selected local paths (modal). `ok_effects` is the effects allowed
/// as the drag source ([`file_drag_ok_effects`]).
///
/// The return value is `None` if the drag could not be started (an empty selection, or the
/// shell-made `IDataObject` cannot be built = items with different parent folders are mixed, and so
/// on; the caller falls back to the manual internal D&D), and `Some(`[`FileDragOutcome`]`)` if it
/// started.
pub fn run_file_drag(
    hwnd: HWND,
    paths: &[impl AsRef<Path>],
    right: bool,
    ok_effects: DROPEFFECT,
) -> Option<FileDragOutcome> {
    if paths.is_empty() {
        return None;
    }
    let pathbufs: Vec<PathBuf> = paths.iter().map(|p| p.as_ref().to_path_buf()).collect();
    let data = create_shell_data_object(&pathbufs)?;
    // For a right-button drag, the release of the right button confirms the drop. The drop target
    // shows the menu (copy / move / shortcut) (Explorer for external, and for NextFiler the
    // ExternalDropTarget shows it, #590).
    let source = make_drop_source(right);
    allow_drop_description(hwnd, &data);

    // A failure of `SHDoDragDrop` cannot tell whether it came before or after the drag loop (=
    // whether the user has already finished the drop). If after, starting the manual internal D&D
    // would make two drags from the same gesture, so it does not fall back and returns "started but
    // do not delete" (a cancel is a success HRESULT, on the `Ok` side). Whether anything was
    // transferred cannot be told either (it may be after the drop), so it falls to the "carried"
    // side and keeps the note of the marks without discarding it (#2463).
    let Ok(effect) = (unsafe { SHDoDragDrop(Some(hwnd), &data, &source, ok_effects) }) else {
        return Some(FileDragOutcome {
            delete_source: false,
            transferred: true,
        });
    };

    let performed = read_performed_effect(&data);
    Some(FileDragOutcome {
        delete_source: should_delete_source(ok_effects, effect, performed),
        transferred: drag_transferred(effect, performed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_selection_does_not_start_a_drag() {
        // Even if a drag start request arrives with no selection, it leaves without entering
        // `SHDoDragDrop` (modal). If this were let through, the OS drag loop would start with an
        // empty data object.
        let ok = file_drag_ok_effects(true);
        assert_eq!(
            run_file_drag(HWND::default(), &[] as &[PathBuf], false, ok),
            None
        );
        assert_eq!(
            run_file_drag(HWND::default(), &[] as &[PathBuf], true, ok),
            None
        );
    }

    /// Only an accepted drag counts as a transfer (#2463). **Fails when**: a cancel (NONE, no
    /// performed) is counted as a transfer, or an acceptance (COPY/MOVE/LINK) is counted as a
    /// cancel.
    #[test]
    fn transfer_is_reported_only_when_the_drop_target_accepted() {
        assert!(!drag_transferred(DROPEFFECT_NONE, None));
        for e in [DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_LINK] {
            assert!(drag_transferred(e, None), "{e:?}");
        }
    }

    /// An optimized move is a transfer even when performed is NONE (#2463). **Fails when**:
    /// performed is not looked at (after an optimized move it would go back to the previous
    /// generation).
    #[test]
    fn optimized_move_counts_as_a_transfer() {
        assert!(drag_transferred(DROPEFFECT_NONE, Some(DROPEFFECT_NONE)));
        assert!(drag_transferred(DROPEFFECT_NONE, Some(DROPEFFECT_MOVE)));
    }

    /// A drag with everything allowed. The existing tests of the deletion decision are written on
    /// this premise.
    const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);

    /// A drag from an immovable source (#2447) allows only COPY|LINK. **Fails when**: MOVE gets
    /// mixed in (the drop target can choose the default move), LINK is dropped (the forbidden
    /// cursor appears on a tag node), or MOVE is dropped from a normal drag (OLE masks the internal
    /// move to NONE).
    #[test]
    fn immovable_drag_offers_copy_and_link_only() {
        assert_eq!(
            file_drag_ok_effects(false),
            DROPEFFECT_COPY | DROPEFFECT_LINK
        );
        assert_eq!(file_drag_ok_effects(true), ALL);
    }

    /// A drag started without allowing a move does not delete the source even if the drop target
    /// answers MOVE (in either the returned value or performed) (#2447). **Fails when**: a false
    /// report from a drop target that does not follow the protocol deletes the root of a
    /// synced folder.
    #[test]
    fn source_is_never_deleted_without_move_permission() {
        let copy_link = file_drag_ok_effects(false);
        assert!(!should_delete_source(copy_link, DROPEFFECT_MOVE, None));
        assert!(!should_delete_source(
            copy_link,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_MOVE)
        ));
        assert!(!should_delete_source(
            copy_link,
            DROPEFFECT_COPY,
            Some(DROPEFFECT_MOVE)
        ));
    }

    #[test]
    fn performed_move_deletes_source() {
        // Normal move: the target only copied, so the source side deletes.
        assert!(should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_MOVE)
        ));
    }

    #[test]
    fn optimized_move_does_not_delete_source() {
        // Optimized move (#589): the target has already deleted the source and notifies `NONE`.
        // Even if the returned effect is MOVE, not giving priority to performed leads to a double
        // deletion. If this goes wrong, it "deletes again a file that was supposed to be deleted" =
        // data loss that drags in something else.
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_NONE)
        ));
    }

    #[test]
    fn performed_copy_overrides_returned_move() {
        // performed is more authoritative than the returned effect. If COPY is notified, do not
        // delete.
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_COPY)
        ));
    }

    #[test]
    fn returned_effect_is_used_without_performed() {
        // The fallback for targets that do not return `CFSTR_PERFORMEDDROPEFFECT` (common outside
        // Explorer).
        assert!(should_delete_source(ALL, DROPEFFECT_MOVE, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_COPY, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_LINK, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_NONE, None));
    }

    #[test]
    fn performed_none_wins_over_returned_copy() {
        // Equivalent to a cancel. Nothing is deleted on either route.
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_COPY,
            Some(DROPEFFECT_NONE)
        ));
    }

    /// Calls `QueryContinueDrag`. `buttons` is the buttons being held down (`MK_*`).
    fn query_continue(source: &IDropSource, escape: bool, buttons: u32) -> HRESULT {
        unsafe { source.QueryContinueDrag(escape, MODIFIERKEYS_FLAGS(buttons)) }
    }

    #[test]
    fn escape_cancels_the_drag() {
        // Esc takes top priority even while the button is still held down.
        for right in [false, true] {
            let source = make_drop_source(right);
            let held = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
            assert_eq!(
                query_continue(&source, true, held),
                DRAGDROP_S_CANCEL,
                "right={right}"
            );
        }
    }

    #[test]
    fn left_drag_continues_while_left_button_is_held() {
        let source = make_drop_source(false);
        assert_eq!(query_continue(&source, false, MK_LBUTTON.0), S_OK);
    }

    #[test]
    fn left_drag_drops_when_left_button_is_released() {
        let source = make_drop_source(false);
        assert_eq!(query_continue(&source, false, 0), DRAGDROP_S_DROP);
        // Even if a button other than the starting one (right) is held, the drop is confirmed once
        // the left is released.
        assert_eq!(
            query_continue(&source, false, MK_RBUTTON.0),
            DRAGDROP_S_DROP
        );
    }

    #[test]
    fn right_drag_watches_the_right_button() {
        // A right drag (#590) is confirmed by the release of the right button. It does not continue
        // even if the left is held.
        let source = make_drop_source(true);
        assert_eq!(query_continue(&source, false, MK_RBUTTON.0), S_OK);
        assert_eq!(query_continue(&source, false, 0), DRAGDROP_S_DROP);
        assert_eq!(
            query_continue(&source, false, MK_LBUTTON.0),
            DRAGDROP_S_DROP
        );
    }

    #[test]
    fn feedback_is_delegated_to_the_os() {
        // The cursor and the drag image are left to the OS / shell helper (drawing our own would
        // double up with the ghost of #590).
        let source = make_drop_source(false);
        for effect in [
            DROPEFFECT_NONE,
            DROPEFFECT_COPY,
            DROPEFFECT_MOVE,
            DROPEFFECT_LINK,
        ] {
            assert_eq!(
                unsafe { source.GiveFeedback(effect) },
                DRAGDROP_S_USEDEFAULTCURSORS
            );
        }
    }
}
