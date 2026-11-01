//! The card layout of the home screen (#681). It holds only pure `i32` geometry that does not
//! touch Win32.
//!
//! Cards are lined up from the left under a section heading, and wrap when the width runs out
//! (the same flow as Files' Home). The card dimensions differ per section — a drive card is
//! tall because it holds a capacity bar, and a pinned card is small because it has only a name.
//!
//! Coordinates are returned in **content coordinates** (the top is y=0, and the scroll amount is
//! not subtracted). If the scroll amount is subtracted only at drawing time, the layout needs to
//! be recomputed only on a resize or a model swap.
//!
//! DPI scaling is given from outside through [`HomeMetrics::scaled`] (this layer handles only
//! px after scaling, the same convention as
//! [`Layouter`](crate::presentation::itemviews::layouter::Layouter)).

use crate::application::home_model::{HomeModel, HomeSectionId};
use crate::presentation::itemviews::layouter::Rect;

/// Layout constants (logical pixels at the 96 DPI baseline).
///
/// The 4px corner radius is Fluent's `ControlCornerRadius` (#671 / policy 3 of Issue #681). The
/// card dimensions are kept to the minimum that fits "drive name + capacity bar + free-space
/// text", "one line of folder name" and "file name + one line of location".
pub const PAGE_PADDING_X: i32 = 20;
pub const PAGE_PADDING_TOP: i32 = 16;
pub const PAGE_PADDING_BOTTOM: i32 = 20;
/// The height of a heading row (including the text and the margin below it).
pub const SECTION_HEADER_HEIGHT: i32 = 32;
/// The gap between the last row of the previous section and the next heading.
pub const SECTION_GAP: i32 = 16;
/// The gap between cards (both horizontal and vertical).
pub const CARD_GAP: i32 = 10;
/// The corner radius of a card.
pub const CARD_RADIUS: i32 = 4;

/// The layout dimensions after scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeMetrics {
    pub page_padding_x: i32,
    pub page_padding_top: i32,
    pub page_padding_bottom: i32,
    pub section_header_height: i32,
    pub section_gap: i32,
    pub card_gap: i32,
    pub card_radius: i32,
    /// The drive card `(width, height)`.
    pub drive_card: (i32, i32),
    /// The pinned (folder) card `(width, height)`.
    pub folder_card: (i32, i32),
    /// The recent-file card `(width, height)`.
    pub file_card: (i32, i32),
}

impl HomeMetrics {
    /// Builds it by being given the logical-pixel to actual-pixel conversion (`Theme::scale`).
    pub fn scaled(scale: impl Fn(i32) -> i32) -> Self {
        Self {
            page_padding_x: scale(PAGE_PADDING_X),
            page_padding_top: scale(PAGE_PADDING_TOP),
            page_padding_bottom: scale(PAGE_PADDING_BOTTOM),
            section_header_height: scale(SECTION_HEADER_HEIGHT),
            section_gap: scale(SECTION_GAP),
            card_gap: scale(CARD_GAP),
            card_radius: scale(CARD_RADIUS),
            // The width was decided by measurement, with "two fit in one pane" as the lower bound.
            // In a single pane, at 150% DPI, in a 1024px-wide window, the view's client width is
            // 749px, and subtracting the **vertical scrollbar** (measured 26px) and the page
            // margins of 60px gives a content width of 663px (442px logical). With 232px or even
            // 220px the second card did not fit and it fell to a single column (the scrollbar's
            // share had been overlooked). With 210px, two fit (210*2 + gap 10 = 430 ≤ 442).
            drive_card: (scale(210), scale(84)),
            folder_card: (scale(168), scale(52)),
            file_card: (scale(210), scale(52)),
        }
    }

    /// The card dimensions for each section kind.
    pub fn card_size(&self, id: HomeSectionId) -> (i32, i32) {
        match id {
            HomeSectionId::Drives => self.drive_card,
            HomeSectionId::Pinned => self.folder_card,
            HomeSectionId::Recent => self.file_card,
        }
    }
}

/// One heading that has been placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedHeader {
    /// An index into [`HomeModel::sections`].
    pub section_index: usize,
    pub rect: Rect,
}

/// One card that has been placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedCard {
    /// The **serial number** across all sections (flattened in section order and card order).
    /// Focus, hover and hit testing are handled by this number.
    pub card_index: usize,
    /// An index into [`HomeModel::sections`].
    pub section_index: usize,
    /// The index within the section.
    pub index_in_section: usize,
    pub rect: Rect,
}

/// The layout result for the whole page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeLayout {
    pub headers: Vec<PlacedHeader>,
    pub cards: Vec<PlacedCard>,
    /// The total content height (px), including the margin at the bottom. The denominator of the
    /// scroll range.
    pub content_height: i32,
}

/// Flows the cards in from the model and the viewport width.
///
/// The number per row is `(content width + card gap) / (card width + card gap)`, with a
/// **minimum of 1**. Without clamping at 1, extremely narrowing the pane would cause a division
/// by 0 or cards to vanish (when narrow, one card is laid out overflowing. There is no
/// horizontal scrolling).
pub fn layout(model: &HomeModel, metrics: &HomeMetrics, viewport_width: i32) -> HomeLayout {
    let content_width = (viewport_width - metrics.page_padding_x * 2).max(1);
    let mut headers = Vec::new();
    let mut cards = Vec::new();
    let mut y = metrics.page_padding_top;
    let mut card_index = 0usize;

    for (section_index, section) in model.sections.iter().enumerate() {
        if section_index > 0 {
            y += metrics.section_gap;
        }
        headers.push(PlacedHeader {
            section_index,
            rect: Rect {
                x: metrics.page_padding_x,
                y,
                width: content_width,
                height: metrics.section_header_height,
            },
        });
        y += metrics.section_header_height;

        let (card_w, card_h) = metrics.card_size(section.id);
        let per_row = columns_per_row(content_width, card_w, metrics.card_gap);
        for (index_in_section, _) in section.cards.iter().enumerate() {
            let row = index_in_section / per_row;
            let col = index_in_section % per_row;
            cards.push(PlacedCard {
                card_index,
                section_index,
                index_in_section,
                rect: Rect {
                    x: metrics.page_padding_x + col as i32 * (card_w + metrics.card_gap),
                    y: y + row as i32 * (card_h + metrics.card_gap),
                    width: card_w,
                    height: card_h,
                },
            });
            card_index += 1;
        }
        let rows = section.cards.len().div_ceil(per_row) as i32;
        if rows > 0 {
            y += rows * card_h + (rows - 1) * metrics.card_gap;
        }
    }

    HomeLayout {
        headers,
        cards,
        content_height: y + metrics.page_padding_bottom,
    }
}

/// The number of cards per row (minimum 1).
fn columns_per_row(content_width: i32, card_width: i32, gap: i32) -> usize {
    (((content_width + gap) / (card_width + gap)).max(1)) as usize
}

/// The padding inside a card (at the 96 DPI baseline).
pub const CARD_PADDING: i32 = 10;
/// The side length of the icon inside a card (at the 96 DPI baseline). The same size as the
/// large icons of the system image list.
pub const CARD_ICON_SIZE: i32 = 32;
/// The height of the capacity bar (at the 96 DPI baseline).
pub const CAPACITY_BAR_HEIGHT: i32 = 6;

/// The rectangles of the internal parts of one card (all in content coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardParts {
    /// The icon (a square).
    pub icon: Rect,
    /// The heading (one line).
    pub title: Rect,
    /// The subtitle (one line). The capacity text or the location of a file. The rectangle is
    /// returned even when there is none (it is enough not to draw it).
    pub subtitle: Rect,
    /// The capacity bar. Height 0 when `has_bar` is false.
    pub bar: Rect,
}

/// Assigns the card rectangle to the internal parts.
///
/// When `has_bar` is true (a drive card), it is a two-tier arrangement with the bar and the
/// capacity text laid under "icon + heading"; when false, it is a one-tier arrangement with the
/// heading and the subtitle stacked to the right of the icon. `scale` is the same logical px →
/// actual px conversion as [`HomeMetrics::scaled`].
pub fn card_parts(rect: Rect, has_bar: bool, scale: impl Fn(i32) -> i32) -> CardParts {
    let pad = scale(CARD_PADDING);
    let icon_size = scale(CARD_ICON_SIZE);
    let bar_h = scale(CAPACITY_BAR_HEIGHT);
    let text_x = rect.x + pad * 2 + icon_size;
    let text_w = (rect.x + rect.width - pad - text_x).max(0);

    if has_bar {
        // Upper tier: icon + drive name. Lower tier: capacity bar → free-space text.
        let icon = Rect {
            x: rect.x + pad,
            y: rect.y + pad,
            width: icon_size,
            height: icon_size,
        };
        let title = Rect {
            x: text_x,
            y: rect.y + pad,
            width: text_w,
            height: icon_size,
        };
        let bar_y = rect.y + pad + icon_size + scale(8);
        let bar = Rect {
            x: rect.x + pad,
            y: bar_y,
            width: (rect.width - pad * 2).max(0),
            height: bar_h,
        };
        let subtitle = Rect {
            x: rect.x + pad,
            y: bar_y + bar_h + scale(4),
            width: (rect.width - pad * 2).max(0),
            height: (rect.y + rect.height - (bar_y + bar_h + scale(4))).max(0),
        };
        CardParts {
            icon,
            title,
            subtitle,
            bar,
        }
    } else {
        // The icon is vertically centered, with the heading and the subtitle stacked to its right.
        let icon = Rect {
            x: rect.x + pad,
            y: rect.y + (rect.height - icon_size) / 2,
            width: icon_size,
            height: icon_size,
        };
        let title_h = (rect.height - pad * 2) / 2;
        let title = Rect {
            x: text_x,
            y: rect.y + pad,
            width: text_w,
            height: title_h,
        };
        let subtitle = Rect {
            x: text_x,
            y: rect.y + pad + title_h,
            width: text_w,
            height: title_h,
        };
        CardParts {
            icon,
            title,
            subtitle,
            bar: Rect {
                x: rect.x,
                y: rect.y,
                width: 0,
                height: 0,
            },
        }
    }
}

impl HomeLayout {
    /// The card rectangle for a serial number (content coordinates).
    pub fn card_rect(&self, card_index: usize) -> Option<Rect> {
        self.cards.get(card_index).map(|c| c.rect)
    }

    /// The serial number of the card hit by viewport coordinates `(x, y)`. `None` outside the
    /// cards (margins, headings).
    pub fn hit_test(&self, x: i32, y: i32, scroll_offset: i32) -> Option<usize> {
        let content_y = y + scroll_offset;
        self.cards
            .iter()
            .find(|c| {
                x >= c.rect.x
                    && x < c.rect.x + c.rect.width
                    && content_y >= c.rect.y
                    && content_y < c.rect.y + c.rect.height
            })
            .map(|c| c.card_index)
    }

    /// The minimum scroll amount (px) for all of `card_index` to be visible. If it is already
    /// visible, the current amount is returned as is.
    ///
    /// When the card is taller than the viewport (at extreme shrinking), it is **aligned to the
    /// top edge**. Aligning to the bottom edge would hide the card's heading, and it would not be
    /// clear what card it is.
    pub fn reveal_offset(
        &self,
        card_index: usize,
        scroll_offset: i32,
        viewport_height: i32,
        max_scroll: i32,
    ) -> i32 {
        let Some(rect) = self.card_rect(card_index) else {
            return scroll_offset;
        };
        let mut offset = scroll_offset;
        if rect.y < offset || rect.height > viewport_height {
            offset = rect.y;
        } else if rect.y + rect.height > offset + viewport_height {
            offset = rect.y + rect.height - viewport_height;
        }
        offset.clamp(0, max_scroll.max(0))
    }

    /// The destination of the up and down keys. **Within the same row, it picks the card whose x
    /// center is the nearest.**
    ///
    /// If the serial number were simply moved by ±1 (= the same as the left and right keys), it
    /// would jump, because of the wrapping, to a card that is not directly above or below. The
    /// direction is up when `down` is false. `None` if there is no destination.
    pub fn vertical_neighbor(&self, card_index: usize, down: bool) -> Option<usize> {
        let from = self.card_rect(card_index)?;
        let from_center = from.x + from.width / 2;
        // Find the nearest other row (the nearest y above / below), and pick from that row the
        // card whose x center is closest.
        let target_y = self
            .cards
            .iter()
            .filter(|c| {
                if down {
                    c.rect.y > from.y
                } else {
                    c.rect.y < from.y
                }
            })
            .map(|c| c.rect.y)
            .min_by_key(|y| (y - from.y).abs())?;
        self.cards
            .iter()
            .filter(|c| c.rect.y == target_y)
            .min_by_key(|c| ((c.rect.x + c.rect.width / 2) - from_center).abs())
            .map(|c| c.card_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::home_model::{HomeCard, HomeCardKind, HomeSection};
    use std::path::PathBuf;

    /// Dimensions without scaling (equivalent to 96 DPI).
    fn metrics() -> HomeMetrics {
        HomeMetrics::scaled(|v| v)
    }

    /// The viewport width at which drive cards line up four per row.
    ///
    /// Content width = 1000 - 20*2 = 960, `(960 + 10) / (210 + 10)` = 4. The wrapping and
    /// vertical-movement tests are written on the premise of these "4 per row", so **if the card
    /// width is changed, align it here** (the [`four_cards_per_row_at_the_test_width`] below
    /// checks the premise itself).
    const FOUR_COLUMN_WIDTH: i32 = 1000;

    /// The tests' premise (4 per row) holds. If this breaks, the wrapping and vertical-movement
    /// tests **stay green while checking a different layout**.
    #[test]
    fn four_cards_per_row_at_the_test_width() {
        let m = model(vec![section(HomeSectionId::Drives, 4)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let row0 = l.cards[0].rect.y;
        assert_eq!(
            l.cards.iter().filter(|c| c.rect.y == row0).count(),
            4,
            "there are not 4 per row at the test width"
        );
    }

    fn card(title: &str, kind: HomeCardKind) -> HomeCard {
        HomeCard {
            title: title.to_string(),
            target: PathBuf::from("C:\\"),
            kind,
        }
    }

    fn section(id: HomeSectionId, count: usize) -> HomeSection {
        let kind = match id {
            HomeSectionId::Drives => HomeCardKind::Drive { capacity: None },
            HomeSectionId::Pinned => HomeCardKind::Folder,
            HomeSectionId::Recent => HomeCardKind::File {
                location: "Documents".to_string(),
            },
        };
        HomeSection {
            id,
            cards: (0..count)
                .map(|i| card(&format!("c{i}"), kind.clone()))
                .collect(),
        }
    }

    fn model(sections: Vec<HomeSection>) -> HomeModel {
        HomeModel { sections }
    }

    /// Serial numbers are the flattening in section order and card order. Hit testing and focus
    /// share this number, so if it drifts, "a place different from the card pressed opens".
    #[test]
    fn card_indices_are_flattened_across_sections() {
        let m = model(vec![
            section(HomeSectionId::Drives, 2),
            section(HomeSectionId::Pinned, 3),
        ]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        assert_eq!(l.cards.len(), 5);
        assert_eq!(
            l.cards.iter().map(|c| c.card_index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        assert_eq!(l.cards[2].section_index, 1);
        assert_eq!(l.cards[2].index_in_section, 0);
    }

    /// Wraps when the width runs out (4 per row = [`FOUR_COLUMN_WIDTH`]).
    #[test]
    fn cards_wrap_at_the_viewport_width() {
        let m = model(vec![section(HomeSectionId::Drives, 6)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let row0_y = l.cards[0].rect.y;
        assert!(
            l.cards[..4].iter().all(|c| c.rect.y == row0_y),
            "the first row has 4"
        );
        assert!(l.cards[4].rect.y > row0_y, "the 5th wraps to the next row");
        assert_eq!(
            l.cards[4].rect.x, l.cards[0].rect.x,
            "wrapping starts from the left edge"
        );
    }

    /// However narrow, one card per row is still placed (0 would mean a division by 0 and
    /// vanishing cards).
    #[test]
    fn a_narrow_viewport_still_places_one_card_per_row() {
        let m = model(vec![section(HomeSectionId::Drives, 3)]);
        let l = layout(&m, &metrics(), 40);
        assert_eq!(l.cards.len(), 3);
        let ys: Vec<_> = l.cards.iter().map(|c| c.rect.y).collect();
        assert!(
            ys[0] < ys[1] && ys[1] < ys[2],
            "all cards are stacked vertically"
        );
    }

    /// The card dimensions differ per section (a drive is taller by the capacity bar).
    #[test]
    fn card_size_depends_on_the_section() {
        let m = model(vec![
            section(HomeSectionId::Drives, 1),
            section(HomeSectionId::Pinned, 1),
        ]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        assert_eq!(
            (l.cards[0].rect.width, l.cards[0].rect.height),
            metrics().drive_card
        );
        assert_eq!(
            (l.cards[1].rect.width, l.cards[1].rect.height),
            metrics().folder_card
        );
    }

    /// Sections do not overlap and are stacked downward in the order heading → cards → next
    /// heading.
    #[test]
    fn sections_stack_without_overlapping() {
        let m = model(vec![
            section(HomeSectionId::Drives, 5), // 4 per row → 2 rows
            section(HomeSectionId::Pinned, 1),
        ]);
        let met = metrics();
        let l = layout(&m, &met, FOUR_COLUMN_WIDTH);
        let last_drive_bottom = l.cards[..5]
            .iter()
            .map(|c| c.rect.y + c.rect.height)
            .max()
            .unwrap();
        assert!(
            l.headers[1].rect.y >= last_drive_bottom + met.section_gap,
            "the second heading cuts into the cards of the first"
        );
        assert!(l.cards[5].rect.y >= l.headers[1].rect.y + met.section_header_height);
        assert!(
            l.content_height >= l.cards[5].rect.y + l.cards[5].rect.height,
            "the total height does not reach the bottom of the cards"
        );
    }

    /// The layout holds even for an empty model (the state that shows only the placeholder).
    #[test]
    fn an_empty_model_has_no_cards() {
        let l = layout(&HomeModel::default(), &metrics(), FOUR_COLUMN_WIDTH);
        assert!(l.cards.is_empty() && l.headers.is_empty());
        assert!(l.content_height > 0, "the height of the margins remains");
    }

    /// Hit testing accounts for the scroll amount. Outside the cards (headings, margins) does not
    /// hit.
    #[test]
    fn hit_test_accounts_for_scrolling() {
        let m = model(vec![section(HomeSectionId::Drives, 2)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let r = l.cards[0].rect;
        assert_eq!(l.hit_test(r.x + 1, r.y + 1, 0), Some(0));
        // Even at the same screen coordinates, if scrolled down it points at a different (or no)
        // position.
        assert_eq!(l.hit_test(r.x + 1, r.y + 1, r.height * 10), None);
        // Aiming at the card's position after scrolling hits.
        assert_eq!(l.hit_test(r.x + 1, r.y + 1 - 5, 5), Some(0));
        // The heading row is not a card.
        assert_eq!(l.hit_test(r.x + 1, l.headers[0].rect.y + 1, 0), None);
    }

    /// The up and down keys move to "the card nearest directly above / below". With the serial
    /// number ±1, it would jump diagonally because of the wrapping.
    #[test]
    fn vertical_movement_picks_the_nearest_card_in_the_next_row() {
        let m = model(vec![section(HomeSectionId::Drives, 6)]); // 4 per row
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        // Directly below the 2nd card of the 1st row (index 1) is the 2nd card of the 2nd row
        // (index 5).
        assert_eq!(l.vertical_neighbor(1, true), Some(5));
        assert_eq!(l.vertical_neighbor(5, false), Some(1));
        // There is nothing above the first row, and nothing below the last row.
        assert_eq!(l.vertical_neighbor(0, false), None);
        assert_eq!(l.vertical_neighbor(4, true), None);
    }

    /// At a position where the row has no card directly below (the last row is short), it shifts
    /// to the nearest card in that row.
    #[test]
    fn vertical_movement_falls_back_to_the_closest_card_in_a_short_row() {
        let m = model(vec![section(HomeSectionId::Drives, 5)]); // the 2nd row has only 1
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        assert_eq!(
            l.vertical_neighbor(3, true),
            Some(4),
            "to the only card of the last row"
        );
    }

    /// Scroll following. If visible it does not move, and if out of view it moves by the minimum
    /// amount.
    #[test]
    fn reveal_offset_moves_the_minimum_amount() {
        let m = model(vec![section(HomeSectionId::Drives, 12)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let viewport = 200;
        let max = (l.content_height - viewport).max(0);
        // The first one is visible.
        assert_eq!(l.reveal_offset(0, 0, viewport, max), 0);
        // A row below is aligned to the bottom edge.
        let last = l.cards.len() - 1;
        let rect = l.card_rect(last).unwrap();
        assert_eq!(
            l.reveal_offset(last, 0, viewport, max),
            (rect.y + rect.height - viewport).min(max)
        );
        // When going back up, it is aligned to the top = **that card's top edge**, not the start
        // of the page (going back to the start would move extra by the heading).
        assert_eq!(
            l.reveal_offset(0, max, viewport, max),
            l.card_rect(0).unwrap().y
        );
    }

    /// The internal parts of a card fit inside the card. If they stick out, the text of adjacent
    /// cards overlaps.
    #[test]
    fn card_parts_stay_inside_the_card() {
        let met = metrics();
        for (rect, has_bar) in [
            (
                Rect {
                    x: 20,
                    y: 40,
                    width: met.drive_card.0,
                    height: met.drive_card.1,
                },
                true,
            ),
            (
                Rect {
                    x: 20,
                    y: 40,
                    width: met.file_card.0,
                    height: met.file_card.1,
                },
                false,
            ),
        ] {
            let parts = card_parts(rect, has_bar, |v| v);
            for (name, part) in [
                ("icon", parts.icon),
                ("title", parts.title),
                ("subtitle", parts.subtitle),
                ("bar", parts.bar),
            ] {
                assert!(part.x >= rect.x, "{name} sticks out to the left");
                assert!(
                    part.x + part.width <= rect.x + rect.width,
                    "{name} sticks out to the right"
                );
                assert!(part.y >= rect.y, "{name} sticks out above");
                assert!(
                    part.y + part.height <= rect.y + rect.height,
                    "{name} sticks out below"
                );
            }
        }
    }

    /// A card without a bar reports a height of 0 (a form from which the drawing side can judge
    /// "there is none"). Returning an arbitrary rectangle would draw only the groove of a
    /// capacity bar on a folder card.
    #[test]
    fn a_card_without_a_bar_reports_zero_height() {
        let met = metrics();
        let rect = Rect {
            x: 0,
            y: 0,
            width: met.folder_card.0,
            height: met.folder_card.1,
        };
        assert_eq!(card_parts(rect, false, |v| v).bar.height, 0);
        assert!(card_parts(rect, true, |v| v).bar.height > 0);
    }

    /// The heading and the subtitle do not overlap vertically (if they overlapped, the 2 lines
    /// would be drawn in the same place and get crushed).
    #[test]
    fn title_and_subtitle_do_not_overlap() {
        let met = metrics();
        for (w, h, has_bar) in [
            (met.drive_card.0, met.drive_card.1, true),
            (met.file_card.0, met.file_card.1, false),
        ] {
            let parts = card_parts(
                Rect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                },
                has_bar,
                |v| v,
            );
            assert!(
                parts.subtitle.y >= parts.title.y + parts.title.height,
                "the heading and the subtitle overlap"
            );
        }
    }

    /// When a card is taller than the viewport, it is aligned to the top edge (aligning to the
    /// bottom edge would hide the heading).
    #[test]
    fn a_card_taller_than_the_viewport_is_aligned_to_its_top() {
        let m = model(vec![section(HomeSectionId::Drives, 3)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let rect = l.card_rect(0).unwrap();
        let viewport = rect.height / 2;
        assert_eq!(l.reveal_offset(0, 0, viewport, l.content_height), rect.y);
    }
}
