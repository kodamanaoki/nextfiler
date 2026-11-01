//! The description text shown beside the cursor during a drag (`CFSTR_DROPDESCRIPTION`, #1431).
//!
//! The same mechanism as the "Move to dstA" that Explorer shows over a folder. When the drop target
//! does `SetData` of a `DROPDESCRIPTION` on the `IDataObject` being dragged, the shell that draws
//! the drag image (`IDropTargetHelper`) shows the wording beside the cursor.
//!
//! At first it was shown only on the folder bar (the buttons of a short bar are covered by the
//! shell's drag image, so the highlight of the button being pointed at could not be seen; confirmed
//! on a real machine). #2745 extended it to the tab bar, the list and the tree. Every surface goes
//! through the same receiver ([`ExternalDropTarget`]), and the destination name and the kind of
//! wording are decided by [`DropLabel`] (`FileOperationController::drop_label_at`).
//!
//! # Conditions for it to appear (confirmed on a real machine)
//!
//! - While a description is shown, the window of the drag image is notified to redraw on every
//!   `DragOver` ([`post_update`]). Writing it, or notifying once right after rewriting it, is not
//!   enough for it to appear.
//! - The drag source allows description text (`DSH_ALLOWDROPDESCRIPTIONTEXT`). Explorer sets it.
//!   NextFiler's own drag sets it in `drag_source::run_file_drag` — as a result, when dragging from
//!   NextFiler to the **outside** (Explorer, the desktop), the description the other side writes
//!   ("Move to: …" and the like) now also appears (the same look as a drag between Explorer
//!   windows).
//! - **It does not appear in a virtual drag that originates in the cloud or an archive (#597,
//!   `run_virtual_file_drag`).** It does not create the drag image itself (it calls `DoDragDrop`
//!   without an image), and its own data object receives `SetData` and discards it. The description
//!   is drawn by the window of the drag image, so it cannot be shown for a drag without an image.
//!
//! [`ExternalDropTarget`]: super::external_drop_target::ExternalDropTarget

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{GlobalFree, HWND};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::{
    DROPDESCRIPTION, DROPIMAGE_COPY, DROPIMAGE_INVALID, DROPIMAGE_LINK, DROPIMAGE_MOVE,
    DROPIMAGETYPE,
};
use windows::core::w;

use crate::presentation::components::specs::{DropEffectKind, DropLabel};

/// The image kind, the wording and the insert (the name that goes into `%1`) for dropping onto the
/// destination `label` with the effect `kind`.
///
/// A transfer ([`DropLabel::Into`]) reads "Move / Copy / Create shortcut" per effect. Tag
/// assignment (#1770) and reordering (#1899) are not transfers, so they do not use the effect
/// wording — the reorder cursor is a move, but writing "Move to …" would read as moving what the
/// pin refers to.
pub(crate) fn description_for(
    label: &DropLabel,
    kind: DropEffectKind,
) -> (DROPIMAGETYPE, String, String) {
    match label {
        DropLabel::Into(name) => {
            let (image, message) = match kind {
                DropEffectKind::Move => (DROPIMAGE_MOVE, crate::fl!("drop-desc-move")),
                DropEffectKind::Link => (DROPIMAGE_LINK, crate::fl!("drop-desc-link")),
                DropEffectKind::Copy | DropEffectKind::Default => {
                    (DROPIMAGE_COPY, crate::fl!("drop-desc-copy"))
                }
            };
            (image, message, name.clone())
        }
        DropLabel::AssignTag(name) => (DROPIMAGE_LINK, crate::fl!("drop-desc-tag"), name.clone()),
        DropLabel::Reorder => (
            DROPIMAGE_MOVE,
            crate::fl!("drop-desc-reorder"),
            String::new(),
        ),
    }
}

/// Puts the description "dropping onto the destination `label` with the effect `kind`" on the data.
pub(crate) fn set(data: &IDataObject, label: &DropLabel, kind: DropEffectKind) -> bool {
    let (image, message, insert) = description_for(label, kind);
    write(data, image, &message, &insert)
}

/// Removes the description (returns to the shell's default display). For when the pointer left the
/// button, or the drag left or ended.
pub(crate) fn clear(data: &IDataObject) -> bool {
    write(data, DROPIMAGE_INVALID, "", "")
}

/// Packs the text as UTF-16 into `dst` (a length that fits including the terminating NUL). What
/// overflows is cut. It does not cut in the middle of a surrogate pair (if only a high surrogate
/// were left at the end, an invalid character would appear).
fn copy_wide(dst: &mut [u16; 260], text: &str) {
    let mut wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    if text.encode_utf16().count() > wide.len()
        && wide.last().is_some_and(|&u| (0xD800..0xDC00).contains(&u))
    {
        wide.pop();
    }
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

fn write(data: &IDataObject, image: DROPIMAGETYPE, message: &str, insert: &str) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(w!("DropDescription")) } as u16;
    if cf == 0 {
        return false;
    }
    // `DROPDESCRIPTION` is packed (1-byte alignment), so build it by value without making
    // references to its fields.
    let mut sz_message = [0u16; 260];
    let mut sz_insert = [0u16; 260];
    copy_wide(&mut sz_message, message);
    copy_wide(&mut sz_insert, insert);
    let desc = DROPDESCRIPTION {
        r#type: image,
        szMessage: sz_message,
        szInsert: sz_insert,
    };

    let size = std::mem::size_of::<DROPDESCRIPTION>();
    let Ok(hglobal) = (unsafe { GlobalAlloc(GHND, size) }) else {
        return false;
    };
    unsafe {
        let p = GlobalLock(hglobal) as *mut DROPDESCRIPTION;
        if p.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }
        p.write(desc);
        let _ = GlobalUnlock(hglobal);
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // fRelease = TRUE: on success the data object frees hGlobal (the same practice as
    // clipboard.rs).
    let ok = unsafe { data.SetData(&fmt, &medium, true) }.is_ok();
    if !ok {
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }
    true
}

/// The window that draws the drag image (the shell puts it as a `DWORD` in the `DragWindow` format
/// of the data). `None` for a drag without an image. The data may be a cross-process proxy, so the
/// caller looks it up only once per drag and notes it.
pub(crate) fn drag_window(data: &IDataObject) -> Option<HWND> {
    use windows::Win32::System::Ole::ReleaseStgMedium;

    let cf = unsafe { RegisterClipboardFormatW(w!("DragWindow")) } as u16;
    if cf == 0 {
        return None;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let hglobal = medium.u.hGlobal;
        let p = GlobalLock(hglobal) as *const u32;
        let hwnd = if p.is_null() {
            None
        } else {
            let v = p.read_unaligned();
            let _ = GlobalUnlock(hglobal);
            Some(HWND(v as usize as *mut _))
        };
        ReleaseStgMedium(&mut medium);
        hwnd.filter(|h| !h.is_invalid())
    }
}

/// Notifies the drag image window `window` to redraw (`DDWM_UPDATEWINDOW` = `WM_USER + 3`. An
/// undocumented constant of shlobj, the same value as DragDropLib and others).
///
/// **While a description is shown, send it on every `DragOver`** (confirmed on a real machine). If
/// it is sent only once right after rewriting, the shell rebuilds the display in the following
/// `IDropTargetHelper::DragOver` and drops the description, and it stays hidden until the next
/// rewrite. The same holds after it is removed, so once the caller has written at all in that drag
/// it keeps sending (#2745). It is a single post, so even every time is light (the heavy `SetData`
/// happens only when the description changes).
pub(crate) fn post_update(window: HWND) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_USER};
    const DDWM_UPDATEWINDOW: u32 = WM_USER + 3;
    unsafe {
        let _ = PostMessageW(Some(window), DDWM_UPDATEWINDOW, WPARAM(0), LPARAM(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_effect_has_its_own_image_and_names_the_destination() {
        crate::tests::i18n::init_i18n();
        let into = DropLabel::Into("dstA".into());
        for (kind, image) in [
            (DropEffectKind::Move, DROPIMAGE_MOVE),
            (DropEffectKind::Copy, DROPIMAGE_COPY),
            (DropEffectKind::Link, DROPIMAGE_LINK),
        ] {
            let (got, message, insert) = description_for(&into, kind);
            assert_eq!(got, image, "{kind:?}");
            assert!(
                message.contains("%1"),
                "{kind:?}: no insert point for the destination: {message}"
            );
            assert_eq!(insert, "dstA");
        }
    }

    /// Tag assignment (#1770) and reordering (#1899) are not transfers. They do not reuse the
    /// wording of the effect (Link for assignment, Move for reordering) and each gets its own
    /// wording.
    ///
    /// **Fails when**: an implementation shows "Move to …" for reordering, or "Create shortcut in
    /// …" for a tag node.
    #[test]
    fn tag_assignment_and_reorder_do_not_read_as_transfers() {
        crate::tests::i18n::init_i18n();
        let (image, message, insert) =
            description_for(&DropLabel::AssignTag("仕事".into()), DropEffectKind::Link);
        assert_eq!(image, DROPIMAGE_LINK);
        assert_eq!(message, crate::fl!("drop-desc-tag"));
        assert!(
            message.contains("%1"),
            "no insert point for the tag name: {message}"
        );
        assert_eq!(insert, "仕事");

        let (image, message, insert) = description_for(&DropLabel::Reorder, DropEffectKind::Move);
        assert_eq!(image, DROPIMAGE_MOVE);
        assert_eq!(message, crate::fl!("drop-desc-reorder"));
        assert_ne!(message, crate::fl!("drop-desc-move"));
        assert_eq!(insert, "");
    }

    #[test]
    fn long_text_is_truncated_with_a_terminator() {
        let mut buf = [0xFFFFu16; 260];
        copy_wide(&mut buf, &"あ".repeat(400));
        assert_eq!(buf[259], 0, "the terminating NUL fits");
        assert_eq!(buf[258], "あ".encode_utf16().next().unwrap());
    }

    #[test]
    fn truncation_does_not_split_a_surrogate_pair() {
        // An emoji (2 units) after 258 units of `あ`. Cutting at 259 units leaves only the high
        // surrogate.
        let text = format!("{}😀", "あ".repeat(258));
        let mut buf = [0xFFFFu16; 260];
        copy_wide(&mut buf, &text);
        assert_eq!(
            buf[258], 0,
            "the emoji is dropped whole, leaving no half of the pair"
        );
        assert_eq!(buf[257], "あ".encode_utf16().next().unwrap());
    }

    /// Writes to a shell-made data object and reads it back. Checks how the packed
    /// `DROPDESCRIPTION` is laid out (kind, wording, insert) and that `clear` writes
    /// `DROPIMAGE_INVALID`. The write succeeds even for data without a drag image window
    /// (`DragWindow`) (the redraw does nothing).
    #[test]
    fn written_description_reads_back() {
        crate::tests::i18n::init_i18n();
        use windows::Win32::System::Ole::ReleaseStgMedium;
        use windows::Win32::UI::Shell::SHCreateDataObject;

        let _com = crate::infrastructure::com_scope::ComScope::new();
        let data: IDataObject =
            unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }.expect("data object");
        let read = |data: &IDataObject| -> (DROPIMAGETYPE, String, String) {
            let cf = unsafe { RegisterClipboardFormatW(w!("DropDescription")) } as u16;
            let fmt = FORMATETC {
                cfFormat: cf,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            unsafe {
                let mut medium = data.GetData(&fmt).expect("the written format can be read");
                let p = GlobalLock(medium.u.hGlobal) as *const DROPDESCRIPTION;
                let d = p.read_unaligned();
                let _ = GlobalUnlock(medium.u.hGlobal);
                ReleaseStgMedium(&mut medium);
                let text = |w: [u16; 260]| {
                    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                    String::from_utf16_lossy(&w[..end])
                };
                let (ty, msg, ins) = (d.r#type, d.szMessage, d.szInsert);
                (ty, text(msg), text(ins))
            }
        };

        let label = DropLabel::Into("宛先B".into());
        assert!(set(&data, &label, DropEffectKind::Move));
        let (ty, message, insert) = read(&data);
        assert_eq!(ty, DROPIMAGE_MOVE);
        assert_eq!(message, description_for(&label, DropEffectKind::Move).1);
        assert_eq!(insert, "宛先B");

        assert!(clear(&data));
        let (ty, message, insert) = read(&data);
        assert_eq!(
            ty, DROPIMAGE_INVALID,
            "clear returns to the shell's default display"
        );
        assert_eq!((message.as_str(), insert.as_str()), ("", ""));
    }
}
