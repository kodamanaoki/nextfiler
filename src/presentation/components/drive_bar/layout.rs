//! The internal layout calculation of the DriveBar (#832) island.
//!
//! Pure functions that derive the rectangles of the island (field), the label and the chevron
//! from the window's client rectangle, DPI-scaled. They are kept apart from drawing so that
//! they can be unit-tested.

use crate::presentation::constants::layout::{
    DRIVE_BAR_CHEVRON_SIZE, DRIVE_BAR_CORNER_RADIUS, DRIVE_BAR_FIELD_INSET, DRIVE_BAR_TEXT_PADDING,
};
use windows::Win32::Foundation::RECT;

/// The placement of each part of the island. All in client coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FieldLayout {
    /// The island itself (the rounded-corner field).
    pub(crate) field: RECT,
    /// The label rectangle in which the drive name is drawn.
    pub(crate) text: RECT,
    /// The cell rectangle of the chevron for the dropdown.
    pub(crate) chevron: RECT,
    /// The corner radius (already converted for DPI).
    pub(crate) radius: i32,
}

/// Builds the layout from the client rectangle.
pub(crate) fn compute_layout(client: RECT, dpi: u32) -> FieldLayout {
    let scale = |v: i32| v * dpi as i32 / 96;
    let inset = scale(DRIVE_BAR_FIELD_INSET);

    let field = RECT {
        left: client.left + inset,
        top: client.top + inset,
        right: client.right - inset,
        bottom: client.bottom - inset,
    };

    let pad = scale(DRIVE_BAR_TEXT_PADDING);
    let chevron_w = scale(DRIVE_BAR_CHEVRON_SIZE);
    let right_gap = scale(4);

    let chevron_right = field.right - right_gap;
    let chevron = RECT {
        left: (chevron_right - chevron_w).max(field.left),
        top: field.top,
        right: chevron_right.max(field.left),
        bottom: field.bottom,
    };

    // The label extends up to just before the chevron. When it is too narrow, it is collapsed at
    // the left edge so that the width never goes negative.
    let text_right = (chevron.left - scale(4)).max(field.left + pad);
    let text = RECT {
        left: field.left + pad,
        top: field.top,
        right: text_right,
        bottom: field.bottom,
    };

    FieldLayout {
        field,
        text,
        chevron,
        radius: scale(DRIVE_BAR_CORNER_RADIUS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(w: i32, h: i32) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    }

    #[test]
    fn field_is_inset_from_the_client_rect() {
        let l = compute_layout(client(200, 32), 96);
        assert_eq!(l.field.left, DRIVE_BAR_FIELD_INSET);
        assert_eq!(l.field.top, DRIVE_BAR_FIELD_INSET);
        assert_eq!(l.field.right, 200 - DRIVE_BAR_FIELD_INSET);
        assert_eq!(l.field.bottom, 32 - DRIVE_BAR_FIELD_INSET);
    }

    #[test]
    fn chevron_sits_at_the_right_and_label_precedes_it() {
        let l = compute_layout(client(200, 32), 96);
        assert!(
            l.chevron.right <= l.field.right,
            "chevron stays inside field"
        );
        assert!(
            l.text.right <= l.chevron.left,
            "label must not overlap the chevron"
        );
        assert!(l.text.left < l.text.right, "label has positive width");
    }

    #[test]
    fn layout_scales_with_dpi() {
        let l96 = compute_layout(client(200, 32), 96);
        let l192 = compute_layout(client(400, 64), 192);
        assert_eq!(l192.radius, l96.radius * 2);
        assert_eq!(l192.field.left, l96.field.left * 2);
        // At 200%, the chevron cell width doubles too.
        assert_eq!(
            l192.chevron.right - l192.chevron.left,
            (l96.chevron.right - l96.chevron.left) * 2
        );
    }

    #[test]
    fn narrow_client_keeps_label_non_negative() {
        // Even if the island is extremely narrow, the label rectangle does not get a negative
        // width (DrawText does not break).
        let l = compute_layout(client(24, 32), 96);
        assert!(l.text.right >= l.text.left);
        assert!(l.chevron.right >= l.chevron.left);
    }
}
