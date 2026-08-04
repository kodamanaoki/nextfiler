//! ホーム画面（#681）のカード配置。Win32 に触れない純粋な `i32` 幾何演算だけを持つ。
//!
//! セクション見出しの下にカードを左から並べ、幅が足りなくなったら折り返す（Files の Home と
//! 同じ流し込み）。カード寸法はセクションごとに違う——ドライブは容量バーを抱えるので背が高く、
//! ピン留めは名前だけなので小さい。
//!
//! 座標は**コンテンツ座標**（先頭を y=0 とし、スクロール量を引かない）で返す。スクロールは
//! 描画時に引くだけにしておくと、レイアウトの再計算がリサイズとモデル差し替えのときだけで済む。
//!
//! DPI スケーリングは [`HomeMetrics::scaled`] で外から与える（本層はスケール後の px しか扱わない、
//! [`Layouter`](crate::presentation::itemviews::layouter::Layouter) と同じ約束）。

use crate::application::home_model::{HomeModel, HomeSectionId};
use crate::presentation::itemviews::layouter::Rect;

/// レイアウト定数（96 DPI 基準の論理ピクセル）。
///
/// 角丸 4px は Fluent の `ControlCornerRadius`（#671 / Issue #681 の対応方針 3）。カード寸法は
/// 「ドライブ名＋容量バー＋空き容量テキスト」「フォルダー名 1 行」「ファイル名＋所在 1 行」が
/// 収まる最小に寄せてある。
pub const PAGE_PADDING_X: i32 = 20;
pub const PAGE_PADDING_TOP: i32 = 16;
pub const PAGE_PADDING_BOTTOM: i32 = 20;
/// 見出しの行の高さ（テキストとその下の余白を含む）。
pub const SECTION_HEADER_HEIGHT: i32 = 32;
/// 直前のセクションの最終行とその次の見出しの間。
pub const SECTION_GAP: i32 = 16;
/// カード同士の間隔（横・縦とも）。
pub const CARD_GAP: i32 = 10;
/// カードの角丸半径。
pub const CARD_RADIUS: i32 = 4;

/// スケール後のレイアウト寸法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeMetrics {
    pub page_padding_x: i32,
    pub page_padding_top: i32,
    pub page_padding_bottom: i32,
    pub section_header_height: i32,
    pub section_gap: i32,
    pub card_gap: i32,
    pub card_radius: i32,
    /// ドライブカード `(幅, 高さ)`。
    pub drive_card: (i32, i32),
    /// ピン留め（フォルダー）カード `(幅, 高さ)`。
    pub folder_card: (i32, i32),
    /// 最近のファイルカード `(幅, 高さ)`。
    pub file_card: (i32, i32),
}

impl HomeMetrics {
    /// 論理ピクセル → 実ピクセルの変換（`Theme::scale`）を与えて組み立てる。
    pub fn scaled(scale: impl Fn(i32) -> i32) -> Self {
        Self {
            page_padding_x: scale(PAGE_PADDING_X),
            page_padding_top: scale(PAGE_PADDING_TOP),
            page_padding_bottom: scale(PAGE_PADDING_BOTTOM),
            section_header_height: scale(SECTION_HEADER_HEIGHT),
            section_gap: scale(SECTION_GAP),
            card_gap: scale(CARD_GAP),
            card_radius: scale(CARD_RADIUS),
            // 幅は「1 ペインに 2 枚並ぶこと」を下限に実測で決めた。単一ペイン・150% DPI・
            // 1024px 幅の窓で、ビューのクライアント幅は 749px、そこから**縦スクロールバー**
            // （実測 26px）とページ余白 60px を引いて内容幅が 663px（論理 442px）になる。
            // 232px でも 220px でも 2 枚目が入らず 1 列に落ちた（スクロールバーぶんを
            // 見落としていた）。210px なら 2 枚（210*2 + 間隔 10 = 430 ≤ 442）収まる。
            drive_card: (scale(210), scale(84)),
            folder_card: (scale(168), scale(52)),
            file_card: (scale(210), scale(52)),
        }
    }

    /// セクション種別ごとのカード寸法。
    pub fn card_size(&self, id: HomeSectionId) -> (i32, i32) {
        match id {
            HomeSectionId::Drives => self.drive_card,
            HomeSectionId::Pinned => self.folder_card,
            HomeSectionId::Recent => self.file_card,
        }
    }
}

/// 配置済みの見出し 1 つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedHeader {
    /// [`HomeModel::sections`] の添字。
    pub section_index: usize,
    pub rect: Rect,
}

/// 配置済みのカード 1 枚。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedCard {
    /// 全セクションを通した**通し番号**（セクション順・カード順にフラット化したもの）。
    /// フォーカス・ホバー・ヒットテストはこの番号で扱う。
    pub card_index: usize,
    /// [`HomeModel::sections`] の添字。
    pub section_index: usize,
    /// セクション内の添字。
    pub index_in_section: usize,
    pub rect: Rect,
}

/// ページ全体の配置結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeLayout {
    pub headers: Vec<PlacedHeader>,
    pub cards: Vec<PlacedCard>,
    /// 下端の余白まで含めた総コンテンツ高（px）。スクロール範囲の分母。
    pub content_height: i32,
}

/// モデルとビューポート幅からカードを流し込む。
///
/// 1 行に並ぶ枚数は `(内容幅 + カード間隔) / (カード幅 + カード間隔)` で、**最低 1 枚**。
/// 最低 1 を割らないと、ペインを極端に狭めたときに 0 除算やカードの消失が起きる（狭いときは
/// はみ出したまま 1 枚を並べる。横スクロールは持たない）。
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

/// 1 行に並ぶカード枚数（最低 1）。
fn columns_per_row(content_width: i32, card_width: i32, gap: i32) -> usize {
    (((content_width + gap) / (card_width + gap)).max(1)) as usize
}

/// カード内側の余白（96 DPI 基準）。
pub const CARD_PADDING: i32 = 10;
/// カード内のアイコンの一辺（96 DPI 基準）。システムイメージリストの大アイコンと同寸。
pub const CARD_ICON_SIZE: i32 = 32;
/// 容量バーの高さ（96 DPI 基準）。
pub const CAPACITY_BAR_HEIGHT: i32 = 6;

/// カード 1 枚の内部パーツの矩形（すべてコンテンツ座標）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardParts {
    /// アイコン（正方形）。
    pub icon: Rect,
    /// 見出し（1 行）。
    pub title: Rect,
    /// 副題（1 行）。容量文言・ファイルの所在。無い場合も矩形は返る（描かなければよい）。
    pub subtitle: Rect,
    /// 容量バー。`has_bar` が false のときは高さ 0。
    pub bar: Rect,
}

/// カード矩形を内部パーツへ割り付ける。
///
/// `has_bar` が true（ドライブカード）のときは「アイコン＋見出し」の下にバーと容量文言を敷く
/// 2 段組、false のときはアイコンの右に見出しと副題を積む 1 段組。`scale` は
/// [`HomeMetrics::scaled`] と同じ論理 px → 実 px の変換。
pub fn card_parts(rect: Rect, has_bar: bool, scale: impl Fn(i32) -> i32) -> CardParts {
    let pad = scale(CARD_PADDING);
    let icon_size = scale(CARD_ICON_SIZE);
    let bar_h = scale(CAPACITY_BAR_HEIGHT);
    let text_x = rect.x + pad * 2 + icon_size;
    let text_w = (rect.x + rect.width - pad - text_x).max(0);

    if has_bar {
        // 上段: アイコン＋ドライブ名。下段: 容量バー → 空き容量テキスト。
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
        // アイコンは縦中央、右に見出しと副題を積む。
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
    /// 通し番号のカード矩形（コンテンツ座標）。
    pub fn card_rect(&self, card_index: usize) -> Option<Rect> {
        self.cards.get(card_index).map(|c| c.rect)
    }

    /// ビューポート座標 `(x, y)` に当たるカードの通し番号。カードの外（余白・見出し）は `None`。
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

    /// `card_index` の全体が見えるための最小スクロール量（px）。既に見えているならそのまま返す。
    ///
    /// カードがビューポートより高い場合（極端な縮小時）は**上端合わせ**にする。下端合わせにすると
    /// カードの見出しが隠れて何のカードか分からなくなる。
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

    /// 上下キーの移動先。**同じ行の中では x 中心が最も近いカード**を選ぶ。
    ///
    /// 通し番号を ±1 する（＝左右キーと同じ）ようにすると、折り返しの都合で真上・真下ではない
    /// カードへ飛ぶ。`down` が false なら上方向。移動先が無ければ `None`。
    pub fn vertical_neighbor(&self, card_index: usize, down: bool) -> Option<usize> {
        let from = self.card_rect(card_index)?;
        let from_center = from.x + from.width / 2;
        // 直近の別の行（上/下で最も近い y）を求め、その行の中から x 中心が近いものを選ぶ。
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

    /// スケールなし（96 DPI 相当）の寸法。
    fn metrics() -> HomeMetrics {
        HomeMetrics::scaled(|v| v)
    }

    /// ドライブカードが 1 行 4 枚並ぶビューポート幅。
    ///
    /// 内容幅 = 1000 - 20*2 = 960、`(960 + 10) / (210 + 10)` = 4。折り返しと上下移動の
    /// テストはこの「4 枚/行」を前提に書いてあるので、**カード幅を変えたらここで揃える**
    /// （下の [`four_cards_per_row_at_the_test_width`] が前提そのものを検査する）。
    const FOUR_COLUMN_WIDTH: i32 = 1000;

    /// テストの前提（1 行 4 枚）が成り立っていること。これが崩れると、折り返し・上下移動の
    /// テストが**別の配置を検査したまま緑**になる。
    #[test]
    fn four_cards_per_row_at_the_test_width() {
        let m = model(vec![section(HomeSectionId::Drives, 4)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let row0 = l.cards[0].rect.y;
        assert_eq!(
            l.cards.iter().filter(|c| c.rect.y == row0).count(),
            4,
            "テスト幅で 1 行 4 枚になっていない"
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

    /// 通し番号はセクション順・カード順のフラット化。ヒットテストとフォーカスがこの番号を
    /// 共有するので、ここがずれると「押したカードと違う場所が開く」。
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

    /// 幅が足りなくなったら折り返す（1 行 4 枚 = [`FOUR_COLUMN_WIDTH`]）。
    #[test]
    fn cards_wrap_at_the_viewport_width() {
        let m = model(vec![section(HomeSectionId::Drives, 6)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let row0_y = l.cards[0].rect.y;
        assert!(
            l.cards[..4].iter().all(|c| c.rect.y == row0_y),
            "1 行目は 4 枚"
        );
        assert!(l.cards[4].rect.y > row0_y, "5 枚目は次の行へ折り返す");
        assert_eq!(l.cards[4].rect.x, l.cards[0].rect.x, "折り返しは左端から");
    }

    /// どれだけ狭くても 1 行 1 枚は並べる（0 枚にすると 0 除算・カード消失になる）。
    #[test]
    fn a_narrow_viewport_still_places_one_card_per_row() {
        let m = model(vec![section(HomeSectionId::Drives, 3)]);
        let l = layout(&m, &metrics(), 40);
        assert_eq!(l.cards.len(), 3);
        let ys: Vec<_> = l.cards.iter().map(|c| c.rect.y).collect();
        assert!(ys[0] < ys[1] && ys[1] < ys[2], "全カードが縦に積まれる");
    }

    /// カード寸法はセクションごとに違う（ドライブは容量バーのぶん背が高い）。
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

    /// セクションは重ならず、見出し → カード → 次の見出し の順に下へ積まれる。
    #[test]
    fn sections_stack_without_overlapping() {
        let m = model(vec![
            section(HomeSectionId::Drives, 5), // 4 枚/行 → 2 行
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
            "2 つ目の見出しが 1 つ目のカードに食い込んでいる"
        );
        assert!(l.cards[5].rect.y >= l.headers[1].rect.y + met.section_header_height);
        assert!(
            l.content_height >= l.cards[5].rect.y + l.cards[5].rect.height,
            "総高がカードの下端に届いていない"
        );
    }

    /// 空のモデルでもレイアウトは成立する（プレースホルダーだけを出す状態）。
    #[test]
    fn an_empty_model_has_no_cards() {
        let l = layout(&HomeModel::default(), &metrics(), FOUR_COLUMN_WIDTH);
        assert!(l.cards.is_empty() && l.headers.is_empty());
        assert!(l.content_height > 0, "余白ぶんの高さは残る");
    }

    /// ヒットテストはスクロール量を加味する。カードの外（見出し・余白）は当たらない。
    #[test]
    fn hit_test_accounts_for_scrolling() {
        let m = model(vec![section(HomeSectionId::Drives, 2)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let r = l.cards[0].rect;
        assert_eq!(l.hit_test(r.x + 1, r.y + 1, 0), Some(0));
        // 同じ画面座標でも、下へスクロールしていれば別の（あるいは無い）位置を指す。
        assert_eq!(l.hit_test(r.x + 1, r.y + 1, r.height * 10), None);
        // スクロール後にカードの位置へ当てれば当たる。
        assert_eq!(l.hit_test(r.x + 1, r.y + 1 - 5, 5), Some(0));
        // 見出しの行はカードではない。
        assert_eq!(l.hit_test(r.x + 1, l.headers[0].rect.y + 1, 0), None);
    }

    /// 上下キーは「真上・真下に最も近いカード」へ動く。通し番号 ±1 だと折り返しで斜めに飛ぶ。
    #[test]
    fn vertical_movement_picks_the_nearest_card_in_the_next_row() {
        let m = model(vec![section(HomeSectionId::Drives, 6)]); // 4 枚/行
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        // 1 行目の 2 枚目（index 1）の真下は 2 行目の 2 枚目（index 5）。
        assert_eq!(l.vertical_neighbor(1, true), Some(5));
        assert_eq!(l.vertical_neighbor(5, false), Some(1));
        // 1 行目から上、最終行から下は無い。
        assert_eq!(l.vertical_neighbor(0, false), None);
        assert_eq!(l.vertical_neighbor(4, true), None);
    }

    /// 行に真下のカードが無い位置（最終行が短い）では、その行で最も近いカードへ寄せる。
    #[test]
    fn vertical_movement_falls_back_to_the_closest_card_in_a_short_row() {
        let m = model(vec![section(HomeSectionId::Drives, 5)]); // 2 行目は 1 枚だけ
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        assert_eq!(
            l.vertical_neighbor(3, true),
            Some(4),
            "最終行の唯一のカードへ"
        );
    }

    /// スクロール追従。見えていれば動かさず、外れていれば最小量だけ動かす。
    #[test]
    fn reveal_offset_moves_the_minimum_amount() {
        let m = model(vec![section(HomeSectionId::Drives, 12)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let viewport = 200;
        let max = (l.content_height - viewport).max(0);
        // 先頭は見えている。
        assert_eq!(l.reveal_offset(0, 0, viewport, max), 0);
        // 下の行は下端合わせ。
        let last = l.cards.len() - 1;
        let rect = l.card_rect(last).unwrap();
        assert_eq!(
            l.reveal_offset(last, 0, viewport, max),
            (rect.y + rect.height - viewport).min(max)
        );
        // 上へ戻るときは上端合わせ＝**そのカードの上端**であって、ページの先頭ではない
        // （先頭まで戻すと、見出しぶん余計に動く）。
        assert_eq!(
            l.reveal_offset(0, max, viewport, max),
            l.card_rect(0).unwrap().y
        );
    }

    /// カードの内部パーツはカードの内側に収まる。はみ出すとカード同士で文字が重なる。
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
                assert!(part.x >= rect.x, "{name} が左へはみ出している");
                assert!(
                    part.x + part.width <= rect.x + rect.width,
                    "{name} が右へはみ出している"
                );
                assert!(part.y >= rect.y, "{name} が上へはみ出している");
                assert!(
                    part.y + part.height <= rect.y + rect.height,
                    "{name} が下へはみ出している"
                );
            }
        }
    }

    /// バーを持たないカードでは高さ 0 を返す（描画側が「無い」と判断できる形）。
    /// 適当な矩形を返すと、フォルダーカードに容量バーの溝だけが描かれてしまう。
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

    /// 見出しと副題は縦に重ならない（重なると 2 行が同じ場所に描かれて潰れる）。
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
                "見出しと副題が重なっている"
            );
        }
    }

    /// カードがビューポートより高いときは上端合わせ（下端合わせだと見出しが隠れる）。
    #[test]
    fn a_card_taller_than_the_viewport_is_aligned_to_its_top() {
        let m = model(vec![section(HomeSectionId::Drives, 3)]);
        let l = layout(&m, &metrics(), FOUR_COLUMN_WIDTH);
        let rect = l.card_rect(0).unwrap();
        let viewport = rect.height / 2;
        assert_eq!(l.reveal_offset(0, 0, viewport, l.content_height), rect.y);
    }
}
