//! Drawing of the home view (#681).
//!
//! It draws into an offscreen DC and then `BitBlt`s (double buffering). With GDI's `RoundRect`,
//! the stair-stepping of 4px corners is conspicuous, so the card corners use the anti-aliased
//! drawing of [`AaCanvas`] (the same reason as #675). In an environment where GDI+ cannot be
//! obtained, the rounded corners are given up and the card is painted as a rectangle (only the
//! look degrades; the functionality is not lost).
//!
//! **Only the visible range is drawn.** The cards do not reach hundreds, but there is no reason
//! to run `DrawTextW` and `ImageList_Draw` on all cards at every scroll either.
//!
//! In high contrast (#905), shades of the fill are not used. A card is shown with the same color
//! as the background plus a border line, and hover and focus are distinguished only by the border
//! color.

use super::layout::{CardParts, card_parts};
use super::state::HomeViewState;
use crate::application::home_model::{HomeCard, HomeCardKind};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::itemviews::layouter::Rect;
use crate::presentation::motion;
use crate::presentation::theme::HomeColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, HDC, HFONT, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{ILD_TRANSPARENT, ImageList_Draw};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// When the free space falls below this ratio, the capacity bar takes the warning color (the
/// same "running low" threshold as Explorer).
const LOW_SPACE_RATIO: f64 = 0.10;

/// The `WM_PAINT` handler.
pub(crate) unsafe fn paint(window: HWND, state: &HomeViewState) -> LRESULT {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);
        let (width, height) = (client.right, client.bottom);

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width.max(1), height.max(1));
        let old_bmp = SelectObject(mem_dc, bmp.into());

        paint_into(mem_dc, &client, state);

        // Dimming of the inactive pane (#1429). As with the list, one veil of the background color
        // is laid over the finished back buffer. The list leaves its header band, but the home
        // has no column header, so the whole client area is the target. If `alpha == 0` (the
        // active side, the setting off, high contrast), `fill_translucent` returns immediately.
        // Narrowing the range to the update rectangle is also for the same reason as the list (a
        // hover fade redraws only a single card).
        crate::presentation::paint::fill_translucent(
            mem_dc,
            RECT {
                left: ps.rcPaint.left.max(0),
                top: ps.rcPaint.top.max(0),
                right: ps.rcPaint.right.min(width),
                bottom: ps.rcPaint.bottom.min(height),
            },
            state.colors.get().page_bg,
            state.inactive_dim.get(),
        );

        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// Draws the whole page into the buffer DC.
unsafe fn paint_into(hdc: HDC, client: &RECT, state: &HomeViewState) {
    unsafe {
        let colors = state.colors.get();
        let bg = CreateSolidBrush(colors.page_bg);
        let _ = FillRect(hdc, client, bg);
        let _ = DeleteObject(bg.into());
        SetBkMode(hdc, TRANSPARENT);

        let content = state.content.borrow();
        let layout = state.layout.borrow();
        let scroll = state.scroll_offset.get();
        let dpi = state.dpi.get();
        let scale = move |v: i32| v * dpi as i32 / 96;

        // When there is not a single card, show a single word in the center (the same idea as the
        // list placeholder of #897, so that it does not look unresponsive). **Distinguish
        // "collecting" from "truly empty"** — collection takes around 5 seconds in a configuration
        // that includes a NAS, and asserting "Nothing to show here" during that time would turn
        // out to be a lie when the cards appear right after.
        if content.model.sections.is_empty() {
            let message = if content.loaded {
                crate::fl!("home-empty")
            } else {
                crate::fl!("placeholder-loading")
            };
            draw_text(
                hdc,
                state.header_font.get(),
                &message,
                *client,
                colors.subtext_color,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            return;
        }

        let canvas = AaCanvas::new(hdc);
        let radius = if colors.high_contrast {
            0
        } else {
            state.metrics.get().card_radius
        };

        for header in &layout.headers {
            let rect = shift(header.rect, scroll);
            if !intersects(&rect, client) {
                continue;
            }
            let Some(section) = content.model.sections.get(header.section_index) else {
                continue;
            };
            draw_text(
                hdc,
                state.header_font.get(),
                &section.id.title(),
                to_rect(rect),
                colors.text_color,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }

        for placed in &layout.cards {
            let rect = shift(placed.rect, scroll);
            if !intersects(&rect, client) {
                continue;
            }
            let Some(card) = content
                .model
                .sections
                .get(placed.section_index)
                .and_then(|s| s.cards.get(placed.index_in_section))
            else {
                continue;
            };
            let icon = content.icons.get(placed.card_index).copied().unwrap_or(-1);
            draw_card(
                hdc,
                canvas.as_ref(),
                state,
                &colors,
                card,
                icon,
                rect,
                radius,
                state.hover_alpha(placed.card_index),
                state.focused.get() && state.focused_card.get() == Some(placed.card_index),
                &scale,
            );
        }
    }
}

/// One card.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_card(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    state: &HomeViewState,
    colors: &HomeColors,
    card: &HomeCard,
    icon: i32,
    rect: Rect,
    radius: i32,
    hover_alpha: f32,
    focused: bool,
    scale: &impl Fn(i32) -> i32,
) {
    unsafe {
        let hc = colors.high_contrast;
        // The card's fill is opaque, so the hover can be expressed by interpolating with the
        // background color (#682).
        let fill = if hc {
            colors.card_bg
        } else {
            motion::lerp_color(colors.card_bg, colors.card_hover_bg, hover_alpha)
        };
        let border = if hc && hover_alpha > 0.0 {
            colors.hover_stroke
        } else {
            colors.card_border
        };
        let win_rect = to_rect(rect);
        match canvas {
            Some(c) => {
                c.fill_round_rect(win_rect, radius, fill);
                c.frame_round_rect(win_rect, radius, border, 1.0);
                if focused {
                    c.frame_round_rect(win_rect, radius, colors.focus_stroke, 2.0);
                }
            }
            None => {
                // An environment where GDI+ is unavailable. The rounded corners are given up, but
                // the fill and the border are always drawn.
                let brush = CreateSolidBrush(fill);
                let _ = FillRect(hdc, &win_rect, brush);
                let _ = DeleteObject(brush.into());
                frame_rect(
                    hdc,
                    win_rect,
                    if focused { colors.focus_stroke } else { border },
                );
            }
        }

        let has_bar = matches!(card.kind, HomeCardKind::Drive { .. });
        let parts = card_parts(rect, has_bar, scale);
        draw_icon(hdc, icon, parts.icon);
        draw_text(
            hdc,
            state.header_font.get(),
            &card.title,
            to_rect(parts.title),
            colors.text_color,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        match &card.kind {
            HomeCardKind::Drive { capacity } => {
                // A drive whose capacity could not be obtained shows neither the bar nor the
                // numbers. Drawing it as 0 would look like "zero free space" (no media, a
                // disconnected network drive).
                if let &Some((free, total)) = capacity
                    && total > 0
                {
                    draw_capacity_bar(hdc, canvas, colors, parts, free, total);
                    draw_text(
                        hdc,
                        state.sub_font.get(),
                        &crate::presentation::utils::format_disk_free_total(free, total),
                        to_rect(parts.subtitle),
                        colors.subtext_color,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
            }
            HomeCardKind::File { location } => {
                draw_text(
                    hdc,
                    state.sub_font.get(),
                    location,
                    to_rect(parts.subtitle),
                    colors.subtext_color,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            HomeCardKind::Folder => {}
        }
    }
}

/// The capacity bar. Lay the groove first and then overlay the used area. The warning color when
/// the free space drops below 10%.
unsafe fn draw_capacity_bar(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    colors: &HomeColors,
    parts: CardParts,
    free: u64,
    total: u64,
) {
    unsafe {
        let bar = parts.bar;
        if bar.height <= 0 || bar.width <= 0 {
            return;
        }
        let used = total.saturating_sub(free);
        // The width is "usage ratio × bar width". So that it does not become 0px when the usage
        // is not 0, when it is 1px or more, a width that is visible even without rounding up is
        // kept.
        let used_width = ((used as f64 / total as f64) * bar.width as f64).round() as i32;
        let used_width = used_width.clamp(if used > 0 { 1 } else { 0 }, bar.width);
        let low = (free as f64 / total as f64) < LOW_SPACE_RATIO;
        let fill = if low {
            colors.bar_fill_low
        } else {
            colors.bar_fill
        };
        // The corner radius of the groove and the bar is half the bar height (rounded ends). In
        // high contrast the rounded corners are dropped.
        let radius = if colors.high_contrast {
            0
        } else {
            (bar.height / 2).max(1)
        };
        let used_rect = Rect {
            width: used_width,
            ..bar
        };
        match canvas {
            Some(c) => {
                c.fill_round_rect(to_rect(bar), radius, colors.bar_track);
                if used_width > 0 {
                    c.fill_round_rect(to_rect(used_rect), radius, fill);
                }
                if colors.high_contrast {
                    // Shades of the fill cannot be used, so show the outline of the groove with a
                    // line.
                    c.frame_round_rect(to_rect(bar), radius, colors.card_border, 1.0);
                }
            }
            None => {
                let track = CreateSolidBrush(colors.bar_track);
                let _ = FillRect(hdc, &to_rect(bar), track);
                let _ = DeleteObject(track.into());
                if used_width > 0 {
                    let used_brush = CreateSolidBrush(fill);
                    let _ = FillRect(hdc, &to_rect(used_rect), used_brush);
                    let _ = DeleteObject(used_brush.into());
                }
            }
        }
    }
}

/// Draws a large icon of the system image list. If the index is negative (unresolved), nothing is
/// drawn.
unsafe fn draw_icon(hdc: HDC, icon_index: i32, rect: Rect) {
    if icon_index < 0 {
        return;
    }
    unsafe {
        let list = crate::presentation::icon_helper::get_system_image_list(false);
        if list.is_invalid() {
            return;
        }
        let _ = ImageList_Draw(list, icon_index, hdc, rect.x, rect.y, ILD_TRANSPARENT);
    }
}

/// A single line of text. When the font is unset (`HFONT` is invalid), it is drawn with the
/// default font.
///
/// The strings that pass through here **include file names and folder names** (the card headings
/// of recent files and their locations, the labels of drives), so bidirectional control
/// characters are expanded into the spelling `<U+202E>` before drawing (#1987). A card on the
/// home screen is a surface that goes straight to the shell's execution route with one click,
/// yet the list's warning color (#1372) is not applied to it, so without the expansion this
/// would be the one place with no countermeasure.
///
/// It is expanded **in this function rather than in the caller** because this is the only
/// outlet through which the home screen emits text. Even if the kinds of cards increase, no
/// branch can be made that leaks a raw name. The localized headings (`home-empty` etc.) also pass
/// through, but they contain no control characters, so they pass through as borrowed.
///
/// `HomeCard::title` itself is not rewritten — it is used as `ActivatedCard::name` for the
/// extension detection of the file execution route (the same trap as `ItemRoles::name`).
unsafe fn draw_text(
    hdc: HDC,
    font: HFONT,
    text: &str,
    rect: RECT,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    unsafe {
        let old_font = (!font.is_invalid()).then(|| SelectObject(hdc, font.into()));
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = crate::domain::suspicious_name::display_safe(text)
            .encode_utf16()
            .collect();
        let mut r = rect;
        let _ = DrawTextW(hdc, &mut wide, &mut r, format);
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// A 1px border for when GDI+ is unavailable.
unsafe fn frame_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Content coordinates → viewport coordinates.
fn shift(rect: Rect, scroll: i32) -> Rect {
    Rect {
        y: rect.y - scroll,
        ..rect
    }
}

fn to_rect(rect: Rect) -> RECT {
    RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    }
}

/// Whether it intersects the viewport (the client rectangle) vertically. Horizontally it is
/// always inside the client, so it is not checked.
fn intersects(rect: &Rect, client: &RECT) -> bool {
    rect.y < client.bottom && rect.y + rect.height > client.top
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The visibility check drops cards that stick out above or below. If even 1px overlaps, it
    /// is drawn (dropping it would make the cards at the top and bottom edges vanish while
    /// scrolling).
    #[test]
    fn visibility_includes_partially_visible_cards() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let card = |y: i32| Rect {
            x: 0,
            y,
            width: 100,
            height: 50,
        };
        assert!(intersects(&card(0), &client));
        assert!(
            intersects(&card(-49), &client),
            "overlaps the top edge by 1px"
        );
        assert!(!intersects(&card(-50), &client), "entirely outside above");
        assert!(
            intersects(&card(599), &client),
            "overlaps the bottom edge by 1px"
        );
        assert!(!intersects(&card(600), &client), "entirely outside below");
    }

    /// Scrolling moves only y (moving x would shift the cards sideways).
    #[test]
    fn scrolling_only_moves_vertically() {
        let r = Rect {
            x: 20,
            y: 100,
            width: 200,
            height: 80,
        };
        let shifted = shift(r, 30);
        assert_eq!(shifted.y, 70);
        assert_eq!((shifted.x, shifted.width, shifted.height), (20, 200, 80));
    }
}
