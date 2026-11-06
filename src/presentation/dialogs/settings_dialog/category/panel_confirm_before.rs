//! The "Confirmations > Before acting" panel (#1484).
//!
//! Chooses, per kind, whether to show a confirmation before an operation starts. The default
//! behavior for "when an operation key is pressed without marking (checking) anything" was moved
//! to the "When unmarked" panel ([`panel_unmarked`](super::panel_unmarked)) in #2589.
//!
//! **"Confirmations" is a group**, under which the side that **adds** confirmations (here) and the
//! side that **removes** them ([`panel_unattended`](super::panel_unattended), #1448) are lined up.
//! They were not fitted on one panel because the height was not enough, and by lining them up on
//! the same branch the point of #1448, "if the setting that adds and the setting that removes are
//! in different places, the user can find only one of them", is kept.
//!
//! **The order and defaults of the check boxes have a single source, [`ConfirmableOp`].** The
//! initial check is looked up from [`ConfirmableOp::default_enabled`], so the default on the config
//! side (the interpretation of `None`) and the initial display here cannot disagree. **Only the two
//! deletes are on by default** — the confirmation for delete has always been shown, so here they
//! are toggles on the side that removes confirmations.
//!
//! **The destination confirmation (#1403) is a fifth check box outside [`ConfirmableOp`].**
//! `ConfirmableOp` is the kind of the "Yes / No" confirmations at the merge point (four), but the
//! pre-filling of the destination is a separate mechanism (`confirmations.ask_transfer_destination`
//! / [`ConfirmationPolicy::asks_transfer_destination`]), so it is not added to the enumeration, and
//! exactly one is added, fixed, right below the four.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::confirm_policy::{ConfirmableOp, ConfirmationPolicy};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_W, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The control ids are divided into bands per panel (the 1900s are Unattended).
pub const ID_CONFIRM_BEFORE_DESC_LABEL: i32 = 2000;
pub const ID_CONFIRM_BEFORE_CHECK_BASE: i32 = 2001;
pub const ID_CONFIRM_BEFORE_CHECKS_DESC: i32 = 2005;
/// The check box for the pre-confirmation of the destination (#1403). It is outside the sequence
/// of `ConfirmableOp`, so its id band is assigned separately (it does not overlap the four kind
/// checks, but it is not consecutive).
pub const ID_CONFIRM_BEFORE_DEST_PROMPT_CHECK: i32 = 2009;

// The `windows` crate does not export the button style and message constants, so they are defined
// here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The display name of one check box. Looked up from the kind itself, independent of the order.
fn op_label(op: ConfirmableOp) -> String {
    match op {
        ConfirmableOp::Copy => crate::fl!("settings-confirm-before-copy"),
        ConfirmableOp::Move => crate::fl!("settings-confirm-before-move"),
        ConfirmableOp::Delete => crate::fl!("settings-confirm-before-delete"),
        ConfirmableOp::PermanentDelete => crate::fl!("settings-confirm-before-delete-permanent"),
    }
}

// The height of a wrapping label is taken as an integer multiple of [`LABEL_LINE_H`] (20px at
// 96 dpi). **If too little is taken, the overflowing line is silently cut off below the frame**,
// so `label_heights_fit_both_languages` binds the number of rows in both ja and en (the measuring
// instrument of #1384; #1448 looked only at ja and dropped the last word of en).
//
// The height of the panel area is 446px (`layout::BUTTON_AREA_TOP`), and 12px at the bottom is
// left as a margin, so **the contents go up to 434px**. `every_control_fits_inside_the_panel`
// binds it.
//
// [`LABEL_LINE_H`]: crate::presentation::dialogs::layout_constants::LABEL_LINE_H
/// The description is two rows' worth (one row in both ja and en, but **with zero rows of slack it
/// is cut off by one word of the text**).
const DESC: (i32, i32, i32, i32) = (16, 12, CONTENT_W, LABEL_LINE_H * 2);
/// The height and the line pitch of one check box (at 96 dpi). The label is kept to a length that
/// fits on one row (if it wrapped, the point of lining up four would be lost).
const CHECK_HEIGHT: i32 = LABEL_LINE_H;
const CHECK_PITCH: i32 = 22;
const CHECK_FIRST_Y: i32 = 60;
const CHECK_X: i32 = 16;
const CHECK_WIDTH: i32 = CONTENT_W;
/// The note for the check group is four rows' worth (three rows in ja and four in en). It is
/// narrower because the left edge is shifted to the text position of the check boxes. Below the
/// fifth (the pre-confirmation of the destination).
const CHECKS_DESC: (i32, i32, i32, i32) = (34, 174, 442, LABEL_LINE_H * 4);
/// The id of a check box (in the order of the kinds).
fn check_id(index: usize) -> i32 {
    ID_CONFIRM_BEFORE_CHECK_BASE + index as i32
}

/// The rectangle of a check box (in the order of the kinds).
fn check_rect(index: usize) -> (i32, i32, i32, i32) {
    (
        CHECK_X,
        CHECK_FIRST_Y + CHECK_PITCH * index as i32,
        CHECK_WIDTH,
        CHECK_HEIGHT,
    )
}

/// The rectangle of the check box for the pre-confirmation of the destination (#1403). Exactly one
/// is lined up right below `ConfirmableOp::ALL` with the same `CHECK_PITCH`.
fn dest_prompt_rect() -> (i32, i32, i32, i32) {
    check_rect(ConfirmableOp::ALL.len())
}

/// All the ids that applying the font and repositioning touch. **The check boxes are derived from
/// the number of kinds**, so there is no way to forget to add one when a kind is added.
fn all_ids() -> Vec<i32> {
    let mut ids: Vec<i32> = (0..ConfirmableOp::ALL.len()).map(check_id).collect();
    ids.extend([
        ID_CONFIRM_BEFORE_DESC_LABEL,
        ID_CONFIRM_BEFORE_CHECKS_DESC,
        ID_CONFIRM_BEFORE_DEST_PROMPT_CHECK,
    ]);
    ids
}

/// The panel of the "Before acting" confirmation category.
pub struct ConfirmBeforePanel {
    container: HWND,
    /// The check boxes in the order of the kinds.
    checks: Vec<HWND>,
    /// The check box for the pre-confirmation of the destination (#1403). Outside `ConfirmableOp`.
    dest_prompt: HWND,
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is a valid check box held by this panel.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// Creates the controls of the "Before acting" confirmation panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // **The default is resolved in the same single place as on the config side**
    // (`ConfirmationPolicy::from_config`). Writing `unwrap_or(false)` or the like here would leave
    // the default-on of delete unreflected in the panel only.
    let policy = ConfirmationPolicy::from_config(config);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_CONFIRM_BEFORE_DESC_LABEL)
        .build()?;

    let mut checks = Vec::with_capacity(ConfirmableOp::ALL.len());
    for (index, op) in ConfirmableOp::ALL.iter().enumerate() {
        let rect = check_rect(index);
        let check = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&op_label(*op))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
            .rect(rect.0, rect.1, rect.2, rect.3)
            .id(check_id(index))
            .build()?;
        // SAFETY: `check` is a valid check box created just before.
        unsafe {
            let state = if policy.before(*op) {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        }
        checks.push(check);
    }

    let dest_prompt_rect = dest_prompt_rect();
    let dest_prompt = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-confirm-before-ask-destination"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            dest_prompt_rect.0,
            dest_prompt_rect.1,
            dest_prompt_rect.2,
            dest_prompt_rect.3,
        )
        .id(ID_CONFIRM_BEFORE_DEST_PROMPT_CHECK)
        .build()?;
    // SAFETY: `dest_prompt` is a valid check box created just before.
    unsafe {
        let state = if policy.asks_transfer_destination() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            dest_prompt,
            BM_SETCHECK,
            Some(WPARAM(state)),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-checks-description"))
        .rect(CHECKS_DESC.0, CHECKS_DESC.1, CHECKS_DESC.2, CHECKS_DESC.3)
        .id(ID_CONFIRM_BEFORE_CHECKS_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &all_ids(), h_font);

    Ok(Box::new(ConfirmBeforePanel {
        container: parent,
        checks,
        dest_prompt,
    }))
}

impl SettingsPanel for ConfirmBeforePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        let mut confirmations = config.confirmations.clone().unwrap_or_default();
        // The correspondence between a kind and where it is saved is in **this one place**. If it
        // were written by the index of the order, the moment a kind was inserted in between, a
        // value would be saved to a different toggle (the same form as #1344 / #1440).
        for (op, ctrl) in ConfirmableOp::ALL.iter().zip(&self.checks) {
            let value = Some(is_checked(*ctrl));
            match op {
                ConfirmableOp::Copy => confirmations.before_copy = value,
                ConfirmableOp::Move => confirmations.before_move = value,
                ConfirmableOp::Delete => confirmations.before_delete = value,
                ConfirmableOp::PermanentDelete => confirmations.before_permanent_delete = value,
            }
        }
        confirmations.ask_transfer_destination = Some(is_checked(self.dest_prompt));
        config.confirmations = Some(confirmations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            for (id, rect) in [
                (ID_CONFIRM_BEFORE_DESC_LABEL, DESC),
                (ID_CONFIRM_BEFORE_CHECKS_DESC, CHECKS_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        for (index, ctrl) in self.checks.iter().enumerate() {
            place(*ctrl, check_rect(index));
        }
        place(self.dest_prompt, dest_prompt_rect());
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &all_ids(), font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// The gap between the square of a check box and the text (the equivalent at 96 dpi). **The
    /// effective width in which the text fits is narrower by this much**, so it is subtracted in
    /// the estimate of the number of rows. If the width of the rectangle were passed as it is, a
    /// label estimated to fit on one row would take two rows on a real machine.
    const CHECKBOX_GLYPH_W: i32 = 20;

    /// For a user who has not touched the settings, the panel has only the two delete boxes
    /// checked.
    ///
    /// It goes through **the same single place that `create` uses to look up the initial check**
    /// (`ConfirmationPolicy::from_config`). If the default were copied onto the panel side, only
    /// the display would be left behind when the config default changes.
    #[test]
    fn an_untouched_config_checks_only_the_two_delete_boxes() {
        let policy = ConfirmationPolicy::from_config(&Config::default());
        let checked: Vec<ConfirmableOp> = ConfirmableOp::ALL
            .iter()
            .copied()
            .filter(|op| policy.before(*op))
            .collect();
        assert_eq!(
            checked,
            vec![ConfirmableOp::Delete, ConfirmableOp::PermanentDelete]
        );
    }

    /// The initial check of the check box for the pre-confirmation of the destination (#1403)
    /// follows the saved setting.
    ///
    /// It goes through **the same single place that `create` uses to look up the initial check**
    /// (`ConfirmationPolicy::from_config` → `asks_transfer_destination`). If `unwrap_or(false)`
    /// were written directly on the panel side, only the panel would be left behind when the
    /// default resolution on the config side changes.
    #[test]
    fn the_destination_prompt_checkbox_follows_the_saved_setting() {
        let on = Config {
            confirmations: Some(ConfirmationsConfig {
                ask_transfer_destination: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(ConfirmationPolicy::from_config(&on).asks_transfer_destination());

        let off = Config::default();
        assert!(!ConfirmationPolicy::from_config(&off).asks_transfer_destination());
    }

    /// The display name differs for each kind. If the same text appeared twice, the user would save
    /// the settings without knowing which one they chose (a copy mistake of an i18n key shows up in
    /// this form).
    #[test]
    fn every_label_is_distinct() {
        crate::tests::i18n::init_i18n();
        let mut checks: Vec<String> = ConfirmableOp::ALL.iter().map(|op| op_label(*op)).collect();
        checks.push(crate::fl!("settings-confirm-before-ask-destination"));
        let unique: std::collections::BTreeSet<&String> = checks.iter().collect();
        assert_eq!(unique.len(), checks.len(), "{checks:?}");
    }

    /// The ids and rectangles of the check boxes do not overlap between kinds. **If ids overlapped,
    /// two kinds would point at the same control**, and if rectangles overlapped, one of them
    /// would be hidden and could not be pressed.
    #[test]
    fn every_checkbox_gets_its_own_id_and_row() {
        let ids: Vec<i32> = (0..ConfirmableOp::ALL.len()).map(check_id).collect();
        let unique: std::collections::BTreeSet<&i32> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        assert!(
            ids.iter().all(|id| *id < ID_CONFIRM_BEFORE_CHECKS_DESC),
            "the ids of the check boxes cut into the band of other controls: {ids:?}"
        );

        for index in 1..ConfirmableOp::ALL.len() {
            let previous = check_rect(index - 1);
            let current = check_rect(index);
            assert!(
                previous.1 + previous.3 <= current.1,
                "row {index} overlaps the previous row"
            );
        }

        // The id of the pre-confirmation of the destination (#1403) is outside the sequence of
        // `ConfirmableOp`, but within `all_ids()` it does not overlap any other id.
        let all = all_ids();
        let unique_all: std::collections::BTreeSet<&i32> = all.iter().collect();
        assert_eq!(unique_all.len(), all.len(), "{all:?}");

        // The row of the fifth (the pre-confirmation of the destination) does not overlap the
        // fourth.
        let last_type_check = check_rect(ConfirmableOp::ALL.len() - 1);
        let dest_row = dest_prompt_rect();
        assert!(
            last_type_check.1 + last_type_check.3 <= dest_row.1,
            "the row of the pre-confirmation of the destination overlaps the fourth"
        );
    }

    /// A wrapping label fits in the reserved number of rows in **both ja and en** (the measuring
    /// instrument of #1384).
    ///
    /// An overflowing row is silently cut off below the frame — neither an error nor a warning
    /// appears, so it goes unnoticed until it is seen on a real machine. **#1448 looked only at ja
    /// and dropped the last row of en.** The number of rows needed differs by language, so
    /// measuring only one is meaningless. It fails here when the text is lengthened.
    ///
    /// A check box is assumed to be one row, so it is measured with the effective width narrowed by
    /// the square.
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        // (i18n key, width, height, description)
        let mut labels = vec![
            (
                "settings-confirm-before-description",
                DESC.2,
                DESC.3,
                "description",
            ),
            (
                "settings-confirm-before-checks-description",
                CHECKS_DESC.2,
                CHECKS_DESC.3,
                "note for the check group",
            ),
        ];
        // The labels of the check boxes are kept to a length that fits on one row (the point of
        // lining them up would be lost if they wrapped). Measured with the effective width after
        // subtracting the gap between the square and the text.
        for key in [
            "settings-confirm-before-copy",
            "settings-confirm-before-move",
            "settings-confirm-before-delete",
            "settings-confirm-before-delete-permanent",
            "settings-confirm-before-ask-destination",
        ] {
            labels.push((
                key,
                CHECK_WIDTH - CHECKBOX_GLYPH_W,
                CHECK_HEIGHT,
                "check box",
            ));
        }

        for locale in ["ja", "en"] {
            for (key, width, height, what) in &labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, *width);
                let reserved = reserved_label_rows(*height);
                assert!(
                    needed <= reserved,
                    "the {what} ({key}) of {locale} needs {needed} rows but only {reserved} rows \
                     are reserved: {text}"
                );
            }
        }
    }

    /// All controls fit inside the panel area (446px high at 96 dpi).
    ///
    /// **A STATIC silently cuts off whatever height is lacking** (#1448 dropped the last word of
    /// en on a real machine). Overflowing is a problem that comes before that, and the control as
    /// a whole goes off the screen. The 12px at the bottom is a margin.
    #[test]
    fn every_control_fits_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let bottom = BUTTON_AREA_TOP - 12;
        // The "last check box" is the pre-confirmation of the destination (#1403) — the fifth added
        // right below the four of `ConfirmableOp`, and it actually becomes the bottom check row of
        // the panel.
        let last_check = dest_prompt_rect();
        for (name, r) in [
            ("description", DESC),
            ("last check box", last_check),
            ("note for the check group", CHECKS_DESC),
        ] {
            assert!(
                r.1 + r.3 <= bottom,
                "the bottom edge {} of the {name} exceeds the panel ({bottom})",
                r.1 + r.3
            );
        }
        // From top to bottom, lined up without overlapping.
        assert!(DESC.1 + DESC.3 <= CHECK_FIRST_Y);
        assert!(last_check.1 + last_check.3 <= CHECKS_DESC.1);
    }
}
