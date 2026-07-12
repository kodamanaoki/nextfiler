//! `ItemListView` の描画一式（ヘッダー・行・チェックボックス・展開トグル・ドロップ先ハイライト）。
//!
//! `WM_PAINT` から呼ばれる [`paint`] を起点に、オフスクリーン DC へヘッダー → 行 →
//! ドロップ先ハイライトの順で描き、最後に `BitBlt` で転送する（ダブルバッファリング）。
//! 色は [`ViewState::palette`](super::ViewState) が持つ [`Palette`](super::Palette) から取り、
//! 幾何は [`Layouter`] と [`LayoutMetrics`] に従う。
//!
//! チェックボックスの矩形計算 [`checkbox_rect`] は描画とヒットテストで同一でなければならないため、
//! ここに置いて [`input`](super::input) から参照する。

use super::*;

/// 内部 D&D（#587）のドロップ先ハイライトを描く。`Row` はフォルダ行/ノード行の枠、`View` は
/// ビュー外周（行領域）の枠。
fn draw_drop_highlight(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    width: i32,
    height: i32,
) {
    let color = state.palette.accent;
    let header_h = state.metrics.header_height;
    match state.drop_highlight {
        DropHighlight::None => {}
        DropHighlight::Row(index) => {
            if let Some(rect) = state.layouter.row_rect(index) {
                let top = rect.y.max(header_h);
                let bottom = (rect.y + rect.height).min(height);
                if bottom > top {
                    draw_frame(
                        hdc,
                        RECT {
                            left: 0,
                            top,
                            right: width,
                            bottom,
                        },
                        color,
                    );
                }
            }
        }
        DropHighlight::View => {
            draw_frame(
                hdc,
                RECT {
                    left: 0,
                    top: header_h,
                    right: width,
                    bottom: height,
                },
                color,
            );
        }
    }
}

/// 2px 幅の枠を `color` で描く（`FrameRect` を内側へ 2 重に）。
fn draw_frame(hdc: windows::Win32::Graphics::Gdi::HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let _ = FrameRect(hdc, &rect, brush);
        let inner = RECT {
            left: rect.left + 1,
            top: rect.top + 1,
            right: rect.right - 1,
            bottom: rect.bottom - 1,
        };
        let _ = FrameRect(hdc, &inner, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// `WM_PAINT` 本体。ダブルバッファでヘッダーと可視行を描く。
pub(super) fn paint(hwnd: HWND, state: &ViewState) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let width = client.right;
        let height = client.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width.max(1), height.max(1));
        let old_bmp = SelectObject(mem_dc, bmp.into());

        // 背景全面塗り。
        let bg_brush = CreateSolidBrush(state.palette.bg);
        FillRect(mem_dc, &client, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        let old_font = SelectObject(mem_dc, state.font.into());
        SetBkMode(mem_dc, BACKGROUND_MODE(TRANSPARENT.0));

        // ヘッダーを先に描く（ツリーモードはヘッダー無しなので省略）。
        if state.metrics.header_height > 0 {
            draw_header(mem_dc, state, width);
        }

        // 行はヘッダーより下にだけ描く（クリップ）。
        // フォーカスの有無で選択色を変える（非アクティブペインは淡色＝ネイティブ LV と同じ）。
        let has_focus = GetFocus() == hwnd;
        let header_h = state.metrics.header_height;
        IntersectClipRect(mem_dc, 0, header_h, width, height);
        draw_rows(mem_dc, state, has_focus);
        SelectClipRgn(mem_dc, None);

        // 内部 D&D（#587）のドロップ先ハイライト（行枠 / ビュー外周枠）。
        draw_drop_highlight(mem_dc, state, width, height);

        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// 列ヘッダー（背景・ラベル・区切り線）を描く。
fn draw_header(hdc: windows::Win32::Graphics::Gdi::HDC, state: &ViewState, width: i32) {
    unsafe {
        let header_h = state.metrics.header_height;
        let header_rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: header_h,
        };
        let bg = CreateSolidBrush(state.palette.header_bg);
        FillRect(hdc, &header_rect, bg);
        let _ = DeleteObject(bg.into());

        SetTextColor(hdc, state.palette.header_text);
        let grid = CreateSolidBrush(state.palette.grid);

        // ソート中の列と方向（#540 Phase 2）。一致する列ヘッダーに ▲/▼ を描く。
        let active_sort = state
            .model
            .as_deref()
            .map(|m| (Column::from_sort_role(m.sort_role()), m.descending()));
        // インジケータが占める右端の予約幅（三角幅 + 余白）。アクティブ列はテキストをこの分だけ
        // 詰めて描き、右揃え（サイズ列）でも文字と三角が重ならないようにする。
        let indicator_reserve = SORT_INDICATOR_WIDTH * state.dpi as i32 / 96;

        let mut x = 0;
        for (i, spec) in state.metrics.columns.iter().enumerate() {
            let label = state.headers.get(i).map(String::as_str).unwrap_or("");
            let is_active = active_sort.is_some_and(|(c, _)| c == spec.column);
            // アクティブ列はインジケータ分だけテキスト右端を内側へ詰める。
            let text_right = if is_active {
                x + spec.width - CELL_PADDING - indicator_reserve
            } else {
                x + spec.width - CELL_PADDING
            };
            let cell = RECT {
                left: x + CELL_PADDING,
                top: 0,
                right: text_right,
                bottom: header_h,
            };
            draw_text(hdc, label, cell, spec.right_aligned);
            // ソート中の列にはラベル右側へ昇順/降順インジケータを描く。
            if let Some((_, descending)) = active_sort.filter(|_| is_active) {
                draw_sort_indicator(hdc, x + spec.width, header_h, descending, state);
            }
            // 列右端の縦区切り線。
            let sep = RECT {
                left: x + spec.width - 1,
                top: 0,
                right: x + spec.width,
                bottom: header_h,
            };
            FillRect(hdc, &sep, grid);
            x += spec.width;
        }

        // ヘッダー下辺の境界線。
        let bottom = RECT {
            left: 0,
            top: header_h - 1,
            right: width,
            bottom: header_h,
        };
        FillRect(hdc, &bottom, grid);
        let _ = DeleteObject(grid.into());
    }
}

/// ソート中の列ヘッダーへ昇順（▲）/ 降順（▼）の三角インジケータを描く（#540 Phase 2）。
/// `col_right` は当該列の右端 x（区切り線位置）。三角は区切り線の手前に縦中央で配置する。
fn draw_sort_indicator(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    col_right: i32,
    header_h: i32,
    descending: bool,
    state: &ViewState,
) {
    unsafe {
        let scale = |v: i32| v * state.dpi as i32 / 96;
        let half_w = scale(4); // 三角の半幅
        let h = scale(4); // 三角の高さ
        // 右端の区切り線手前に収める。中心 x と上下端 y。
        let cx = col_right - CELL_PADDING - half_w;
        let cy = header_h / 2;
        let (top, bottom) = (cy - h / 2, cy + h / 2);
        // 昇順 ▲: 頂点が上。降順 ▼: 頂点が下。
        let pts = if descending {
            [
                POINT {
                    x: cx - half_w,
                    y: top,
                },
                POINT {
                    x: cx + half_w,
                    y: top,
                },
                POINT { x: cx, y: bottom },
            ]
        } else {
            [
                POINT { x: cx, y: top },
                POINT {
                    x: cx - half_w,
                    y: bottom,
                },
                POINT {
                    x: cx + half_w,
                    y: bottom,
                },
            ]
        };
        let brush = CreateSolidBrush(state.palette.header_text);
        let old_brush = SelectObject(hdc, brush.into());
        // 枠線も塗りと同色にして 1px の縁取りが目立たないようにする。
        let pen = CreatePen(PS_SOLID, 1, state.palette.header_text);
        let old_pen = SelectObject(hdc, pen.into());
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// 可視範囲の行（選択背景・チェックボックス・アイコン＋各列テキスト・フォーカス枠）を描く。
/// モデルからは可視行だけ `data()` で引く。
fn draw_rows(hdc: windows::Win32::Graphics::Gdi::HDC, state: &ViewState, has_focus: bool) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    unsafe {
        // 描画サイズは **ウィンドウ DPI 基準**（100% = 16px）に固定する。システムイメージリストの
        // アイコンはシステム DPI 依存（例: 150% で 24px）でウィンドウ DPI と不一致になり得るため、
        // `ImageList_GetIcon` で実 HICON を取り出し `DrawIconEx` でこの枠サイズへスケール描画して
        // 行高に収め、ラベルとの被りも防ぐ。`ImageList_DrawEx` の dx/dy はソース左上の切り出し幅と
        // して効きスケールにならない（DPI 不一致時にアイコンが欠ける）ため使わない。
        let icon_size = ICON_SIZE * state.dpi as i32 / 96;
        let (icon_w, icon_h) = (icon_size, icon_size);
        let total_width = state.layouter.total_columns_width();
        // 選択・hover の配色（#731）: リストは Explorer 実測（ライト=アクセント淡色/ダーク=無彩色
        // ＋アクティブ選択のみアクセント 1px 枠）、ツリーは WinUI NavigationView 準拠の subtle
        // グレー（選択と hover は同じ面色で、選択はアクセントインジケーターで区別する）。
        // フォーカスなし（非アクティブペイン）は淡色で選択を描き、アクティブと区別する。
        let is_tree = state.mode == ViewMode::Tree;
        let sel_bg = match (is_tree, has_focus) {
            (true, true) => state.palette.tree_sel_bg,
            (true, false) => state.palette.tree_sel_bg_inactive,
            (false, true) => state.palette.sel_bg,
            (false, false) => state.palette.sel_bg_inactive,
        };
        let hover_bg = if is_tree {
            state.palette.tree_sel_bg
        } else {
            state.palette.hover_bg
        };
        let sel_brush = CreateSolidBrush(sel_bg);
        let hover_brush = CreateSolidBrush(hover_bg);
        let sel_stroke_brush = CreateSolidBrush(state.palette.sel_stroke);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        let (first, last) = state.layouter.visible_range();

        for index in first..last {
            let Some(row_rect) = state.layouter.row_rect(index) else {
                continue;
            };
            let Some(roles) = model.data(index) else {
                continue;
            };
            let row_y = row_rect.y;
            let row_h = row_rect.height;
            let selected = state.selection.is_selected(index);

            // 選択・hover のハイライト背景（フルロー, #731）。リストの選択は Explorer 準拠で
            // アクティブ時のみアクセント 1px 枠を重ね、ツリー（ナビゲーション相当）は枠なしで
            // 左端へアクセントのインジケーターを描く。hover は枠なしの面のみ（選択が優先）。
            let bg = RECT {
                left: 0,
                top: row_y,
                right: total_width,
                bottom: row_y + row_h,
            };
            if selected {
                FillRect(hdc, &bg, sel_brush);
                if is_tree {
                    draw_selection_indicator(hdc, row_y, row_h, state.dpi, state.palette.accent);
                } else if has_focus {
                    let _ = FrameRect(hdc, &bg, sel_stroke_brush);
                }
            } else if !state.dragging && state.hot_index == Some(index) {
                FillRect(hdc, &bg, hover_brush);
            }
            SetTextColor(hdc, state.palette.text);

            let mut x = 0;
            for spec in &state.metrics.columns {
                if spec.column == Column::Name {
                    // 名前列の先頭: List はチェックボックス、Tree は展開トグル。
                    let indent = state.layouter.indent_x(roles.level);
                    let glyph = checkbox_rect(state, x, row_y, row_h, indent);
                    if state.mode == ViewMode::Tree {
                        if roles.expandable {
                            draw_expander(hdc, glyph, roles.expanded, state.palette);
                        }
                    } else {
                        draw_checkbox(hdc, glyph, state.selection.is_checked(index), state.palette);
                    }
                    let cb = glyph;
                    let icon_x = cb.right + CELL_PADDING;
                    let icon_y = row_y + (row_h - icon_h) / 2;
                    // 実 HICON を取り出し DrawIconEx で icon_w×icon_h（ウィンドウ DPI 基準）へ
                    // スケール描画する。GDI の補間が効き、ソースサイズに関わらず欠けずに収まる。
                    // 解決済み override は安定 ID（source index）キー。差分で表示 index が
                    // ずれても正しいアイテムのアイコンを引く (#548)。ツリーは stable_id 既定が
                    // index 恒等で icon_overrides は空のため placeholder（data() 畳み込み済み）を使う。
                    let icon_key = model.stable_id(index).unwrap_or(index);
                    let icon_index =
                        effective_icon(&state.icon_overrides, icon_key, roles.icon_index);
                    // CUSTOM_ICON_BASE 以上はカスタム（SVG）専用リスト、それ以外は
                    // システムイメージリストから引く（複製スナップショットは使わない）。
                    let icon = if icon_index >= CUSTOM_ICON_BASE {
                        match state.custom_image_list {
                            Some(list) => ImageList_GetIcon(
                                list,
                                icon_index - CUSTOM_ICON_BASE,
                                ILD_TRANSPARENT,
                            ),
                            None => HICON::default(),
                        }
                    } else {
                        ImageList_GetIcon(state.image_list, icon_index, ILD_TRANSPARENT)
                    };
                    if !icon.is_invalid() {
                        let _ = DrawIconEx(
                            hdc, icon_x, icon_y, icon, icon_w, icon_h, 0, None, DI_NORMAL,
                        );
                        let _ = DestroyIcon(icon);
                    }
                    let text_left = icon_x + icon_w + CELL_PADDING;
                    let cell = RECT {
                        left: text_left,
                        top: row_y,
                        right: x + spec.width - CELL_PADDING,
                        bottom: row_y + row_h,
                    };
                    draw_text(hdc, &roles.name, cell, false);
                } else {
                    let cell = RECT {
                        left: x + CELL_PADDING,
                        top: row_y,
                        right: x + spec.width - CELL_PADDING,
                        bottom: row_y + row_h,
                    };
                    draw_text(
                        hdc,
                        cell_text(spec.column, &roles),
                        cell,
                        spec.right_aligned,
                    );
                }
                x += spec.width;
            }

            // キーボードフォーカス行（カレント行）の 1px 実線枠（ライト黒 / ダーク #C3C3C3）を
            // 行全体に。選択枠と同じ矩形へ後描きするため、重なったときはフォーカス枠が勝つ
            // （Explorer と同じ合成, #731）。ネイティブ LV 同様、ビューがフォーカスを持つときだけ描く。
            if has_focus && state.selection.current() == Some(index) {
                let focus = RECT {
                    left: 0,
                    top: row_y,
                    right: total_width,
                    bottom: row_y + row_h,
                };
                let _ = FrameRect(hdc, &focus, focus_brush);
            }
        }
        let _ = DeleteObject(sel_brush.into());
        let _ = DeleteObject(hover_brush.into());
        let _ = DeleteObject(sel_stroke_brush.into());
        let _ = DeleteObject(focus_brush.into());
    }
}

/// 名前列内のチェックボックス glyph の矩形。`col_x` は名前列の左端 x。
pub(super) fn checkbox_rect(
    state: &ViewState,
    col_x: i32,
    row_y: i32,
    row_h: i32,
    indent: i32,
) -> RECT {
    let size = (CHECKBOX_SIZE * state.dpi as i32 / 96).max(1);
    let left = col_x + CELL_PADDING + indent;
    let top = row_y + (row_h - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

/// チェック時のレ点（✓）だけを GDI で描く。
///
/// ツリーの選択行の左端へアクセントのインジケーター（角丸の細い縦棒）を描く。
///
/// Fluent では選択そのものは控えめなグレー面が担い、アクセントはこの棒だけに現れる
/// （Explorer のナビゲーションペインと同じ）。行の塗りをアクセントにはしない。
fn draw_selection_indicator(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    row_y: i32,
    row_h: i32,
    dpi: u32,
    color: COLORREF,
) {
    let scale = |v: i32| (v * dpi as i32) / 96;
    let width = scale(3).max(2);
    let left = scale(2).max(1);
    // 以下いずれも 96 DPI 換算。WinUI の NavigationView は行高 40 に対し 16（比率 0.4）だが、
    // 本ビューの行高は 20 とその半分しかない。同じ比率だと 8 まで縮んで埋もれ、逆に絶対値 16 を
    // そのまま使うと行高の 8 割を占めて棒に見えない。中間の 2/3（≒ 13）を採る。
    let height = (row_h * 2 / 3).max(1);
    let top = row_y + (row_h - height) / 2;
    unsafe {
        let rgn = CreateRoundRectRgn(left, top, left + width, top + height, width, width);
        let brush = CreateSolidBrush(color);
        let _ = FillRgn(hdc, rgn, brush);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(rgn.into());
    }
}

/// 現行ネイティブ ListView の state image と同じく、枠は描かず未チェック時は無表示。
/// `rect` は名前列先頭のチェック領域（ヒットテストと共通の矩形）。
fn draw_checkbox(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    checked: bool,
    palette: Palette,
) {
    if !checked {
        return;
    }
    unsafe {
        // レ点。左中ほど → 下端 → 右上 の 2 線分。
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let check_pen: HPEN = CreatePen(PS_SOLID, 2, palette.text);
        let old = SelectObject(hdc, HGDIOBJ(check_pen.0));
        let pts = [
            POINT {
                x: rect.left + w / 5,
                y: rect.top + h / 2,
            },
            POINT {
                x: rect.left + w * 2 / 5,
                y: rect.bottom - h / 5,
            },
            POINT {
                x: rect.right - w / 6,
                y: rect.top + h / 5,
            },
        ];
        let _ = Polyline(hdc, &pts);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(check_pen.0));
    }
}

/// ツリーの展開トグル（折り畳み = ▶ / 展開 = ▼）を `rect` 内に小さな塗り三角で描く。
///
/// `rect` はチェックボックスと共通の glyph 矩形で、ヒットテスト（[`click_in_expander`]）と一致する。
fn draw_expander(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    expanded: bool,
    palette: Palette,
) {
    unsafe {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let s = (w.min(h) * 6 / 10).max(4);
        let cx = rect.left + w / 2;
        let cy = rect.top + h / 2;
        let half = s / 2;
        let pts = if expanded {
            // ▼ 下向き。
            [
                POINT {
                    x: cx - half,
                    y: cy - half,
                },
                POINT {
                    x: cx + half,
                    y: cy - half,
                },
                POINT {
                    x: cx,
                    y: cy + half,
                },
            ]
        } else {
            // ▶ 右向き。
            [
                POINT {
                    x: cx - half,
                    y: cy - half,
                },
                POINT {
                    x: cx + half,
                    y: cy,
                },
                POINT {
                    x: cx - half,
                    y: cy + half,
                },
            ]
        };
        let brush = CreateSolidBrush(palette.text);
        let pen: HPEN = CreatePen(PS_SOLID, 1, palette.text);
        let old_brush = SelectObject(hdc, brush.into());
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// 1 セルのテキストを単一行・垂直中央・末尾省略で描く。
fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    right_aligned: bool,
) {
    if text.is_empty() || rect.right <= rect.left {
        return;
    }
    let align = if right_aligned { DT_RIGHT } else { DT_LEFT };
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        DrawTextW(
            hdc,
            &mut buf,
            &mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}
