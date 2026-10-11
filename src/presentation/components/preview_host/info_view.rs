//! 詳細タブ（#1507）：サイドペイン上端のタブ帯と、詳細（メタデータ）の描画。
//!
//! 新しい窓は持たない。プレビューホストの表示モードとして、同じ窓の上端に［詳細｜プレビュー］の
//! タブ帯を描き、`Details` の間だけ内容領域へ [`InfoView`] を描く。タブ帯の矩形計算は
//! 描画と当たり判定で**同じ純関数**（[`tab_rects`]）を引く——別々に計算すると、見えている
//! タブと反応するタブがずれる。

use super::{HostState, PaintCtx, draw_details, line_height, padding};
use crate::domain::config::SidePaneTab;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, FillRect, HDC, HGDIOBJ, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

/// 詳細タブに描く内容。i18n 済みの文字列だけを持ち、ホストは受け取ったまま描く
/// （コンポーネントを i18n 非依存に保つ）。
///
/// 行の追加（タグ等）で拡張しやすいよう、見出しと（ラベル, 値）の並びだけの素な形にしてある。
pub struct InfoView {
    /// 見出し（名前・件数など）。1 行・末尾省略で描く。
    pub title: String,
    /// 情報行（ラベル, 値）の並び。
    pub rows: Vec<(String, String)>,
}

/// タブ帯の高さ（上下パディング＋1 行）。
pub(super) fn tab_strip_height(dpi: u32) -> i32 {
    line_height(dpi) + padding(dpi)
}

/// 選択中タブの下線の太さ（物理 px）。DPI で太らせるが、100% でも 2px 以上にして見落とさない。
pub(super) fn underline_thickness(dpi: u32) -> i32 {
    (2 * dpi as i32 / 96).max(2)
}

/// クライアント矩形からタブ帯を除いた本体。内容・詳細ストリップ・検索バー・本文の EDIT・
/// ハンドラーの holder は全部この矩形の中に割り付ける。矩形が低すぎるときも反転させない。
pub(super) fn body_client(client: &RECT, dpi: u32) -> RECT {
    let top = (client.top + tab_strip_height(dpi)).min(client.bottom.max(client.top));
    RECT { top, ..*client }
}

/// タブ帯の矩形（左端の区切り線 1px の内側）。
pub(super) fn tab_strip_rect(client: &RECT, dpi: u32) -> RECT {
    RECT {
        left: client.left + 1,
        top: client.top,
        right: client.right,
        bottom: body_client(client, dpi).top,
    }
}

/// クライアント座標の `y` がタブ帯の高さ範囲に入っているか。
pub(super) fn in_tab_strip(client: &RECT, dpi: u32, y: i32) -> bool {
    y >= client.top && y < tab_strip_rect(client, dpi).bottom
}

/// 2 つのタブの矩形（左から［詳細］［プレビュー］）。帯の幅を半分ずつに割る。
/// 描画と当たり判定の共通の源。
pub(super) fn tab_rects(client: &RECT, dpi: u32) -> [(SidePaneTab, RECT); 2] {
    let strip = tab_strip_rect(client, dpi);
    let mid = strip.left + (strip.right - strip.left).max(0) / 2;
    [
        (
            SidePaneTab::Details,
            RECT {
                right: mid,
                ..strip
            },
        ),
        (SidePaneTab::Preview, RECT { left: mid, ..strip }),
    ]
}

/// クライアント座標 `(x, y)` が当たるタブ。帯の外・左端の区切り線は `None`。
pub(super) fn tab_at(client: &RECT, dpi: u32, x: i32, y: i32) -> Option<SidePaneTab> {
    tab_rects(client, dpi)
        .into_iter()
        .find(|(_, rc)| x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom)
        .map(|(tab, _)| tab)
}

/// タブ帯を描く。選択中は**太字＋下線**で示し、色（文字色の濃淡）だけに頼らない——
/// ハイコントラストでは淡色と通常色の差が潰れても形で区別できる（#905）。
pub(super) unsafe fn draw_tab_strip(hdc: HDC, client: &RECT, state: &HostState) {
    unsafe {
        let strip = tab_strip_rect(client, state.dpi);
        let line = CreateSolidBrush(state.colors.border);
        // 帯の下端の区切り線（全幅 1px）。
        let sep = RECT {
            top: (strip.bottom - 1).max(strip.top),
            ..strip
        };
        FillRect(hdc, &sep, line);
        let _ = DeleteObject(HGDIOBJ(line.0));

        SetBkMode(hdc, TRANSPARENT);
        let thickness = underline_thickness(state.dpi);
        for (tab, rc) in tab_rects(client, state.dpi) {
            let selected = tab == state.tab;
            let label = match tab {
                SidePaneTab::Details => &state.tab_labels.0,
                SidePaneTab::Preview => &state.tab_labels.1,
            };
            let font = if selected {
                state.fonts.ui_bold.or(state.fonts.ui)
            } else {
                state.fonts.ui
            };
            let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
            SetTextColor(
                hdc,
                if selected {
                    state.colors.text
                } else {
                    state.colors.muted
                },
            );
            let mut text_rc = RECT {
                bottom: (rc.bottom - thickness).max(rc.top),
                ..rc
            };
            crate::presentation::text_draw::draw_text(
                hdc,
                label,
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if let Some(old) = old {
                SelectObject(hdc, old);
            }
            if selected {
                let underline = CreateSolidBrush(state.colors.text);
                let ul = RECT {
                    top: (rc.bottom - thickness).max(rc.top),
                    ..rc
                };
                FillRect(hdc, &ul, underline);
                let _ = DeleteObject(HGDIOBJ(underline.0));
            }
        }
    }
}

/// 詳細タブの本体（見出し＋ラベル/値の二列）を描く。内容（画像・本文）は描かない。
pub(super) unsafe fn draw_info(hdc: HDC, client: &RECT, state: &HostState) {
    let Some(info) = state.info.as_ref() else {
        return;
    };
    let body = body_client(client, state.dpi);
    let pad = padding(state.dpi);
    let left = body.left + 1 + pad;
    let area = RECT {
        left,
        top: body.top + pad,
        right: (body.right - pad).max(left),
        bottom: (body.bottom - pad).max(body.top + pad),
    };
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        draw_details(
            hdc,
            &area,
            &info.title,
            &info.rows,
            state.fonts.ui,
            &PaintCtx {
                colors: &state.colors,
                dpi: state.dpi,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(width: i32, height: i32) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }
    }

    #[test]
    fn the_two_tabs_tile_the_strip_without_a_gap_or_overlap() {
        let c = client(320, 600);
        let strip = tab_strip_rect(&c, 96);
        let [(first, a), (second, b)] = tab_rects(&c, 96);
        assert_eq!(
            (first, second),
            (SidePaneTab::Details, SidePaneTab::Preview)
        );
        assert_eq!(a.left, strip.left);
        assert_eq!(a.right, b.left, "タブの間に隙間も重なりも無い");
        assert_eq!(b.right, strip.right);
        assert_eq!((a.top, a.bottom), (strip.top, strip.bottom));
    }

    /// 描画に使う矩形の内側のどの点を押しても、その矩形のタブに当たる（描画と当たり判定が
    /// 同じ源から導かれていること）。矩形の外・帯の下は何にも当たらない。
    #[test]
    fn a_click_hits_the_tab_that_is_drawn_under_it() {
        for dpi in [96, 144, 192] {
            let c = client(401, 500);
            for (tab, rc) in tab_rects(&c, dpi) {
                for (x, y) in [
                    (rc.left, rc.top),
                    (rc.right - 1, rc.bottom - 1),
                    ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2),
                ] {
                    assert_eq!(tab_at(&c, dpi, x, y), Some(tab), "dpi={dpi} ({x},{y})");
                }
            }
            let strip = tab_strip_rect(&c, dpi);
            assert_eq!(tab_at(&c, dpi, 100, strip.bottom), None, "帯の直下は本体");
            assert_eq!(tab_at(&c, dpi, 0, 1), None, "左端の区切り線");
            assert_eq!(tab_at(&c, dpi, c.right, 1), None, "右の外");
        }
    }

    #[test]
    fn the_strip_scales_with_dpi_and_pushes_the_body_down() {
        let c = client(320, 600);
        assert!(tab_strip_height(144) > tab_strip_height(96));
        assert_eq!(body_client(&c, 96).top, tab_strip_height(96));
        assert_eq!(body_client(&c, 96).bottom, c.bottom);
        assert!(in_tab_strip(&c, 96, 0));
        assert!(!in_tab_strip(&c, 96, tab_strip_height(96)));
        assert!(underline_thickness(96) >= 2);
        assert!(underline_thickness(192) > underline_thickness(96));
    }

    #[test]
    fn a_pane_shorter_than_the_strip_never_inverts_the_body() {
        let c = client(320, 5);
        let body = body_client(&c, 96);
        assert!(body.top <= body.bottom);
        let strip = tab_strip_rect(&c, 96);
        assert!(strip.top <= strip.bottom);
    }
}
