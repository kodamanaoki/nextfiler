//! DriveBar（#832）の島の内部レイアウト計算。
//!
//! ウィンドウのクライアント矩形から、島（フィールド）・ラベル・シェブロンの各矩形を
//! DPI スケールして求める純粋関数。描画と分けてユニットテストできるようにする。

use crate::presentation::constants::layout::{
    DRIVE_BAR_CHEVRON_SIZE, DRIVE_BAR_CORNER_RADIUS, DRIVE_BAR_FIELD_INSET, DRIVE_BAR_TEXT_PADDING,
};
use windows::Win32::Foundation::RECT;

/// 島の各パーツの配置。すべてクライアント座標。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FieldLayout {
    /// 島（角丸フィールド）本体。
    pub(crate) field: RECT,
    /// ドライブ名を描くラベル矩形。
    pub(crate) text: RECT,
    /// ドロップダウン用シェブロンのセル矩形。
    pub(crate) chevron: RECT,
    /// 角丸半径（DPI 換算済み）。
    pub(crate) radius: i32,
}

/// クライアント矩形からレイアウトを組み立てる。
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

    // ラベルはシェブロンの手前まで。狭すぎるときは左端で潰して負幅にしない。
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
        // 200% でシェブロンのセル幅も 2 倍。
        assert_eq!(
            l192.chevron.right - l192.chevron.left,
            (l96.chevron.right - l96.chevron.left) * 2
        );
    }

    #[test]
    fn narrow_client_keeps_label_non_negative() {
        // 島が極端に狭くてもラベル矩形が負幅にならない（DrawText が壊れない）。
        let l = compute_layout(client(24, 32), 96);
        assert!(l.text.right >= l.text.left);
        assert!(l.chevron.right >= l.chevron.left);
    }
}
