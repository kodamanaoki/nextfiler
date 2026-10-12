//! 詳細タブ（#1507）：サイドペイン上端のタブ帯と、詳細（メタデータ）の描画。
//!
//! 新しい窓は持たない。プレビューホストの表示モードとして、同じ窓の上端に［詳細｜プレビュー］の
//! タブ帯を描き、`Details` の間だけ内容領域へ [`InfoView`] を描く。タブ帯の矩形計算は
//! 描画と当たり判定で**同じ純関数**（[`tab_rects`]）を引く——別々に計算すると、見えている
//! タブと反応するタブがずれる。

use super::{HostState, PaintCtx, details_end_y, draw_details, line_height, padding};
use crate::domain::config::SidePaneTab;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, Ellipse, FillRect, GetDC, GetStockObject, HBRUSH, HDC, HGDIOBJ, NULL_PEN,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

/// 詳細タブに描く内容。i18n 済みの文字列だけを持ち、ホストは受け取ったまま描く
/// （コンポーネントを i18n 非依存に保つ）。
///
/// 行の追加（タグ等）で拡張しやすいよう、見出しと（ラベル, 値）の並びだけの素な形にしてある。
#[derive(Clone, Debug)]
pub struct InfoView {
    /// 見出し（名前・件数など）。1 行・末尾省略で描く。
    pub title: String,
    /// 情報行（ラベル, 値）の並び。
    pub rows: Vec<(String, String)>,
    /// 行の下に描くタグのセクション（#1507）。`None` はセクションごと出さない
    /// （タグ機能が使えない・対象が無い）。
    pub tags: Option<InfoTagSection>,
}

/// 詳細タブのタグのセクション。文言は i18n 済みで受け取り、ホストは i18n に依存しない。
#[derive(Clone, Debug)]
pub struct InfoTagSection {
    /// 見出し（「タグ」）。
    pub heading: String,
    /// タグが 1 つも無いときに淡色で添える文言（「タグなし」）。
    pub none_label: String,
    /// 末尾の追加チップの表示（「＋」）。
    pub add_label: String,
    /// 並べるタグ。
    pub tags: Vec<InfoTag>,
}

/// タグチップ 1 件。
#[derive(Clone, Debug)]
pub struct InfoTag {
    /// タグ ID（クリックで開く／外すときにメイン窓へ渡す）。
    pub id: String,
    pub name: String,
    /// 色の丸。`None`（ハイコントラスト・設定で色が無効）なら丸を描かない。
    pub color: Option<COLORREF>,
    /// 「×」（外す）を出すか。押せば見た目が変わるときだけ（ルール由来のみのタグは出さない）。
    pub removable: bool,
}

/// チップの当たり先。`usize` は [`InfoTagSection::tags`] の添字。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChipKind {
    /// チップの本体（タグへ移動する）。
    Open(usize),
    /// チップ右端の「×」（外す）。
    Remove(usize),
    /// 末尾の「＋」（付与のポップアップ）。
    Add,
}

/// 描画矩形と当たり先の組。描画と当たり判定は同じ [`tag_chip_layout`] の結果を引く。
#[derive(Clone, Copy, Debug)]
pub(super) struct ChipRect {
    pub kind: ChipKind,
    pub rect: RECT,
}

/// チップ配置の寸法（DPI 換算済み）。
struct ChipMetrics {
    /// チップの高さ。
    height: i32,
    /// チップ内の余白（左右）。
    pad: i32,
    /// 丸と名前の間・チップ同士の隙間。
    gap: i32,
    /// 色の丸の直径。
    dot: i32,
    /// 「×」の幅。
    remove_w: i32,
}

fn chip_metrics(dpi: u32) -> ChipMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    ChipMetrics {
        height: line_height(dpi) + scale(4),
        pad: scale(6),
        gap: scale(4),
        dot: scale(8),
        remove_w: line_height(dpi),
    }
}

/// タグのチップを並べる（描画と当たり判定の共通の源）。
///
/// - `area`: 詳細の描画領域。`top`: 最初の行の上端。`lead_w`: 先頭に残す幅（タグが無いときの
///   「タグなし」の文言。0 なら残さない）。
/// - `chips`: タグごとの（名前の描画幅, 「×」を出すか）。`add_text_w`: 「＋」の文字の幅。
/// - 幅が足りなければ折り返す。**領域の下端に収まらない行は返さない**（描かない・当たらない。
///   スクロールはしない）。**「＋」は必ず残す**——収まらなかったら、最後に収まった行の末尾に置く
///   （入らなければその行の最後のチップを落として置く）。タグを付けられなくなるのを防ぐ。
///   領域に 1 行ぶんも無いときだけ何も返さない。
pub(super) fn tag_chip_layout(
    area: &RECT,
    dpi: u32,
    top: i32,
    lead_w: i32,
    chips: &[(i32, bool)],
    add_text_w: i32,
) -> Vec<ChipRect> {
    let m = chip_metrics(dpi);
    let avail = (area.right - area.left).max(1);
    let mut out = Vec::with_capacity(chips.len() * 2 + 1);
    let mut x = area.left + if lead_w > 0 { lead_w + m.gap } else { 0 };
    let mut y = top;
    let mut at_row_start = lead_w <= 0;
    let first_x = x;
    if top + m.height > area.bottom {
        return out;
    }
    let add_w = (add_text_w + 2 * m.pad).min(avail);
    let items = chips
        .iter()
        .enumerate()
        .map(|(i, (text_w, removable))| {
            let body = m.pad + m.dot + m.gap + text_w + m.pad;
            (Some(i), body, if *removable { m.remove_w } else { 0 })
        })
        .chain(std::iter::once((None, add_text_w + 2 * m.pad, 0)));
    for (index, body, remove) in items {
        let w = (body + remove).min(avail);
        if !at_row_start && x + w > area.right {
            x = area.left;
            y += m.height + m.gap;
        }
        if y + m.height > area.bottom {
            break;
        }
        let rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + m.height,
        };
        match index {
            Some(i) if remove > 0 => {
                let split = (rect.right - remove).max(rect.left);
                out.push(ChipRect {
                    kind: ChipKind::Open(i),
                    rect: RECT {
                        right: split,
                        ..rect
                    },
                });
                out.push(ChipRect {
                    kind: ChipKind::Remove(i),
                    rect: RECT {
                        left: split,
                        ..rect
                    },
                });
            }
            Some(i) => out.push(ChipRect {
                kind: ChipKind::Open(i),
                rect,
            }),
            None => out.push(ChipRect {
                kind: ChipKind::Add,
                rect,
            }),
        }
        x += w + m.gap;
        at_row_start = false;
    }
    if !out.iter().any(|c| c.kind == ChipKind::Add) {
        // 下端で打ち切った: 最後に収まったチップの右に「＋」を置く。入らなければそのチップを
        // 落としていく（先頭まで落としても行頭には必ず置ける）。
        let (mut ax, mut ay) = out
            .last()
            .map_or((first_x, top), |c| (c.rect.right + m.gap, c.rect.top));
        while ax + add_w > area.right && !out.is_empty() {
            let Some(popped) = out.pop() else { break };
            let mut left = popped.rect.left;
            if let ChipKind::Remove(i) = popped.kind
                && out.last().is_some_and(|c| c.kind == ChipKind::Open(i))
                && let Some(open) = out.pop()
            {
                left = open.rect.left;
            }
            (ax, ay) = (left, popped.rect.top);
        }
        out.push(ChipRect {
            kind: ChipKind::Add,
            rect: RECT {
                left: ax,
                top: ay,
                right: ax + add_w,
                bottom: ay + m.height,
            },
        });
    }
    out
}

/// `(x, y)` が当たるチップ。隙間・領域外は `None`。
pub(super) fn chip_at(layout: &[ChipRect], x: i32, y: i32) -> Option<ChipRect> {
    layout
        .iter()
        .find(|c| x >= c.rect.left && x < c.rect.right && y >= c.rect.top && y < c.rect.bottom)
        .copied()
}

/// キーボードで選べるチップ（#2611）。配置のうち `Open` と `Add` だけを並び順で残す——
/// 「×」は本体と同じチップの右半分なので別の停止点にしない（`Delete` で外す）。
/// 収まらず配置から落ちたチップは、マウスと同じくキーでも選べない。
pub(super) fn chip_stops(layout: &[ChipRect]) -> Vec<ChipRect> {
    layout
        .iter()
        .filter(|c| !matches!(c.kind, ChipKind::Remove(_)))
        .copied()
        .collect()
}

/// チップの選択を 1 歩動かす操作（#2611）。`NFPV_CHIP_STEP` の `wparam` に載せる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipStep {
    /// 1 つ前へ（`←`）。
    Prev,
    /// 1 つ次へ（`→`）。
    Next,
    /// 先頭へ（`Home`）。
    First,
    /// 末尾（「＋」）へ（`End`）。
    Last,
}

impl ChipStep {
    /// `wparam` へ載せる順（[`Self::from_wparam`] と対）。**並べ替えると私有メッセージの
    /// 意味が変わる**ので、足すときは末尾へ足す（`ImageOp` と同じ流儀）。
    const ALL: [ChipStep; 4] = [
        ChipStep::Prev,
        ChipStep::Next,
        ChipStep::First,
        ChipStep::Last,
    ];

    /// 私有メッセージの `wparam` へ載せる値。
    pub fn to_wparam(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    /// `wparam` から戻す。範囲外は `None`（知らない値では何もしない）。
    pub fn from_wparam(wparam: usize) -> Option<Self> {
        Self::ALL.get(wparam).copied()
    }
}

/// 選択中のチップ `cur`（`len` 個の停止点のうち）を `step` だけ動かした先。**端で止まる**
/// （折り返さない）。`len == 0` なら 0。`cur` が範囲外でも先に範囲内へ丸める。
pub(super) fn step_chip_focus(cur: usize, len: usize, step: ChipStep) -> usize {
    let Some(last) = len.checked_sub(1) else {
        return 0;
    };
    let cur = cur.min(last);
    match step {
        ChipStep::Prev => cur.saturating_sub(1),
        ChipStep::Next => (cur + 1).min(last),
        ChipStep::First => 0,
        ChipStep::Last => last,
    }
}

/// 詳細の描画領域（本体の内側）。描画と当たり判定が同じ矩形を引く。
fn info_area(client: &RECT, state: &HostState) -> RECT {
    let body = body_client(client, state.dpi);
    let pad = padding(state.dpi);
    let left = body.left + 1 + pad;
    RECT {
        left,
        top: body.top + pad,
        right: (body.right - pad).max(left),
        bottom: (body.bottom - pad).max(body.top + pad),
    }
}

/// タグのセクションの配置。見出しの上端・「タグなし」の文言の矩形・チップ。
struct TagSectionLayout {
    heading_top: i32,
    none_rect: Option<RECT>,
    chips: Vec<ChipRect>,
}

/// セクションの配置を求める。`hdc` には描画に使うフォントを選択済みであること。
unsafe fn tag_section_layout(
    hdc: HDC,
    area: &RECT,
    state: &HostState,
    info: &InfoView,
    section: &InfoTagSection,
) -> TagSectionLayout {
    let lh = line_height(state.dpi);
    let rows_end = details_end_y(area, state.dpi, info.rows.len());
    let heading_top = rows_end + lh / 2;
    let top = heading_top + lh;
    // SAFETY: 呼び出し側が有効な DC・選択済みフォントを渡す（この関数の契約）。
    let measure = |text: &str| unsafe { crate::presentation::text_draw::measure_width(hdc, text) };
    let lead_w = if section.tags.is_empty() {
        measure(&section.none_label)
    } else {
        0
    };
    let widths: Vec<(i32, bool)> = section
        .tags
        .iter()
        .map(|t| (measure(&t.name), t.removable))
        .collect();
    let chips = tag_chip_layout(
        area,
        state.dpi,
        top,
        lead_w,
        &widths,
        measure(&section.add_label),
    );
    let none_rect = (lead_w > 0).then_some(RECT {
        left: area.left,
        top,
        right: (area.left + lead_w).min(area.right),
        bottom: top + chip_metrics(state.dpi).height,
    });
    TagSectionLayout {
        heading_top,
        none_rect,
        chips,
    }
}

/// 詳細タブのタグのチップの配置（詳細タブでタグのセクションがあるときだけ `Some`）。
///
/// 描画と同じ [`tag_section_layout`] を引く。測るのに DC が要るので `hwnd` から一時的に取る。
/// 当たり判定（[`chip_at`]）とキーボード操作（[`chip_stops`]）の共通の源。
pub(super) unsafe fn chip_layout(
    hwnd: HWND,
    client: &RECT,
    state: &HostState,
) -> Option<Vec<ChipRect>> {
    if state.tab != SidePaneTab::Details {
        return None;
    }
    let info = state.info.as_ref()?;
    let section = info.tags.as_ref()?;
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let layout = tag_section_layout(hdc, &info_area(client, state), state, info, section);
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
        ReleaseDC(Some(hwnd), hdc);
        Some(layout.chips)
    }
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

/// 詳細タブの本体（見出し＋ラベル/値の二列＋タグのセクション）を描く。内容（画像・本文）は描かない。
///
/// `focused`: ホスト自身にフォーカスがあるか。真のとき、キーで選んでいるチップに太い枠を描く（#2611）。
pub(super) unsafe fn draw_info(hdc: HDC, client: &RECT, state: &HostState, focused: bool) {
    let Some(info) = state.info.as_ref() else {
        return;
    };
    let area = info_area(client, state);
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
        if let Some(section) = info.tags.as_ref() {
            let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
            draw_tag_section(hdc, &area, state, info, section, focused);
            if let Some(old) = old {
                SelectObject(hdc, old);
            }
        }
    }
}

/// タグのセクション（見出し・チップ）を描く。配置は [`tag_section_layout`]（当たり判定と共通）。
///
/// `focused` が真なら、キーで選んでいるチップ（[`chip_stops`] の `chip_focus` 番目）の外周を
/// `colors.text` の 2px で囲む。通常の枠は 1px の `colors.border` なので、色の差が潰れる
/// ハイコントラストでも太さで区別できる。
unsafe fn draw_tag_section(
    hdc: HDC,
    area: &RECT,
    state: &HostState,
    info: &InfoView,
    section: &InfoTagSection,
    focused: bool,
) {
    unsafe {
        let layout = tag_section_layout(hdc, area, state, info, section);
        let lh = line_height(state.dpi);
        let m = chip_metrics(state.dpi);
        let colors = &state.colors;
        if layout.heading_top + lh > area.bottom {
            return;
        }
        let text_at = |text: &str, rc: &RECT, color: COLORREF, align| {
            SetTextColor(hdc, color);
            let mut rc = *rc;
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rc,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        };
        let left_align = windows::Win32::Graphics::Gdi::DT_LEFT;
        text_at(
            &section.heading,
            &RECT {
                left: area.left,
                top: layout.heading_top,
                right: area.right,
                bottom: layout.heading_top + lh,
            },
            colors.muted,
            left_align,
        );
        if let Some(rc) = layout.none_rect {
            text_at(&section.none_label, &rc, colors.muted, left_align);
        }
        let border = CreateSolidBrush(colors.border);
        // `t` px の枠（上下左右の 4 辺、`rc` の内側へ）。
        let frame_with = |rc: &RECT, brush: HBRUSH, t: i32| {
            for edge in [
                RECT {
                    bottom: rc.top + t,
                    ..*rc
                },
                RECT {
                    top: rc.bottom - t,
                    ..*rc
                },
                RECT {
                    right: rc.left + t,
                    ..*rc
                },
                RECT {
                    left: rc.right - t,
                    ..*rc
                },
            ] {
                FillRect(hdc, &edge, brush);
            }
        };
        let frame = |rc: &RECT| frame_with(rc, border, 1);
        // 枠は「×」を含むチップ全体を囲む（本体の右隣に「×」が続く）。
        let whole = |chip: &ChipRect| match chip.kind {
            ChipKind::Open(i) if section.tags[i].removable => RECT {
                right: chip.rect.right + m.remove_w,
                ..chip.rect
            },
            _ => chip.rect,
        };
        for chip in &layout.chips {
            let rc = chip.rect;
            match chip.kind {
                ChipKind::Open(i) => {
                    let tag = &section.tags[i];
                    frame(&whole(chip));
                    let mut text_left = rc.left + m.pad;
                    if let Some(color) = tag.color {
                        let dot_top = rc.top + (rc.bottom - rc.top - m.dot) / 2;
                        let brush = CreateSolidBrush(color);
                        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
                        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                        let _ = Ellipse(
                            hdc,
                            text_left,
                            dot_top,
                            text_left + m.dot + 1,
                            dot_top + m.dot + 1,
                        );
                        SelectObject(hdc, old_pen);
                        SelectObject(hdc, old_brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                    text_left += m.dot + m.gap;
                    text_at(
                        &tag.name,
                        &RECT {
                            left: text_left,
                            right: (rc.right - m.pad).max(text_left),
                            ..rc
                        },
                        colors.text,
                        left_align,
                    );
                }
                ChipKind::Remove(_) => {
                    text_at("\u{00D7}", &rc, colors.muted, DT_CENTER);
                }
                ChipKind::Add => {
                    frame(&rc);
                    text_at(&section.add_label, &rc, colors.text, DT_CENTER);
                }
            }
        }
        if focused {
            let stops = chip_stops(&layout.chips);
            if let Some(stop) = stops.get(state.chip_focus.min(stops.len().saturating_sub(1))) {
                let ring = CreateSolidBrush(colors.text);
                frame_with(&whole(stop), ring, 2);
                let _ = DeleteObject(HGDIOBJ(ring.0));
            }
        }
        let _ = DeleteObject(HGDIOBJ(border.0));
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

    fn area(width: i32, height: i32) -> RECT {
        RECT {
            left: 10,
            top: 40,
            right: 10 + width,
            bottom: 40 + height,
        }
    }

    fn center(rc: &RECT) -> (i32, i32) {
        ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2)
    }

    /// 描画に使う矩形の中心と四隅は対応する種別に当たり、チップ間の隙間・領域外は何にも当たらない。
    /// 狭い領域で 2 行目へ折り返すケースを含む（96 / 144 DPI）。
    #[test]
    fn chip_hit_test() {
        for dpi in [96u32, 144] {
            let a = area(200 * dpi as i32 / 96, 400);
            // 名前幅 60・×あり / 名前幅 60・×なし / 名前幅 60・×あり（ここで 2 行目へ）。
            let chips = [(60, true), (60, false), (60, true)];
            let layout = tag_chip_layout(&a, dpi, a.top, 0, &chips, 10);
            let kinds: Vec<ChipKind> = layout.iter().map(|c| c.kind).collect();
            assert_eq!(
                kinds,
                vec![
                    ChipKind::Open(0),
                    ChipKind::Remove(0),
                    ChipKind::Open(1),
                    ChipKind::Open(2),
                    ChipKind::Remove(2),
                    ChipKind::Add,
                ],
                "dpi={dpi}"
            );
            let top_row = layout[0].rect.top;
            assert!(
                layout.iter().any(|c| c.rect.top > top_row),
                "dpi={dpi}: 狭い領域では折り返して 2 行目ができること"
            );
            for c in &layout {
                let r = c.rect;
                for (x, y) in [
                    center(&r),
                    (r.left, r.top),
                    (r.right - 1, r.bottom - 1),
                    (r.left, r.bottom - 1),
                    (r.right - 1, r.top),
                ] {
                    assert_eq!(
                        chip_at(&layout, x, y).map(|h| h.kind),
                        Some(c.kind),
                        "dpi={dpi} {:?} ({x},{y})",
                        c.kind
                    );
                }
                assert!(r.left >= a.left && r.right <= a.right, "領域の幅に収まる");
            }
            // 同じ行で隣り合うチップの間の隙間。
            let first = layout[1].rect; // 0 番の ×
            let next = layout[2].rect; // 1 番の本体
            assert!(next.left > first.right, "チップ間に隙間がある");
            assert_eq!(
                chip_at(&layout, first.right, center(&first).1).map(|h| h.kind),
                None,
                "dpi={dpi}: 隙間は何にも当たらない"
            );
            // 領域外（左・上・下・右）。
            let (cx, cy) = center(&layout[0].rect);
            assert!(chip_at(&layout, a.left - 1, cy).is_none());
            assert!(chip_at(&layout, cx, layout[0].rect.top - 1).is_none());
            assert!(chip_at(&layout, a.right, cy).is_none());
            assert!(chip_at(&layout, cx, a.bottom + 100).is_none());
        }
    }

    /// 領域の下端に収まらない行は返さないが、「＋」は必ず残る（最後に収まった行の末尾へ。入らなければ
    /// その行の最後のチップを落として置く）。タグが無いときは先頭に「タグなし」の幅を残して
    /// 「＋」だけが並ぶ。領域が 1 行ぶんも無いときだけ何も返さない。
    #[test]
    fn chips_below_the_area_are_dropped_and_the_empty_case_keeps_the_lead() {
        let a = area(200, 24);
        let chips = vec![(60, false); 30];
        let layout = tag_chip_layout(&a, 96, a.top, 0, &chips, 10);
        assert!(
            layout.iter().all(|c| c.rect.bottom <= a.bottom),
            "下端を超える行は返さない"
        );
        assert_eq!(
            layout.last().map(|c| c.kind),
            Some(ChipKind::Add),
            "収まらなくても「＋」は残る"
        );
        assert_eq!(layout.iter().filter(|c| c.kind == ChipKind::Add).count(), 1);
        let m = chip_metrics(96);
        let add = layout.last().expect("add");
        assert!(
            add.rect.right <= a.right,
            "「＋」は領域の右端に収まる（最後のチップを落として置く）"
        );
        assert!(
            layout
                .iter()
                .filter(|c| c.kind != ChipKind::Add)
                .all(|c| c.rect.right <= add.rect.left || c.rect.top != add.rect.top),
            "同じ行のチップと重ならない"
        );
        assert_eq!(add.rect.bottom - add.rect.top, m.height);

        // 1 行ぶんも無い領域では何も返さない。
        let tiny = area(200, 1);
        assert!(tag_chip_layout(&tiny, 96, tiny.top, 0, &chips, 10).is_empty());

        let a = area(200, 100);
        let layout = tag_chip_layout(&a, 96, a.top, 50, &[], 10);
        assert_eq!(layout.len(), 1);
        assert_eq!(layout[0].kind, ChipKind::Add);
        assert!(layout[0].rect.left >= a.left + 50, "文言の右に置く");
    }

    /// 「×」の半分は停止点に混ざらず、「＋」は常に末尾に残る。混ざると `←` `→` が同じチップの
    /// 本体と「×」を別々に止まり、「×」の上で `Enter` が効かなくなる。
    #[test]
    fn chip_stops_skip_remove_halves_and_keep_add_last() {
        let a = area(400, 400);
        let layout = tag_chip_layout(&a, 96, a.top, 0, &[(60, true), (60, false), (60, true)], 10);
        assert!(
            layout.iter().any(|c| matches!(c.kind, ChipKind::Remove(_))),
            "前提: 配置には × がある"
        );
        let kinds: Vec<ChipKind> = chip_stops(&layout).iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ChipKind::Open(0),
                ChipKind::Open(1),
                ChipKind::Open(2),
                ChipKind::Add
            ]
        );
        // タグが無くても「＋」だけは選べる。
        let empty = tag_chip_layout(&a, 96, a.top, 50, &[], 10);
        assert_eq!(
            chip_stops(&empty)
                .iter()
                .map(|c| c.kind)
                .collect::<Vec<_>>(),
            vec![ChipKind::Add]
        );
    }

    /// 端で折り返さない・範囲外を返さない・空では 0。`wparam` の往復も確かめる。
    #[test]
    fn step_chip_focus_stops_at_both_ends() {
        use ChipStep::{First, Last, Next, Prev};
        assert_eq!(step_chip_focus(0, 3, Prev), 0, "先頭の前は先頭");
        assert_eq!(step_chip_focus(2, 3, Next), 2, "末尾の次は末尾");
        assert_eq!(step_chip_focus(1, 3, Prev), 0);
        assert_eq!(step_chip_focus(1, 3, Next), 2);
        assert_eq!(step_chip_focus(2, 3, First), 0);
        assert_eq!(step_chip_focus(0, 3, Last), 2);
        assert_eq!(step_chip_focus(9, 3, Prev), 1, "範囲外は丸めてから動かす");
        assert_eq!(step_chip_focus(9, 3, Next), 2);
        for step in [Prev, Next, First, Last] {
            assert_eq!(step_chip_focus(5, 0, step), 0, "空なら 0: {step:?}");
            assert_eq!(ChipStep::from_wparam(step.to_wparam()), Some(step));
        }
        assert_eq!(ChipStep::from_wparam(ChipStep::ALL.len()), None);
        assert_eq!(ChipStep::from_wparam(usize::MAX), None);
    }

    const TEST_COLORS: crate::presentation::components::preview_host::PreviewColors =
        crate::presentation::components::preview_host::PreviewColors {
            bg: COLORREF(0x00FF_FFFF),
            text: COLORREF(0x0000_00FF),
            muted: COLORREF(0x0080_8080),
            border: COLORREF(0x0000_FF00),
            warning: COLORREF(0x0000_80FF),
            dark: false,
        };

    /// 詳細タブでタグ（1 件目は「×」付き、2 件目は無し）と「＋」を出したホストと、その親窓。
    /// パレットは OS のハイコントラストを拾わないよう直接与える。
    fn details_host_with_two_tags() -> (
        HWND,
        crate::presentation::components::preview_host::PreviewHost,
    ) {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only な親ウィンドウ");
        let mut host =
            crate::presentation::components::preview_host::PreviewHost::create(parent, TEST_COLORS)
                .expect("プレビューホスト");
        let tag = |id: &str, name: &str, removable: bool| InfoTag {
            id: id.into(),
            name: name.into(),
            color: None,
            removable,
        };
        host.set_info(Some(InfoView {
            title: "t".into(),
            rows: vec![],
            tags: Some(InfoTagSection {
                heading: "Tags".into(),
                none_label: "none".into(),
                add_label: "+".into(),
                tags: vec![tag("a", "alpha", true), tag("b", "beta", false)],
            }),
        }));
        host.set_tab(SidePaneTab::Details);
        (parent, host)
    }

    /// 選択中の停止点の解決。「×」の矩形は removable なタグの `Open(i)` のときだけ付く。
    #[test]
    fn selected_chip_resolves_the_remove_half_only_for_removable_tags() {
        use crate::presentation::components::preview_host::{chip_key_state, selected_chip};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (parent, mut host) = details_host_with_two_tags();
        let hwnd = host.hwnd;
        // クライアント矩形から配置を測るので、実寸を与える。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MoveWindow(hwnd, 0, 0, 300, 600, false)
                .expect("サイズ変更");
        }
        let state = unsafe { &mut *host.state };
        for (focus, kind, remove, keys) in [
            (
                0,
                ChipKind::Open(0),
                Some(ChipKind::Remove(0)),
                (true, true),
            ),
            (1, ChipKind::Open(1), None, (true, false)),
            (2, ChipKind::Add, None, (true, false)),
        ] {
            state.chip_focus = focus;
            let (stop, rm) = unsafe { selected_chip(hwnd, state) }.expect("停止点");
            assert_eq!(stop.kind, kind, "focus={focus}");
            assert_eq!(rm.map(|r| r.kind), remove, "focus={focus}");
            assert_eq!(
                unsafe { chip_key_state(hwnd, state) },
                keys,
                "focus={focus}"
            );
        }
        host.set_tab(SidePaneTab::Preview);
        let state = unsafe { &*host.state };
        assert_eq!(unsafe { chip_key_state(hwnd, state) }, (false, false));
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// フォーカス枠の画素。フォーカスあり: 選択チップの外周 2px が `text` 色で、**他のチップには
    /// 描かない**。なし: 外周 1px が `border` 色で、2px 目は `text` 色でない（太さで区別できる）。
    #[test]
    fn the_selected_chip_gets_a_two_pixel_text_colored_ring_only_while_focused() {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetPixel,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let colors = TEST_COLORS;
        let (parent, host) = details_host_with_two_tags();
        let client = client(300, 600);
        let state = unsafe { &mut *host.state };
        let layout = unsafe { chip_layout(host.hwnd, &client, state) }.expect("チップの配置");
        let stops = chip_stops(&layout);
        assert_eq!(
            stops.iter().map(|c| c.kind).collect::<Vec<_>>(),
            [ChipKind::Open(0), ChipKind::Open(1), ChipKind::Add]
        );

        // 各停止点の（左辺 1px 目・2px 目、上辺 1px 目・2px 目）。
        let mut pixels = |focus: usize, focused: bool| -> Vec<[COLORREF; 4]> {
            state.chip_focus = focus;
            unsafe {
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, 300, 600);
                let old = SelectObject(dc, HGDIOBJ(bmp.0));
                let bg = CreateSolidBrush(colors.bg);
                FillRect(dc, &client, bg);
                let _ = DeleteObject(HGDIOBJ(bg.0));
                draw_info(dc, &client, state, focused);
                let got = stops
                    .iter()
                    .map(|s| {
                        let (mid_x, mid_y) = center(&s.rect);
                        [
                            GetPixel(dc, s.rect.left, mid_y),
                            GetPixel(dc, s.rect.left + 1, mid_y),
                            GetPixel(dc, mid_x, s.rect.top),
                            GetPixel(dc, mid_x, s.rect.top + 1),
                        ]
                    })
                    .collect();
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
                got
            }
        };
        for focus in [0, 1, 2] {
            let got = pixels(focus, true);
            for (i, px) in got.iter().enumerate() {
                if i == focus {
                    assert_eq!(
                        *px, [colors.text; 4],
                        "focus={focus}: 選択チップは外周 2px が text 色"
                    );
                } else {
                    assert_eq!(
                        px[0], colors.border,
                        "focus={focus}: チップ {i} の左辺 1px 目"
                    );
                    assert_eq!(
                        px[2], colors.border,
                        "focus={focus}: チップ {i} の上辺 1px 目"
                    );
                    assert_ne!(
                        px[1], colors.text,
                        "focus={focus}: チップ {i} の左辺 2px 目"
                    );
                    assert_ne!(
                        px[3], colors.text,
                        "focus={focus}: チップ {i} の上辺 2px 目"
                    );
                }
            }
        }
        for (i, px) in pixels(1, false).iter().enumerate() {
            assert_eq!(
                px[0], colors.border,
                "フォーカスなし: チップ {i} の左辺 1px 目"
            );
            assert_eq!(
                px[2], colors.border,
                "フォーカスなし: チップ {i} の上辺 1px 目"
            );
            assert_ne!(
                px[1], colors.text,
                "フォーカスなし: チップ {i} の左辺 2px 目"
            );
            assert_ne!(
                px[3], colors.text,
                "フォーカスなし: チップ {i} の上辺 2px 目"
            );
        }
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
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
