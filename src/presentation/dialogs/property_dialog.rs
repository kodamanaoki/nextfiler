use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTO3STATE, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// The state values of a three-state check box (BM_GETCHECK / BM_SETCHECK).
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;
const BST_INDETERMINATE: usize = 2;

/// The result of the bulk attribute change dialog (#939).
///
/// Each attribute bit of the three-state check boxes, sorted into the set to apply (`set_mask`)
/// and the set to clear (`clear_mask`). An attribute in the indeterminate state (leave unchanged)
/// is in neither mask. For the current attributes `a` of each target, the caller applies
/// `(a | set_mask) & !clear_mask` as the new attributes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttributeChange {
    pub set_mask: u32,
    pub clear_mask: u32,
}

impl AttributeChange {
    /// Whether no change at all is specified (every attribute is "leave unchanged").
    pub fn is_empty(&self) -> bool {
        self.set_mask == 0 && self.clear_mask == 0
    }

    /// Aligns the mutual exclusion of compression and encryption (#1464).
    ///
    /// NTFS cannot apply both at the same time, so when one is set the other is made **clear**.
    /// If it were left as "leave unchanged", the new attributes for an item that is already
    /// encrypted and gets compression would be `C | E`, and the FS side
    /// (`ntfs_attributes::plan_steps`) would refuse that item. The dialog's display is linked by
    /// the same rule, but only a result that has passed through this function is returned (it does
    /// not rely on the display link). A specification that sets both cannot be made on the
    /// display, but if one arrives, encryption wins (the compression side is forced to clear).
    pub fn exclusive(mut self) -> Self {
        let c = FILE_ATTRIBUTE_COMPRESSED.0;
        let e = FILE_ATTRIBUTE_ENCRYPTED.0;
        if self.set_mask & e != 0 {
            self.set_mask &= !c;
            self.clear_mask |= c;
        } else if self.set_mask & c != 0 {
            self.clear_mask |= e;
        }
        self
    }
}

// Layout constants (based on 96 DPI)
const DIALOG_CLIENT_WIDTH: i32 = 304;
const MARGIN_LEFT: i32 = 20;
const CHECKBOX_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - 12;
const CHECKBOX_HEIGHT: i32 = 25;
const CHECKBOX_Y0: i32 = 20;
const CHECKBOX_SPACING: i32 = 32; // CHECKBOX_HEIGHT(25) + gap(7)
const BUTTON_AREA_TOP: i32 = checkbox_y(CHECKBOX_IDS.len() - 1) + CHECKBOX_HEIGHT + 12; // 249
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 261
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 303

const ID_CHK_READONLY: i32 = 101;
const ID_CHK_HIDDEN: i32 = 102;
const ID_CHK_SYSTEM: i32 = 103;
const ID_CHK_ARCHIVE: i32 = 104;
const ID_CHK_NOT_INDEXED: i32 = 105;
const ID_CHK_COMPRESSED: i32 = 106;
const ID_CHK_ENCRYPTED: i32 = 107;

/// The order (from the top). The position is decided from the index by [`checkbox_y`], so the
/// layout at creation and at a DPI change do not keep separate tables.
const CHECKBOX_IDS: [i32; 7] = [
    ID_CHK_READONLY,
    ID_CHK_HIDDEN,
    ID_CHK_SYSTEM,
    ID_CHK_ARCHIVE,
    ID_CHK_NOT_INDEXED,
    ID_CHK_COMPRESSED,
    ID_CHK_ENCRYPTED,
];

/// The top edge of `CHECKBOX_IDS[index]` (based on 96 DPI).
const fn checkbox_y(index: usize) -> i32 {
    CHECKBOX_Y0 + CHECKBOX_SPACING * index as i32
}

/// The attribute bit each check box is responsible for.
fn attr_of(id: i32) -> u32 {
    match id {
        ID_CHK_READONLY => FILE_ATTRIBUTE_READONLY.0,
        ID_CHK_HIDDEN => FILE_ATTRIBUTE_HIDDEN.0,
        ID_CHK_SYSTEM => FILE_ATTRIBUTE_SYSTEM.0,
        ID_CHK_ARCHIVE => FILE_ATTRIBUTE_ARCHIVE.0,
        ID_CHK_NOT_INDEXED => FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0,
        ID_CHK_COMPRESSED => FILE_ATTRIBUTE_COMPRESSED.0,
        _ => FILE_ATTRIBUTE_ENCRYPTED.0,
    }
}

/// The partner of compression and encryption (for the exclusion link, #1464). `None` for the rest.
fn exclusive_partner(id: i32) -> Option<i32> {
    match id {
        ID_CHK_COMPRESSED => Some(ID_CHK_ENCRYPTED),
        ID_CHK_ENCRYPTED => Some(ID_CHK_COMPRESSED),
        _ => None,
    }
}

/// The held value for when the link of compression and encryption forced the partner to "clear"
/// (#1464).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForcedPartner {
    /// The ID of the forced side (the partner).
    id: i32,
    /// The state before it was forced (`BST_*`).
    previous: usize,
}

/// Decides the link right after either compression or encryption (`id`) is clicked (a pure
/// function, #1464).
///
/// - When `id` becomes "set", the partner is forced to "clear" and the state before it was forced
///   is held.
/// - When `id` stops being "set", the partner this side forced is **restored** to the held state.
///   If it were not restored, merely setting compression once and then backing out would leave
///   encryption at "clear", and OK would decrypt an already encrypted item — although the user
///   never touched encryption.
/// - If the user touches the forced side themselves, the held value is dropped (that choice wins
///   from then on).
///
/// Returns `(the new held value, the state to set on the partner)`. The latter is `None` when the
/// partner is not changed.
fn exclusive_transition(
    forced: Option<ForcedPartner>,
    id: i32,
    id_state: usize,
    partner: i32,
    partner_state: usize,
) -> (Option<ForcedPartner>, Option<usize>) {
    let forced = forced.filter(|f| f.id != id);
    if id_state == BST_CHECKED {
        let previous = match forced {
            // The held value of a partner that is already forced is carried over as the state
            // before it was first forced.
            Some(f) if f.id == partner => f.previous,
            _ => partner_state,
        };
        return (
            Some(ForcedPartner {
                id: partner,
                previous,
            }),
            Some(BST_UNCHECKED),
        );
    }
    match forced {
        Some(f) if f.id == partner => (None, Some(f.previous)),
        other => (other, None),
    }
}

fn label_of(id: i32) -> String {
    match id {
        ID_CHK_READONLY => crate::fl!("dialog-property-readonly"),
        ID_CHK_HIDDEN => crate::fl!("dialog-property-hidden"),
        ID_CHK_SYSTEM => crate::fl!("dialog-property-system"),
        ID_CHK_ARCHIVE => crate::fl!("dialog-property-archive"),
        ID_CHK_NOT_INDEXED => crate::fl!("dialog-property-not-indexed"),
        ID_CHK_COMPRESSED => crate::fl!("dialog-property-compressed"),
        _ => crate::fl!("dialog-property-encrypted"),
    }
}

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

struct DialogState {
    window: HWND,
    result: Option<AttributeChange>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    /// The held value of the partner forced by the compression / encryption link
    /// ([`exclusive_transition`]).
    forced: Option<ForcedPartner>,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        for (index, id) in CHECKBOX_IDS.iter().enumerate() {
            // Three-state check boxes (set / clear / leave unchanged). For a bulk change of several
            // selected items, the initial state is indeterminate (leave unchanged), so that only
            // the attributes the user touched are changed (#939).
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&label_of(*id))
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTO3STATE as u32))
                .rect(
                    MARGIN_LEFT,
                    checkbox_y(index),
                    CHECKBOX_WIDTH,
                    CHECKBOX_HEIGHT,
                )
                .id(*id)
                .build()?;
        }

        // OK/Cancel buttons (right-aligned)
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_ok,
            s(BUTTON_Y, dpi),
            x_cancel,
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &CHECKBOX_IDS, h_font);

        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;

        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("{}", e);
            return LRESULT(-1);
        }

        // Initialize every check box to indeterminate (leave unchanged).
        for id in CHECKBOX_IDS {
            if let Ok(chk) = unsafe { GetDlgItem(Some(window), id) } {
                unsafe {
                    SendMessageW(
                        chk,
                        BM_SETCHECK,
                        Some(WPARAM(BST_INDETERMINATE)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }

        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        if let Some(partner) = exclusive_partner(id) {
            // Compression and encryption cannot be applied at the same time. When one becomes
            // "set", force the partner to "clear", and restore it when that is backed out (#1464,
            // [`exclusive_transition`]). This only aligns the display; the result is aligned by
            // `AttributeChange::exclusive` at OK.
            let state_of = |ctrl_id: i32| {
                unsafe { GetDlgItem(Some(window), ctrl_id) }
                    .map(|chk| unsafe { SendMessageW(chk, BM_GETCHECK, None, None).0 } as usize)
            };
            let (Ok(id_state), Ok(partner_state)) = (state_of(id), state_of(partner)) else {
                return LRESULT(0);
            };
            let (forced, set_partner) =
                exclusive_transition(self.forced, id, id_state, partner, partner_state);
            self.forced = forced;
            if let Some(new_state) = set_partner
                && let Ok(other) = unsafe { GetDlgItem(Some(window), partner) }
            {
                unsafe {
                    SendMessageW(other, BM_SETCHECK, Some(WPARAM(new_state)), Some(LPARAM(0)));
                }
            }
            return LRESULT(0);
        }
        if id == const_id::ID_OK {
            let mut change = AttributeChange::default();
            for chk_id in CHECKBOX_IDS {
                let Ok(chk) = (unsafe { GetDlgItem(Some(window), chk_id) }) else {
                    continue;
                };
                let state = unsafe { SendMessageW(chk, BM_GETCHECK, None, None).0 } as usize;
                let attr = attr_of(chk_id);
                match state {
                    BST_CHECKED => change.set_mask |= attr,
                    BST_UNCHECKED => change.clear_mask |= attr,
                    _ => {} // BST_INDETERMINATE: leave unchanged
                }
            }
            self.result = Some(change.exclusive());
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            self.result = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids = CHECKBOX_IDS.to_vec();
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        unsafe {
            for (index, ctrl_id) in CHECKBOX_IDS.into_iter().enumerate() {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(checkbox_y(index), dpi),
                        s(CHECKBOX_WIDTH, dpi),
                        s(CHECKBOX_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct PropertyDialog {
    parent: HWND,
}

impl PropertyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the bulk attribute change dialog (#939).
    ///
    /// `target_label` is the name of the target shown in the title (the real name for a single
    /// item, "N items" etc. for several). Each attribute is three-state (set / clear / leave
    /// unchanged), and the initial state is "leave unchanged". The return value is the set / clear
    /// masks ([`AttributeChange`]) on OK, and `None` on Cancel.
    pub fn show(
        &self,
        target_label: &str,
        h_font: HFONT,
    ) -> anyhow::Result<Option<AttributeChange>> {
        let class_name = w!("NextFilerPropertyDialog");
        let title_str = crate::fl!("dialog-property-title", filename = target_label);

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            result: None,
            h_font,
            owned_font: None,
            dpi,
            forced: None,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title: &title_str,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: u32 = FILE_ATTRIBUTE_COMPRESSED.0;
    const E: u32 = FILE_ATTRIBUTE_ENCRYPTED.0;
    const H: u32 = FILE_ATTRIBUTE_HIDDEN.0;

    fn change(set_mask: u32, clear_mask: u32) -> AttributeChange {
        AttributeChange {
            set_mask,
            clear_mask,
        }
    }

    /// Setting compression comes with clearing encryption. Fails when the new attributes for an
    /// already encrypted item that gets compression become `C | E` and the FS side refuses them.
    #[test]
    fn attribute_change_exclusive_compress_clears_encrypt() {
        assert_eq!(change(C, 0).exclusive(), change(C, E));
    }

    #[test]
    fn attribute_change_exclusive_encrypt_clears_compress() {
        assert_eq!(change(E, 0).exclusive(), change(E, C));
        // If setting both arrives, encryption wins.
        assert_eq!(change(C | E, 0).exclusive(), change(E, C));
    }

    /// A change that does not set C / E is left alone (clearing only, other attributes only).
    #[test]
    fn attribute_change_exclusive_leaves_others_untouched() {
        for c in [
            change(H, 0),
            change(0, C),
            change(0, E),
            change(0, C | E),
            change(0, 0),
        ] {
            assert_eq!(c.exclusive(), c);
        }
    }

    /// The display link exists only between C and E.
    #[test]
    fn exclusive_partner_pairs_only_compress_and_encrypt() {
        assert_eq!(exclusive_partner(ID_CHK_COMPRESSED), Some(ID_CHK_ENCRYPTED));
        assert_eq!(exclusive_partner(ID_CHK_ENCRYPTED), Some(ID_CHK_COMPRESSED));
        for id in CHECKBOX_IDS {
            if id != ID_CHK_COMPRESSED && id != ID_CHK_ENCRYPTED {
                assert_eq!(exclusive_partner(id), None, "id {id}");
            }
        }
    }

    const IND: usize = BST_INDETERMINATE;
    const ON: usize = BST_CHECKED;
    const OFF: usize = BST_UNCHECKED;
    const CMP: i32 = ID_CHK_COMPRESSED;
    const ENC: i32 = ID_CHK_ENCRYPTED;

    /// Set compression → force the partner to clear and hold its state → back out (indeterminate)
    /// and the partner returns to what it was. Without the restore, merely trying compression
    /// would leave encryption at "clear", and OK would decrypt an already encrypted item.
    #[test]
    fn exclusive_transition_restores_partner_when_withdrawn() {
        let (forced, set) = exclusive_transition(None, CMP, ON, ENC, IND);
        assert_eq!(set, Some(OFF));
        assert_eq!(
            forced,
            Some(ForcedPartner {
                id: ENC,
                previous: IND
            })
        );
        let (forced, set) = exclusive_transition(forced, CMP, IND, ENC, OFF);
        assert_eq!(
            set,
            Some(IND),
            "returns to the \"leave unchanged\" from before it was forced"
        );
        assert_eq!(forced, None);
    }

    /// If the user touches the forced side themselves, that choice wins and it is not restored
    /// from then on.
    #[test]
    fn exclusive_transition_forgets_when_partner_touched() {
        let (forced, _) = exclusive_transition(None, CMP, ON, ENC, IND);
        // The user sets encryption (the forced side) → compression is forced to clear, and the
        // held value moves to the compression side.
        let (forced, set) = exclusive_transition(forced, ENC, ON, CMP, ON);
        assert_eq!(set, Some(OFF));
        assert_eq!(
            forced,
            Some(ForcedPartner {
                id: CMP,
                previous: ON
            })
        );
        // Backing out of encryption returns compression to the "set" it had just before.
        let (forced, set) = exclusive_transition(forced, ENC, IND, CMP, OFF);
        assert_eq!(set, Some(ON));
        assert_eq!(forced, None);
    }

    /// A click to a state other than "set" does not touch a partner that was not forced.
    #[test]
    fn exclusive_transition_leaves_untouched_partner() {
        assert_eq!(exclusive_transition(None, CMP, OFF, ENC, IND), (None, None));
        assert_eq!(exclusive_transition(None, ENC, IND, CMP, ON), (None, None));
    }

    /// The seven check boxes are responsible for separate attribute bits (mixing them up would
    /// rewrite another attribute).
    #[test]
    fn checkbox_attributes_are_distinct() {
        let mut seen = 0u32;
        for id in CHECKBOX_IDS {
            let a = attr_of(id);
            assert_eq!(a.count_ones(), 1, "id {id}");
            assert_eq!(seen & a, 0, "id {id} is duplicated");
            seen |= a;
        }
    }
}
