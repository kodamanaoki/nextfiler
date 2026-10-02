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
use crate::presentation::paint::fill_translucent;
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DRAW_TEXT_FORMAT, ExtSelectClipRgn, GetUpdateRgn, HRGN, NULLREGION, RGN_AND,
    RectInRegion,
};

/// 選択・hover バックプレートの配色一式（#682）。行（Detail/Tree）とセル（Grid）で共有する。
///
/// 3 状態（通常 / hover / 選択 / 選択+hover）の色そのものは #675 / #731 が決めたまま。ここが
/// 足すのは「hover が途中まで載っている」状態で、地と hover 色の間を補間して表す。
#[derive(Clone, Copy)]
struct BackplateColors {
    /// 選択行の面。
    selected: COLORREF,
    /// 選択行に hover が乗り切った面。
    selected_hover: COLORREF,
    /// 未選択行に hover が乗り切った面。
    hover: COLORREF,
    /// ハイコントラスト配色か（#905）。未選択行の hover は塗らず、枠で示す。
    high_contrast: bool,
}

impl BackplateColors {
    /// hover の濃さ `alpha`（0..=1）を織り込んだバックプレートの色。`None` は「塗らない」。
    ///
    /// `alpha` の両端は #682 以前の見た目と完全に一致する（0 = hover 前、1 = hover 中）。
    /// フェードは間を埋めるだけで、静止した状態の配色は動かさない。
    ///
    /// **`ground`（hover が 0 のときに見えている地）は行ごとに受け取る。** 交互行色（#1430）で
    /// 帯を敷いた行は地が帯の色なので、ビュー共通の [`Palette::bg`] を始点にすると hover の
    /// 入りぎわ 1 コマだけ帯が消えて地色へ飛ぶ。
    ///
    /// [`Palette::bg`]: super::Palette
    fn fill(&self, selected: bool, alpha: f32, ground: COLORREF) -> Option<COLORREF> {
        if selected {
            // 選択面は hover が無くても塗る。hover ぶんはそこから濃い面へ寄せる。
            return Some(motion::lerp_color(
                self.selected,
                self.selected_hover,
                alpha,
            ));
        }
        // ハイコントラストでは未選択行の hover を塗らない（#905）。行テキストの上へ面が来ると、
        // デコレータ（#887）が色を上書きしうる以上、面に合わせて前景を選び直せる保証が無い。
        if self.high_contrast || alpha <= 0.0 {
            return None;
        }
        Some(motion::lerp_color(ground, self.hover, alpha))
    }
}

/// このビューが交互行色（#1430）の帯を敷くなら、その色。`None` は敷かない。
///
/// **表示モードの門番はここ 1 か所。** 帯を敷くのは詳細（List）表示だけで、グリッドはセルが
/// 格子に並ぶので「1 行おき」に対応する単位が無く、ツリーは階層をインデントで読ませる場所
/// （1 行おきの帯は親子関係と無関係な縞を重ねるだけ）。File Pilot も list / column view に
/// 限って grid view を外している。
///
/// `view_fill` が `None` になるのは設定オフとハイコントラストのときで、その判断は
/// [`Theme::alternating_row_fill`](crate::presentation::theme::Theme::alternating_row_fill) が
/// 持つ。ここはモードだけを見る。
pub(super) fn view_stripe_color(mode: ViewMode, view_fill: Option<COLORREF>) -> Option<COLORREF> {
    if mode != ViewMode::List {
        return None;
    }
    view_fill
}

/// 行 `index` が帯の側か（#1430）。
///
/// 偶奇は**モデルの可視 index** で採る。グループ表示（#880）の見出しは可視 index 空間に存在
/// しないので、グループをまたいでも縞は途切れずに続く（グループごとに数え直すと、見出しの
/// 上下で同じ色が 2 行並ぶ）。
///
/// 塗るのは**奇数行**（2 行目・4 行目…）。先頭行を地のままにしておくと、設定を切ったときと
/// 一覧の上端が一致する。
pub(super) fn row_is_striped(index: usize) -> bool {
    index % 2 == 1
}

/// 項目 `index` に載っている hover の濃さ（#682）。
///
/// ドラッグ中は hover を出さない（#587: ドロップ先ハイライトと二重に光る）。
fn hover_alpha(state: &ViewState, index: usize) -> f32 {
    if state.dnd.dragging {
        0.0
    } else {
        state.hover.fade.alpha(index)
    }
}

/// 内部 D&D（#587）のドロップ先ハイライトを描く。`Row` はフォルダー行/ノード行の枠、`View` は
/// ビュー外周（行領域）の枠。
fn draw_drop_highlight(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    width: i32,
    height: i32,
) {
    let color = state.palette.accent;
    let header_h = state.metrics.header_height;
    match state.dnd.drop_highlight {
        DropHighlight::None => {}
        DropHighlight::Row(index) => {
            // ドロップ先の枠は**そのモードの実幾何**から採る。グリッド（#535）の項目は行ではなく
            // セルで、`row_rect` の行モデル（グループ表示中は見出し行を含む）では位置が合わない。
            // 枠の左右も、行なら全幅・セルならそのセルの幅にする（全幅で描くと、同じセル行に並ぶ
            // 隣の項目までドロップ先に見える）。
            let is_grid = state.mode == ViewMode::Grid;
            let rect = item_rect(state.mode, &state.layouter, index);
            if let Some(rect) = rect {
                let top = rect.y.max(header_h);
                let bottom = (rect.y + rect.height).min(height);
                let (left, right) = if is_grid {
                    (rect.x, rect.x + rect.width)
                } else {
                    (0, width)
                };
                if bottom > top {
                    draw_frame(
                        hdc,
                        RECT {
                            left,
                            top,
                            right,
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
        DropHighlight::Insertion { row, below } => {
            // 行と行の間へ落とす（ピン留めの並べ替え #1899）。**枠ではなく線**にするのは、枠が
            // 「この行の中へ」の意味を既に持っているため。線は行の高さ方向の外に出せないので、
            // 境界をまたいで 2px 分をその行の側へ寄せて描く（隣の行の再描画に依存しない）。
            let Some(rect) = state.layouter.row_rect(row) else {
                return;
            };
            const THICKNESS: i32 = 2;
            let edge = if below { rect.y + rect.height } else { rect.y };
            let top = if below { edge - THICKNESS } else { edge };
            let top = top.max(header_h);
            let bottom = (top + THICKNESS).min(height);
            // 挿入先の階層に合わせて線頭を下げる（ツリーの兄弟の並びを指していることを示す）。
            // 頭打ち後のインデント（#1907）を使う——素の `indent_x` だと深い階層で線だけが
            // 名前セルより右へ出る。
            let left = row_name_cell_geometry(state, row).map_or(0, |g| g.indent);
            if bottom > top && width > left {
                unsafe {
                    let brush = CreateSolidBrush(color);
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left,
                            top,
                            right: width,
                            bottom,
                        },
                        brush,
                    );
                    let _ = DeleteObject(brush.into());
                }
            }
        }
    }
}

/// シェルのオーバーレイ索引 → システムイメージリスト内の画像索引（#898）。
///
/// シェルはオーバーレイ（ショートカットの矢印・同期状態バッジ等）を、アイコンと同じ
/// システムイメージリストの中の 1 枚として持っている。その所在は
/// [`IImageList::GetOverlayImage`] でしか引けないため、COM 呼び出しの結果を UI スレッド内で
/// 覚えておく（索引の割り当てはシェル側で固定。失敗も `None` として覚え、毎描画で再試行しない）。
fn overlay_image_index(overlay: u8) -> Option<i32> {
    use std::cell::RefCell;
    use std::collections::HashMap as StdHashMap;
    thread_local! {
        static CACHE: RefCell<StdHashMap<u8, Option<i32>>> = RefCell::new(StdHashMap::new());
    }
    if overlay == 0 {
        return None;
    }
    CACHE.with(|cache| {
        *cache
            .borrow_mut()
            .entry(overlay)
            .or_insert_with(|| query_overlay_image(overlay))
    })
}

/// [`overlay_image_index`] のキャッシュミス時に 1 回だけ走るシェル問い合わせ。
fn query_overlay_image(overlay: u8) -> Option<i32> {
    unsafe {
        let list: windows::Win32::UI::Controls::IImageList =
            windows::Win32::UI::Shell::SHGetImageList(windows::Win32::UI::Shell::SHIL_SMALL as i32)
                .ok()?;
        list.GetOverlayImage(overlay as i32)
            .ok()
            .filter(|&i| i >= 0)
    }
}

/// グリッド（#535）でシェルのオーバーレイ（#898）を重ねる矩形を求める。
///
/// `drawn` は実際に絵が乗った矩形（サムネイルはアスペクト比維持、大アイコンは枠の 2/3 で、
/// どちらもセルの枠より小さくなり得る）。オーバーレイはその**左下**へ、短辺の半分の正方形で
/// 置く。矩形いっぱいに重ねると矢印が巨大になるためで、下限は `min_size`（詳細表示と同じ
/// 小アイコン 1 個分）、上限は `drawn` の短辺（絵からはみ出させない）。
fn grid_overlay_rect(drawn: Rect, min_size: i32) -> Rect {
    let short = drawn.width.min(drawn.height);
    let size = (short / 2).max(min_size).min(short).max(1);
    Rect {
        x: drawn.x,
        y: drawn.y + drawn.height - size,
        width: size,
        height: size,
    }
}

/// シェル由来のオーバーレイ（#898）を枠 `(x, y, w, h)` へ重ねて描く。
///
/// オーバーレイ画像はベースアイコンと同じ枠（16×16）の中に絵柄（左下の矢印等）が配置された
/// 透明画像としてイメージリストに入っているため、**ベースアイコンと同じ矩形へそのまま重ねる**
/// のが正しい。グリッドのように枠が大きい場合は、呼び出し側が小さめの矩形を左下へ与える。
///
/// `overlay` が 0（既定）なら即 return し、現行描画と完全に一致する。アプリ独自の状態バッジ
/// （#479）が使う隅バッジ [`draw_overlays`] とは表示口が別で、両方描いても衝突しない。
fn draw_shell_overlay(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    image_list: HIMAGELIST,
    overlay: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let Some(image) = overlay_image_index(overlay) else {
        return;
    };
    unsafe {
        // オーバーレイもベースアイコンと同じく実 HICON を取り出して `DrawIconEx` でスケール
        // 描画する（システムイメージリストはシステム DPI 依存でウィンドウ DPI と一致しない）。
        let icon = ImageList_GetIcon(image_list, image, ILD_TRANSPARENT);
        if icon.is_invalid() {
            return;
        }
        let _ = DrawIconEx(hdc, x, y, icon, w, h, 0, None, DI_NORMAL);
        let _ = DestroyIcon(icon);
    }
}

/// 行オーバーレイ/バッジ（#887）をアイコン枠 `(ix, iy, iw, ih)` の隅へ描く。List/Grid 共通。
///
/// `overlays` が空（既定）なら即 return し、現行描画と完全に一致する。状態オーバーレイ（#479）・
/// タグ（#1317）・フォルダー比較マーク（#861）は
/// [`RowDecorator`](crate::application::item_model::RowDecorator) がこの描画リストを
/// [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays) へ積むだけで
/// 表示される。新しい見た目を足すときは [`OverlayKind`] にバリアントを追加し、下の `match` に
/// 1 アームを加える。
///
/// # 同じ隅に複数来たとき（#1317）
///
/// タグは 1 アイテムに何個でも付くので、隅ごとに 1 個という前提では足りない。同じ隅のバッジは
/// **少しずつずらして重ねる**（Finder のリスト表示と同じ見え方）。全部を横に並べないのは、詳細
/// 表示のアイコン枠が 16 論理 px しかなく、2 個目で隣の領域へはみ出すため。
///
/// **アイコン枠に収まる個数までしか描かない。** 溢れたぶんは黙って落ちるので、
/// 付いているタグの全体は「タグ」列とインフォチップ（#896）が受け持つ——バッジは
/// 「何か付いている」ことと主要な 1 つの色を伝えるところまでを担当する。
#[allow(clippy::too_many_arguments)]
fn draw_overlays(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    overlays: &[crate::application::item_model::RowOverlay],
    ix: i32,
    iy: i32,
    iw: i32,
    ih: i32,
    dpi: u32,
) {
    use crate::application::item_model::OverlayCorner;
    if overlays.is_empty() {
        return;
    }
    let icon = RECT {
        left: ix,
        top: iy,
        right: ix + iw,
        bottom: iy + ih,
    };
    for corner in [
        OverlayCorner::TopLeft,
        OverlayCorner::TopRight,
        OverlayCorner::BottomLeft,
        OverlayCorner::BottomRight,
    ] {
        let in_corner: Vec<_> = overlays.iter().filter(|ov| ov.corner == corner).collect();
        if in_corner.is_empty() {
            continue;
        }
        // 枠幅に収まる個数だけ。1 個目は隅そのものなので必ず描く。
        let fits = (iw / overlay_step(dpi) + 1).max(1) as usize;
        let drawn = in_corner.len().min(fits);
        // 後ろから描く＝先頭のバッジが最前面に来る。積む側は重要な順に積めばよい。
        for i in (0..drawn).rev() {
            let rect = overlay_badge_rect(corner, icon, i as i32, dpi);
            draw_overlay_badge(
                hdc,
                in_corner[i],
                rect.left,
                rect.top,
                rect.right - rect.left,
            );
        }
    }
}

/// 隅バッジ（#887）の直径。96dpi 基準 9px を DPI スケールし、アイコン枠が小さくても最低 4px。
fn overlay_diameter(dpi: u32) -> i32 {
    (9 * dpi as i32 / 96).max(4)
}

/// 同じ隅にバッジを重ねるときの間隔（#1317）。径の 1/3 なら、3 個並べても径 + 2 段 ≒ 15px で
/// 16px の枠に収まる。
fn overlay_step(dpi: u32) -> i32 {
    (overlay_diameter(dpi) / 3).max(2)
}

/// 隅 `corner` に積んだ `i` 個目のバッジ（#887）の矩形。アイコン枠は `icon`。
///
/// バッジの中心はアイコン枠の**角そのもの**に置く（Explorer のオーバーレイ流儀）ので、矩形は
/// 枠の外へ半径ぶん出る。重ね（#1317）のずらしは内側向きなので、外へのはみ出しは増えない。
///
/// **部分再描画（#1660）が「この項目を飛ばしてよいか」を測る余裕 [`overlay_bleed`] は、ここと
/// 同じ径から導く。** 片方だけ動かすと、隣の項目だけを無効化したコマでバッジが描き落とされる。
fn overlay_badge_rect(
    corner: crate::application::item_model::OverlayCorner,
    icon: RECT,
    i: i32,
    dpi: u32,
) -> RECT {
    use crate::application::item_model::OverlayCorner;
    let diameter = overlay_diameter(dpi);
    let (cx, cy) = match corner {
        OverlayCorner::TopLeft => (icon.left, icon.top),
        OverlayCorner::TopRight => (icon.right, icon.top),
        OverlayCorner::BottomLeft => (icon.left, icon.bottom),
        OverlayCorner::BottomRight => (icon.right, icon.bottom),
    };
    // ずらす向きは隅の側による（右隅なら内側＝左へ）。
    let dx = match corner {
        OverlayCorner::TopLeft | OverlayCorner::BottomLeft => overlay_step(dpi),
        OverlayCorner::TopRight | OverlayCorner::BottomRight => -overlay_step(dpi),
    };
    let left = cx + dx * i - diameter / 2;
    let top = cy - diameter / 2;
    RECT {
        left,
        top,
        right: left + diameter,
        bottom: top + diameter,
    }
}

/// 項目（行・セル）の矩形から**外へはみ出して描かれる**幅（#1660）。
///
/// はみ出すのは隅バッジ（#887）だけ——アイコン枠の角が中心なので半径ぶん外に出る。行高 20 に
/// 対しアイコンは 16（上下の余白 2）なので、96 DPI でも実際に行の外へ出る。部分再描画で
/// 「更新矩形に掛からない項目」を飛ばすとき、この余裕を足した矩形で判定する。1px は
/// バッジの縁取りぶん。
fn overlay_bleed(dpi: u32) -> i32 {
    overlay_diameter(dpi) / 2 + 1
}

/// バッジ 1 個を `(left, top)` から `diameter` 角の枠へ描く。
fn draw_overlay_badge(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    overlay: &crate::application::item_model::RowOverlay,
    left: i32,
    top: i32,
    diameter: i32,
) {
    use crate::application::item_model::OverlayKind;
    match overlay.kind {
        OverlayKind::Dot { color } => unsafe {
            let brush = CreateSolidBrush(COLORREF(color));
            let old_brush = SelectObject(hdc, brush.into());
            // 視認性のため 1px の縁取り（背景・アイコンに紛れないよう）。まずはテーマ非依存の
            // 白固定とする（塗り色でコントラストを出す前提の中立な縁）。重ねて描くときは、
            // この縁が隣のバッジとの境目も兼ねる。
            let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FF_FFFF));
            let old_pen = SelectObject(hdc, pen.into());
            let _ = windows::Win32::Graphics::Gdi::Ellipse(
                hdc,
                left,
                top,
                left + diameter,
                top + diameter,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            let _ = DeleteObject(pen.into());
            let _ = DeleteObject(brush.into());
        },
    }
}

/// ラバーバンド（#838）の選択矩形を描く。薄いアクセント塗り＋不透明の 1px 枠。
///
/// ハイコントラストでは塗りを出さず枠だけにする。半透明合成は HC の配色規約（システム色の
/// 組み合わせ）から外れ、背景とのコントラストが保証されないため。未選択行の hover を塗りでは
/// なく枠で示すのと同じ流儀（#905）。
fn draw_rubber_band(hdc: windows::Win32::Graphics::Gdi::HDC, state: &ViewState) {
    let Some(band) = rubber_band::band_rect(state) else {
        return;
    };
    let rect = RECT {
        left: band.x,
        top: band.y,
        right: band.x + band.width,
        bottom: band.y + band.height,
    };
    if !state.palette.high_contrast {
        fill_translucent(hdc, rect, state.palette.accent, RUBBER_BAND_FILL_ALPHA);
    }
    unsafe {
        let brush = CreateSolidBrush(state.palette.accent);
        let _ = FrameRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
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

/// このコマで描く範囲（#1660）。`ps.rcPaint` をクライアント矩形と交差させたもので、空なら `None`。
///
/// [`paint`] の 5 か所——背景の `FillRect` / `mem_dc` のクリップ / 行のクリップを解いた後の
/// 掛け直し / 減光 / 最後の `BitBlt`——と、行・セルを飛ばす門番（[`item_touches`]）は、すべて
/// この 1 つの値を見る。
///
/// **守るべき不変条件は「描く範囲が更新領域を覆っていること」**で、`rcPaint` はその外接矩形
/// だから覆える。`FillRect`・クリップ・[`item_touches`] を `rcPaint` より狭めると、そのぶんが
/// 描かれないまま画面へ出る。
///
/// 一方 **`BitBlt` を絞るのは速さのためだけ**で、正しさには要らない。`BeginPaint` が返す DC は
/// 更新領域でクリップされているので、バックバッファの未初期化部分を全面転送しても画面には出ない
/// （実機で確認: 全面 `BitBlt` に戻したビルドでも 13 通りの撮り比べが 1 画素も違わなかった）。
/// それでも絞るのは、1 コマあたり数 MB の転送を丸ごと省けるため。
fn dirty_rect(rc_paint: RECT, client: RECT) -> Option<RECT> {
    let rect = RECT {
        left: rc_paint.left.max(client.left),
        top: rc_paint.top.max(client.top),
        right: rc_paint.right.min(client.right),
        bottom: rc_paint.bottom.min(client.bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

/// 項目の矩形 `item` が更新矩形 `dirty` に掛かるか（#1660）。`bleed` は項目の矩形から外へ
/// はみ出して描かれるぶんの余裕（[`overlay_bleed`]）。
///
/// 半開区間で見る——辺で接するだけ（`item` の右端 == `dirty` の左端）は「掛かっていない」。
fn touches(item: Rect, dirty: RECT, bleed: i32) -> bool {
    item.x - bleed < dirty.right
        && item.x + item.width + bleed > dirty.left
        && item.y - bleed < dirty.bottom
        && item.y + item.height + bleed > dirty.top
}

/// このコマで描く範囲（#1660 / #1695）。外接矩形と、**実際の更新領域**の対。
///
/// `ps.rcPaint` は更新領域の外接矩形でしかない。1 か所しか無効化しないコマ（#1660 の hover・
/// #1661 のスクロール帯）ではそれで十分だったが、**離れた 2 か所を無効化するコマ**——
/// スクロールで露出した帯（全幅・薄い）と、選択が変わったセル（狭い・離れた位置）——では、
/// 外接矩形が両者の間を全部飲み込む。グリッドの実測で、1 打鍵ぶんの更新が 45 セル・29ms に
/// 膨らんでいた（本来は 3 セル）。
///
/// そこで項目を飛ばす判定（[`PaintArea::touches`]）とバックバッファのクリップは**実領域**で
/// 行い、外接矩形は「必ず領域を覆う」性質が要る用途——背景の `FillRect` と最後の `BitBlt`——
/// だけに使う。
pub(super) struct PaintArea {
    /// 更新領域の外接矩形（クライアント矩形で切り詰め済み）。
    bounds: RECT,
    /// 実際の更新領域（クライアント座標）。取得できなければ `None` で、外接矩形と同じ扱い
    /// ＝ #1660 までの挙動へ落ちる（描きすぎる側なので表示は変わらない）。
    region: Option<HRGN>,
}

impl PaintArea {
    /// 外接矩形。
    fn bounds(&self) -> RECT {
        self.bounds
    }

    /// 項目の矩形 `item`（`bleed` の余裕つき）がこのコマの更新領域に掛かるか。
    ///
    /// 外接矩形で先に落としてから領域へ問う（`RectInRegion` は矩形比較より高いので、
    /// 大多数を占める「範囲外」を安く弾く）。
    fn touches(&self, item: Rect, bleed: i32) -> bool {
        if !touches(item, self.bounds, bleed) {
            return false;
        }
        let Some(region) = self.region else {
            return true;
        };
        let rect = RECT {
            left: item.x - bleed,
            top: item.y - bleed,
            right: item.x + item.width + bleed,
            bottom: item.y + item.height + bleed,
        };
        unsafe { RectInRegion(region, &rect).as_bool() }
    }

    /// バックバッファ `hdc` をこのコマの範囲へクリップする。
    ///
    /// **クリップを解いた後は必ず掛け直す**（`SelectClipRgn(None)` は更新矩形のクリップまで
    /// 外す, #1660）。呼ぶのは 2 か所で、どちらもこの関数を通す。
    fn clip(&self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        unsafe {
            IntersectClipRect(
                hdc,
                self.bounds.left,
                self.bounds.top,
                self.bounds.right,
                self.bounds.bottom,
            );
            if let Some(region) = self.region {
                ExtSelectClipRgn(hdc, Some(region), RGN_AND);
            }
        }
    }
}

/// 表示順 `index` の項目を今回のコマで描くか（#1660）。
///
/// **門番はここ 1 か所だけ。** 描画はバックプレート（GDI+ のパス 1）と中身（GDI のパス 2）で
/// 同じ範囲を 2 周するので、判定を 2 か所に書くと片方だけ外れたときに「面は出ているのに文字が
/// 消える」形で壊れ、しかもどちらの検査も緑のまま通る。
fn item_touches(state: &ViewState, index: usize, area: &PaintArea) -> bool {
    let rect = item_rect(state.mode, &state.layouter, index);
    let stripe = view_stripe_color(state.mode, state.alternating_fill);
    rect.is_some_and(|r| {
        area.touches(
            item_extent_rect(stripe, r, state.client_width),
            overlay_bleed(state.dpi),
        )
    })
}

/// 表示順 `index` の項目が占める矩形（範囲外なら `None`）。**モードで行かセルかを決める 1 か所**。
///
/// **グリッドは行ではなくセル。** 行ベースの [`Layouter::row_rect`] はモードを見ずに行モデルの
/// 位置を返し続け、グリッドでは幅（＝全列幅の合計）が 0 になる。塗る側では 1 セルも描かれず、
/// 無効化側では `InvalidateRect` が空矩形を黙って無視する——どちらもエラーにならない。
///
/// モードを跨ぐ経路はここを通す（#1933）——描く側の門番 [`item_touches`]、ドロップ先の枠
/// [`draw_drop_highlight`]、`InvalidateRect` へ渡す `item_invalid_rect`、読み上げの
/// `accessible::item_rect` と `uia` の `Element::Row`。同じ分岐を書き直すと、一覧の見た目は
/// 合っているのに枠や bounding rect だけ別の場所を指す形で食い違い、CI は緑のまま通る。
/// `draw_rows` は詳細（List）・ツリーからしか呼ばれないので [`Layouter::row_rect`] を直に読む。
///
/// [`Layouter::row_rect`]: crate::presentation::itemviews::layouter::Layouter::row_rect
pub(super) fn item_rect(mode: ViewMode, layouter: &Layouter, index: usize) -> Option<Rect> {
    if mode == ViewMode::Grid {
        layouter.cell_rect(index)
    } else {
        layouter.row_rect(index)
    }
}

/// [`item_rect`] を**塗る幅・判定する幅・無効化する幅**へ広げる口。**この 3 つを揃える 1 か所**。
///
/// 交互行色（#1430）の帯は**クライアント幅いっぱい**に敷くので、そのときは判定も無効化もその幅
/// で行う（グループ見出しが `state.client_width` で測っているのと同じ）。[`Layouter::row_rect`]
/// の幅は列の合計幅でしかなく、そのまま使うと**列より右だけが更新矩形になったコマで行が飛ばされ、
/// 帯の右側が地のまま残る**。
///
/// **通すのは 3 つとも**——塗り（`draw_rows`）・部分再描画の門番（[`item_touches`]）・
/// `InvalidateRect` へ渡す矩形（`item_invalid_rect`）。1 つでも外すと、そこだけ列の合計幅で
/// 止まる。`InvalidateRect` は狭い矩形も空矩形も黙って受けるので、症状はエラーにもパニックにも
/// ならず「列より右だけが静かに更新されない」形になる（#1933）。
///
/// **広げるのは帯を敷くときだけ**（`stripe` が `Some`）。列より右に露出した帯だけが更新矩形に
/// なるコマ（`CS_HREDRAW` を持たないので横方向のウィンドウ拡大がこれになる）で、帯を使わない
/// 構成まで全可視行のパス 1・パス 2 を通すと、そこに描くものが無いのに 1 行 68〜204µs
/// （#1651 実測）を払うことになる。オプトインの既定＝オフでは幾何も判定も #1430 以前のまま。
///
/// グリッドのセルは広げない（`view_stripe_color` が `None` を返すので自動的にそうなる）。
/// セルは隙間なく並ぶので、広げると 1 セルの無効化がその行のセル全部を巻き込む
/// （#1660 の「余裕を足すと周囲のセルまで対象に入る」がさらに効く）。
///
/// [`Layouter::row_rect`]: crate::presentation::itemviews::layouter::Layouter::row_rect
pub(super) fn item_extent_rect(stripe: Option<COLORREF>, rect: Rect, client_width: i32) -> Rect {
    if stripe.is_none() {
        return rect;
    }
    Rect {
        x: 0,
        width: client_width.max(rect.width),
        ..rect
    }
}

/// 既存画素をずらすスクロール（#1661）から外す状況。
///
/// **クライアント座標に固定された描画があるかどうか**が基準で、あると画素をずらした結果が
/// 「その場に留まるべきもの」まで動かしてしまう。`ViewState` から値を採るのは
/// [`ScrollGuards::of`] の 1 か所だけで、判定は [`scroll_shift`] が持つ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollGuards {
    /// ラバーバンド（#838）進行中。矩形は起点がコンテンツ座標・現在位置がクライアント座標なので、
    /// スクロールすると**形そのものが変わる**（画素をずらしても合わない）。
    pub rubber_band: bool,
    /// 内部 D&D（#587）進行中、またはドロップ先ハイライトが出ている。
    /// [`DropHighlight::View`] はビュー外周＝クライアント固定の枠。
    pub dragging: bool,
    /// インラインリネーム（#899）の `EDIT` を重ねている。子ウィンドウなので画素と一緒には動かず、
    /// スクロール後に [`inline_edit::reposition`] が別途動かす。
    pub inline_edit: bool,
}

impl ScrollGuards {
    /// 現在のビューの状態から採る。
    pub(super) fn of(state: &ViewState) -> Self {
        Self {
            rubber_band: rubber_band::is_active(state),
            dragging: state.dnd.dragging
                || !matches!(state.dnd.drop_highlight, DropHighlight::None),
            inline_edit: inline_edit::is_editing(state),
        }
    }
}

/// スクロールで動かす画素（#1661）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollShift {
    /// 内容の移動量（px）。下向きが正＝上へスクロールして内容が下がる向き。
    pub dy: i32,
    /// ずらす範囲。ヘッダー（#834）は動かさないので、その下だけ。
    pub area: RECT,
}

/// スクロール位置が `prev_offset` から `next_offset` へ動いたコマで、既存画素をずらして
/// 露出した帯だけを描き直せるか（#1661）。`None` なら全面を無効化する。
///
/// **飛ばす条件はここ 1 か所だけに置く。** 呼び出し側にも条件を書くと、片方を外しても検査が
/// 緑のまま通る（#1660 の `item_touches` と同じ理由）。
///
/// `None` へ倒すのは 4 つ:
///
/// 1. [`ScrollGuards`] のいずれか——クライアント固定の描画がある
/// 2. 動いていない（`dy == 0`）——`sync_scroll_pos` は選択変更を伴う経路からも呼ばれ、
///    再描画をこの関数の呼び出し元に委ねている。ここで何も無効化しないと選択が映らない
/// 3. 行領域が無い（ヘッダーだけ・幅 0）
/// 4. 移動量が行領域の高さ以上——残る画素が 1 行も無く、`ScrollWindowEx` の `BitBlt` が無駄になる
fn scroll_shift(
    prev_offset: i32,
    next_offset: i32,
    client: RECT,
    header_h: i32,
    guards: ScrollGuards,
) -> Option<ScrollShift> {
    if guards.rubber_band || guards.dragging || guards.inline_edit {
        return None;
    }
    let area = RECT {
        top: client.top.max(header_h),
        ..client
    };
    let height = area.bottom - area.top;
    if height <= 0 || area.right <= area.left {
        return None;
    }
    // 内容は「スクロール位置が増えた向きの逆」へ動く。
    let dy = prev_offset - next_offset;
    (dy != 0 && dy.abs() < height).then_some(ScrollShift { dy, area })
}

/// スクロールのコマで既存画素をずらす（#1661）。ずらせたら `true`、全面再描画が要るなら `false`。
///
/// `ScrollWindowEx` は**画面の画素を直接ずらし、露出した帯だけを無効化する**（未描画の更新領域も
/// 一緒にずらしてくれるので、非同期アイコンの反映待ちが残っていても位置が合う）。`SW_ERASE` は
/// 付けない——`WM_ERASEBKGND` は `1` を返して何もしない設計で、背景は `paint` が塗る。
/// `SW_SCROLLCHILDREN` も要らない（子は `EDIT` だけで、その間は [`ScrollGuards`] が全面へ倒す）。
///
/// **無効化された領域があったときだけ `true` を返す。** `ERROR`(0) と `NULLREGION`(1) は
/// 「誰も塗り直さない」なので呼び出し側の全面無効化へ倒す——画素だけ動いて更新領域が空だと、
/// 次に何かが無効化するまで露出した帯が地のまま残る。既にずらした後でも、全面再描画なら
/// 辻褄は合う。
pub(super) fn scroll_pixels(hwnd: HWND, state: &ViewState, prev_offset: i32) -> bool {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let Some(shift) = scroll_shift(
        prev_offset,
        state.layouter.scroll_offset(),
        client,
        state.metrics.header_height,
        ScrollGuards::of(state),
    ) else {
        return false;
    };
    let region = unsafe {
        ScrollWindowEx(
            hwnd,
            0,
            shift.dy,
            Some(&shift.area),
            Some(&shift.area),
            None,
            None,
            SW_INVALIDATE,
        )
    };
    let shifted = region > windows::Win32::Graphics::Gdi::NULLREGION.0;
    // 一致マーカー（#2294）の目印は位置がスクロール量に依存しないのに、`ScrollWindowEx` は帯の
    // 画素ごとずらす。本来の位置と残像の位置だけを描き直させる（帯全体を無効化すると全可視行が
    // 更新領域に掛かり、この関数の部分再描画が検索中ずっと効かなくなる）。
    if shifted {
        let markers = scroll_markers::marker_rects(hwnd, state, client);
        for r in scroll_markers::stale_after_shift(&markers, shift.dy, shift.area) {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), Some(&r), false);
            }
        }
    }
    shifted
}

/// `WM_PAINT` 本体。ダブルバッファでヘッダーと可視行を描く。
pub(super) fn paint(hwnd: HWND, state: &ViewState) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let width = client.right;
        let height = client.bottom;

        // 実際の更新領域は `BeginPaint` が検証（＝消去）してしまうので、その前に控える（#1695）。
        let region = CreateRectRgn(0, 0, 0, 0);
        // `NULLREGION`(1) / `ERROR`(0) は「使える領域が無い」。そのときは外接矩形へ落とす。
        let has_region = GetUpdateRgn(hwnd, region, false).0 > NULLREGION.0;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        // 更新矩形が空なら描くものが無い（`EndPaint` だけは必ず呼ぶ）。
        if let Some(bounds) = dirty_rect(ps.rcPaint, client) {
            let area = PaintArea {
                bounds,
                region: has_region.then_some(region),
            };
            paint_dirty(hwnd, state, hdc, &area, width, height);
        }
        let _ = EndPaint(hwnd, &ps);
        let _ = DeleteObject(region.into());
    }
}

/// 更新矩形 `dirty` のぶんだけバックバッファへ描き、同じ範囲だけ転送する（#1660）。
fn paint_dirty(
    hwnd: HWND,
    state: &ViewState,
    hdc: windows::Win32::Graphics::Gdi::HDC,
    area: &PaintArea,
    width: i32,
    height: i32,
) {
    let dirty = area.bounds();
    unsafe {
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width.max(1), height.max(1));
        let old_bmp = SelectObject(mem_dc, bmp.into());
        // バックバッファ全体のうち、これから触るのは更新領域だけ。外は未初期化のまま残るので、
        // 転送は外接矩形に限る（下の `BitBlt`）。
        area.clip(mem_dc);

        // 背景（更新矩形のぶんだけ）。
        let bg_brush = CreateSolidBrush(state.palette.bg);
        FillRect(mem_dc, &dirty, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        let old_font = SelectObject(mem_dc, state.font.into());
        SetBkMode(mem_dc, BACKGROUND_MODE(TRANSPARENT.0));

        // ヘッダーを先に描く（ツリー/グリッドはヘッダー無しなので省略）。
        if state.metrics.header_height > 0 {
            draw_header(mem_dc, state, width);
        }

        // 行はヘッダーより下にだけ描く（クリップ）。更新矩形のクリップへ重ねて絞る。
        // フォーカスの有無で選択色を変える（非アクティブペインは淡色＝ネイティブ LV と同じ）。
        let has_focus = GetFocus() == hwnd;
        let header_h = state.metrics.header_height;
        IntersectClipRect(mem_dc, 0, header_h, width, height);
        // グリッド（#535）は多列セル描画へ分岐。それ以外は行ベース描画。
        if state.mode == ViewMode::Grid {
            draw_grid(mem_dc, state, has_focus, area);
        } else {
            draw_rows(mem_dc, state, has_focus, area);
        }
        // 行が 1 件も無いときは「なぜ空なのか」を中央へ描く（#897）。行と同じクリップ内で
        // 描き、ヘッダーへはみ出さないようにする。行があれば内部で早期 return する。
        placeholder::draw(mem_dc, state, width, height);
        // インラインリネーム（#899）の EDIT を縁取る 1px 枠。EDIT 自身には枠を付けない
        // （非クライアント枠は OS 既定色でダークモードに追随しないため）。枠は EDIT の外側
        // 1px なので `WS_CLIPCHILDREN` に削られず残る。プレースホルダーは行 0 件のときだけ、
        // インライン編集は行があるときだけなので、両者が同時に出ることはない。
        if let Some(rect) = inline_edit::frame_rect(state) {
            draw_frame(mem_dc, rect, state.palette.accent);
        }
        // ラバーバンド（#838）の選択矩形は行の上に重ねる。ヘッダーへはみ出さないよう、行と同じ
        // クリップの内側で描く。
        draw_rubber_band(mem_dc, state);
        // 行のクリップを解く。`SelectClipRgn(None)` は**更新領域のクリップまで外す**ので、
        // 掛け直してから続きを描く（#1660）。
        SelectClipRgn(mem_dc, None);
        area.clip(mem_dc);

        // 内部 D&D（#587）のドロップ先ハイライト（行枠 / ビュー外周枠）。
        draw_drop_highlight(mem_dc, state, width, height);

        // インクリメンタルサーチの一致位置マーカー（#2294）。右端の帯へ、行・ドロップ枠より上に
        // 重ねる。列ヘッダーの右端にも掛かるので、行のクリップを解いた後で描く。
        scroll_markers::draw(
            mem_dc,
            hwnd,
            state,
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
        );

        // 非アクティブペインの減光（#1429）。中身を描き終えたバックバッファへ地色のベールを
        // 1 枚乗せる。文字・アイコン・サムネイル・選択面へ個別に不透明度を織り込むのではなく
        // 最後に一律で被せるのは、**描画の種類ごとに減光を実装しなくて済む**ため（アイコンは
        // 焼き込み済みの `HICON`、サムネイルは `HBITMAP` で、色を差し替える口が無い）。
        // 列ヘッダーは対象外——ラベルは「どの列か」を読む部品で、暗くしても操作対象がどちらの
        // ペインかは伝わらない。減光しないビュー（アクティブ側・ハイコントラスト）では
        // `alpha == 0` で `fill_translucent` が即座に返る。
        //
        // 範囲は**更新矩形**（ベールは一様な合成なので結果は変わらず、部分再描画のコマで
        // 全面ぶんの DIB を確保しに行かなくなる）。ヘッダーは対象外なのでそこだけ切り落とす。
        fill_translucent(
            mem_dc,
            RECT {
                top: dirty.top.max(header_h),
                ..dirty
            },
            state.palette.bg,
            state.inactive_dim,
        );

        let _ = BitBlt(
            hdc,
            dirty.left,
            dirty.top,
            dirty.right - dirty.left,
            dirty.bottom - dirty.top,
            Some(mem_dc),
            dirty.left,
            dirty.top,
            SRCCOPY,
        );

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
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

        // ソート中の列と方向（#540 Phase 2）。一致する列ヘッダーに ▲/▼ を描く。主キーも副キー
        // （#1462）もモデルの実際のソート指定（`sort_spec`）から取る。副キーの列には ▲/▼ の左に
        // 序数（2・3）を添える。
        // `column_for_sort_role` は該当列が無ければ `None`（その場合どの列も active にならない）。
        let sort_spec = state.model.as_deref().map(|m| m.sort_spec());
        // インジケータが占める右端の予約幅（三角幅 + 余白）。アクティブ列はテキストをこの分だけ
        // 詰めて描き、右揃え（サイズ列）でも文字と三角が重ならないようにする。副キーの列は
        // さらに序数の幅を足す。
        let indicator_reserve = SORT_INDICATOR_WIDTH * state.dpi as i32 / 96;
        let ordinal_reserve = SORT_ORDINAL_WIDTH * state.dpi as i32 / 96;

        let mut x = 0;
        for (i, spec) in state.metrics.columns.iter().enumerate() {
            let label = state.headers.get(i).map(String::as_str).unwrap_or("");
            // この列が何番目のキーか（0 = 主キー、1.. = 副キー）と、そのキーの向き。
            let key_slot = sort_spec.and_then(|s| {
                s.keys().iter().enumerate().find_map(|(n, &(role, desc))| {
                    (columns::column_for_sort_role(role) == Some(spec.column)).then_some((n, desc))
                })
            });
            // アクティブ列はインジケータ分だけテキスト右端を内側へ詰める（副キーは序数ぶん多く）。
            let text_right = match key_slot {
                Some((0, _)) => x + spec.width - CELL_PADDING - indicator_reserve,
                Some(_) => x + spec.width - CELL_PADDING - indicator_reserve - ordinal_reserve,
                None => x + spec.width - CELL_PADDING,
            };
            let cell = RECT {
                left: x + CELL_PADDING,
                top: 0,
                right: text_right,
                bottom: header_h,
            };
            draw_text(hdc, label, cell, spec.right_aligned);
            // ソート中の列にはラベル右側へ昇順/降順インジケータを描く。
            if let Some((n, descending)) = key_slot {
                draw_sort_indicator(hdc, x + spec.width, header_h, descending, state);
                if n > 0 {
                    // 三角の左へ、余白（96 DPI で 2px）を挟んで序数。三角の左端は
                    // `draw_sort_indicator` と同じ式（区切り手前の `CELL_PADDING` から底辺幅）で求める。
                    // `indicator_reserve` から逆算すると `CELL_PADDING` が未スケールな分だけ DPI で
                    // 余白が変わり、96 DPI では数字と三角が接してしまう。
                    let scale = |v: i32| v * state.dpi as i32 / 96;
                    let triangle_left = x + spec.width - CELL_PADDING - scale(8);
                    let gap = scale(2);
                    let right = triangle_left - gap;
                    let rect = RECT {
                        left: right - (ordinal_reserve - gap),
                        top: 0,
                        right,
                        bottom: header_h,
                    };
                    draw_text(hdc, &(n + 1).to_string(), rect, true);
                }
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
/// 行のバックプレート（塗り・アクセントインジケーター・選択枠・フォーカス枠）を全行分描く。
///
/// **GDI+ の描画はこの関数に閉じ込め、GDI 描画とパスを分ける。** GDI+ の `Graphics` を HDC へ
/// attach している間は同じ HDC へ GDI 操作をしてはならない（Microsoft の相互運用仕様）。行ごとに
/// 「GDI+ で背景 → GDI で文字 → GDI+ で次行の背景」と交互に呼ぶと、環境によって描画順序の崩れや
/// 欠落が起こり得る。ここで `AaCanvas` を drop し切ってから [`draw_rows`] が文字・アイコンへ移る。
///
/// なお、これによりフォーカス枠は文字より**前**に描かれることになる（以前は後）。枠は行の外周
/// 1px、文字は `CELL_PADDING` 以上内側にあり実質重ならないため、見た目は変わらない。枠どうしの
/// 重なり順（選択枠の上にフォーカス枠が勝つ, #731）はこの関数内で従来どおり保たれる。
fn draw_row_backplates(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    first: usize,
    last: usize,
    area: &PaintArea,
) {
    // 選択・hover の配色: リストは Explorer 実測（ライト=アクセント淡色/ダーク=無彩色
    // ＋アクティブ選択のみアクセント 1px 枠）、ツリーは WinUI NavigationView 準拠の subtle
    // グレー（選択はアクセントインジケーターで区別する）。フォーカスなし（非アクティブペイン）
    // は淡色で選択を描き、アクティブと区別する（#731）。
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
    // 選択行に hover したときの 3 状態目（#675）。`sel_bg` と同じ 4 通りへ対称に対応させる。
    // 非アクティブペインでも hover は効かせる（未選択行は #731 以来ペインのフォーカスに
    // 関わらず hover するので、選択行だけ無反応だと hover の死角になる）。
    let sel_hover_bg = match (is_tree, has_focus) {
        (true, true) => state.palette.tree_sel_hover_bg,
        (true, false) => state.palette.tree_sel_hover_bg_inactive,
        (false, true) => state.palette.sel_hover_bg,
        (false, false) => state.palette.sel_hover_bg_inactive,
    };
    let total_width = state.layouter.total_columns_width();
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // ハイコントラストでは角丸を落とす（#905）。丸めは面と地の境界をぼかす装飾で、
    // コントラストを担保したい配色では邪魔にしかならない。
    let hc = state.palette.high_contrast;
    let backplate = BackplateColors {
        selected: sel_bg,
        selected_hover: sel_hover_bg,
        hover: hover_bg,
        high_contrast: hc,
    };
    let radius = if hc { 0 } else { scale(BACKPLATE_RADIUS) };
    let inset = scale(BACKPLATE_INSET);
    // グループ見出し（#1292）がフォーカスを持っている間は行の枠を描かない。解決は安定キーから
    // グループを引き直す線形走査なので、行ごとではなく 1 回だけ引く。
    let header_has_focus = group_focus::focused(state).is_some();

    unsafe {
        // 角丸は GDI+ でアンチエイリアス描画する（#675）。GDI 側の RoundRect /
        // CreateRoundRectRgn は AA が無く階段が目立つため使わない。GDI+ の初期化に失敗している
        // 場合は `None` になり、直角の `FillRect` へフォールバックして描画自体は破綻させない。
        // クリップ設定後の HDC から 1 枚だけ作り、全行で使い回す。
        let canvas = AaCanvas::new(hdc);
        // フォールバック（GDI）専用のブラシ。GDI+ が使えるときは参照されない。
        let sel_stroke_brush = CreateSolidBrush(state.palette.sel_stroke);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        let hover_brush = CreateSolidBrush(state.palette.hover_stroke);
        // 交互行色（#1430）の帯。設定オフ・グリッド・ツリーでは `None`。
        let stripe_color = view_stripe_color(state.mode, state.alternating_fill);

        for index in first..last {
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(row_rect) = state.layouter.row_rect(index) else {
                continue;
            };
            let row_y = row_rect.y;
            let row_h = row_rect.height;
            let selected = state.selection.is_selected(index);

            // 交互行色（#1430）の帯。選択・hover のバックプレートより**先に**、角丸も
            // インセットも付けずに敷く。帯は「行の位置を追う地」であって状態表示ではないので、
            // 状態のバックプレートは常にこの上へ載る（重なりの優先順位は
            // `docs/dev/specs/ui/listview.md` §9）。
            //
            // 幅はクライアント幅いっぱい。列の合計幅で止めると、列がクライアント幅に届かない
            // ときに縞が画面の途中で切れて縦の継ぎ目が出る（グループ見出しを全幅で描くのと
            // 同じ理由）。**幅は当たり判定・無効化と同じ `item_extent_rect` から採る**——式を
            // 分けると、片方だけ変えたときに「判定は拾うのに塗らない／塗るのに拾わない」や
            // 「塗る幅より狭い矩形しか無効化しない」がすり抜ける（#1933）。
            //
            // 塗りは角丸 0 の `fill_backplate` へ通す。**この関数の中では GDI を直に呼ばない**
            // ——`AaCanvas` が HDC を掴んでいる間に GDI 操作を混ぜてはならず（この関数の doc）、
            // 生の `FillRect` を置くと GDI+ の発行と順序が入れ替わって帯が選択面の上に出たり
            // 欠けたりし得る（環境依存で開発機には出ない）。
            let stripe = stripe_color.filter(|_| row_is_striped(index));
            if let Some(color) = stripe {
                let band = item_extent_rect(stripe, row_rect, state.client_width);
                let band = RECT {
                    left: band.x,
                    top: band.y,
                    right: band.x + band.width,
                    bottom: band.y + band.height,
                };
                fill_backplate(hdc, canvas.as_ref(), band, 0, color);
            }

            // 選択・hover のバックプレート（#675）。行の左右へインセットを取り、角丸で
            // 「行の内側に浮かぶ」形にする。上下はインセットせず行高いっぱい（行高が 20px と
            // 低く、上下も詰めると帯が痩せて読めなくなるため）。
            let alpha = hover_alpha(state, index);
            let bg = RECT {
                left: inset,
                top: row_y,
                right: total_width - inset,
                bottom: row_y + row_h,
            };
            // hover / selected / selected+hover の 3 状態（#675）を、hover の濃さ `alpha` で
            // 連続的に繋ぐ（#682）。選択が hover に優先し、選択中の hover はさらに一段濃い面。
            // 補間の始点は**この行の地**——帯を敷いた行では帯の色になる。
            let ground = stripe.unwrap_or(state.palette.bg);
            if let Some(color) = backplate.fill(selected, alpha, ground) {
                fill_backplate(hdc, canvas.as_ref(), bg, radius, color);
            }
            if hc && alpha > 0.0 && !selected {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.hover_stroke,
                    hover_brush,
                );
            }
            if selected {
                // リストの選択は Explorer 準拠でアクティブ時のみアクセント 1px 枠を重ね、
                // ツリー（ナビゲーション相当）は枠なしで左端へアクセントのインジケーターを描く。
                if is_tree {
                    draw_selection_indicator(
                        hdc,
                        canvas.as_ref(),
                        row_y,
                        row_h,
                        state.dpi,
                        state.palette.accent,
                    );
                } else if has_focus {
                    frame_backplate(
                        hdc,
                        canvas.as_ref(),
                        bg,
                        radius,
                        state.palette.sel_stroke,
                        sel_stroke_brush,
                    );
                }
            }

            // キーボードフォーカス行（カレント行）の 1px 実線枠（ライト黒 / ダーク #C3C3C3）。
            // 選択枠と同じ矩形へ後描きするため、重なったときはフォーカス枠が勝つ（Explorer と
            // 同じ合成, #731）。バックプレートと同じ角丸・インセットに揃える（#675）。
            // ネイティブ LV 同様、ビューがフォーカスを持つときだけ描く。
            // グループ見出しがフォーカスを持っている間は描かない（#1292）——枠を 2 本描くと
            // 「どちらが今のフォーカスか」が画面から読めなくなる。
            if has_focus && state.selection.current() == Some(index) && !header_has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.focus_stroke,
                    focus_brush,
                );
            }
        }

        let _ = DeleteObject(sel_stroke_brush.into());
        let _ = DeleteObject(focus_brush.into());
        let _ = DeleteObject(hover_brush.into());
        // ここで `canvas` が drop され、HDC から GDI+ の Graphics が外れる。以降 GDI で描いてよい。
    }
}

/// グループ見出し行（#880）を描く。可視な見出しだけを描き、行の描画とは独立に走る。
///
/// 見た目は Explorer に倣い、行の面は塗らずに「シェブロン＋ラベル＋件数」と、行の下辺へ
/// 引く 1px の区切り線だけで見出しを示す。件数は畳んでいるときも実件数を出す
/// （畳んだ結果 0 件に見えると、そのグループが空だと誤解される）。
fn draw_group_headers(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let spans = model.group_spans();
    let (first, last) = state.layouter.visible_group_range();
    if first >= last {
        return;
    }
    // 見出しへキーボードフォーカスがある間だけ枠を描く（#1292）。行のフォーカス枠と同じく、
    // ビュー自身がフォーカスを持たないときは描かない。
    let focused_group = has_focus.then(|| group_focus::focused(state)).flatten();
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // シェブロンは行高いっぱいの正方形に収める（ツリーの展開トグルと同じ描き方）。
    let glyph_w = scale(CHECKBOX_SIZE) + 2 * CELL_PADDING;
    unsafe {
        let line_brush = CreateSolidBrush(state.palette.grid);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        for g in first..last {
            let (Some(rect), Some(span)) = (state.layouter.header_rect(g), spans.get(g)) else {
                continue;
            };
            // 見出しは列の合計幅ではなく**クライアント幅いっぱい**に描く（区切り線・フォーカス
            // 枠）ので、更新領域に掛かるかもその幅で測る（#1660）。項目と違い枠の外へはみ出す
            // ものは無いので余裕は 0。
            if !area.touches(
                Rect {
                    x: 0,
                    width: state.client_width,
                    ..rect
                },
                0,
            ) {
                continue;
            }
            let glyph = RECT {
                left: rect.x,
                top: rect.y,
                right: rect.x + glyph_w,
                bottom: rect.y + rect.height,
            };
            draw_expander(hdc, glyph, !span.collapsed, state.palette.text);

            let label = group_header_text(span);
            let mut buf: Vec<u16> = label.encode_utf16().collect();
            let mut text = RECT {
                left: glyph.right,
                top: rect.y,
                // 見出しは行と違って全幅に伸ばす（列の合計幅で切らない）。当たり判定
                // （`hit_test_group_header`）が x を見ないのと歩調を合わせる。
                right: state.client_width - CELL_PADDING,
                bottom: rect.y + rect.height,
            };
            SetTextColor(hdc, state.palette.text);
            let _ = DrawTextW(
                hdc,
                &mut buf,
                &mut text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );

            // 行の下辺へ 1px の区切り線。グループの切れ目を面の塗りなしで示す。
            let line = RECT {
                left: rect.x,
                top: rect.y + rect.height - 1,
                right: state.client_width,
                bottom: rect.y + rect.height,
            };
            let _ = FillRect(hdc, &line, line_brush);

            // キーボードフォーカス枠（#1292）。見出しは面を塗らないので、行のような角丸
            // バックプレートではなく 1px の実線矩形にする。区切り線より後に描いて重なりで勝たせる。
            if focused_group == Some(g) {
                let frame = RECT {
                    left: rect.x,
                    top: rect.y,
                    right: state.client_width,
                    bottom: rect.y + rect.height,
                };
                let _ = FrameRect(hdc, &frame, focus_brush);
            }
        }
        let _ = DeleteObject(line_brush.into());
        let _ = DeleteObject(focus_brush.into());
    }
}

/// 名前列以外のセルに使う文字色の上書き（`0x00BB_GGRR`）。`None` は行の既定色。
///
/// 上書きがあるのは更新日時列の経過時間色（#1416）と作成日時列の経過時間色（#1438）だけ。
/// **どの列がどのロールを使うかを決める唯一の場所**にしてあるのは、描画側の `match` を増やすと
/// 「隣の列へ滲む」といった漏れが、CI を緑のまま通り抜けるため。
///
/// 2 つの日時列は**帯の色表を共用するがロールは別**（`modified_color` / `created_color`）。
/// 同じ行で更新と作成の帯が違うのは普通なので、片方のロールを両列へ配ると、設定で片方だけを
/// 有効にしたときにもう片方の列まで色が付く。
///
/// 名前列は `ItemRoles::text_color`（#865 / #1372 / #1438）を使う別経路で、ここは通らない
/// （名前列だけチェックボックス・アイコン・インラインリネームと絡むため描画そのものが別）。
pub(super) fn cell_text_color(
    column: crate::presentation::itemviews::columns::ColumnId,
    roles: &crate::application::item_model::ItemRoles,
) -> Option<u32> {
    if column == columns::MODIFIED {
        return roles.modified_color;
    }
    if column == columns::CREATED {
        return roles.created_color;
    }
    None
}

fn draw_rows(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let (first, last) = state.layouter.visible_range();

    // パス 1: GDI+ で背景・枠を（更新矩形に掛かる行だけ）描き切る（GDI と混ぜられないため）。
    draw_row_backplates(hdc, state, has_focus, first, last, area);

    // グループ見出し（#880）は GDI のみで描くので、GDI+ のバックプレート描画（パス 1）より後。
    draw_group_headers(hdc, state, has_focus, area);

    // パス 2: 以降は GDI のみ。チェックボックス／展開トグル・アイコン・文字を描く。
    unsafe {
        // 描画サイズは **ウィンドウ DPI 基準**（100% = 16px）に固定する。システムイメージリストの
        // アイコンはシステム DPI 依存（例: 150% で 24px）でウィンドウ DPI と不一致になり得るため、
        // `ImageList_GetIcon` で実 HICON を取り出し `DrawIconEx` でこの枠サイズへスケール描画して
        // 行高に収め、ラベルとの被りも防ぐ。`ImageList_DrawEx` の dx/dy はソース左上の切り出し幅と
        // して効きスケールにならない（DPI 不一致時にアイコンが欠ける）ため使わない。
        let icon_size = ICON_SIZE * state.dpi as i32 / 96;
        let (icon_w, icon_h) = (icon_size, icon_size);

        for index in first..last {
            // 更新矩形に掛からない行は `data()` を引く前に飛ばす（#1660）。
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(row_rect) = state.layouter.row_rect(index) else {
                continue;
            };
            let Some(roles) = model.data(index) else {
                continue;
            };
            let row_y = row_rect.y;
            let row_h = row_rect.height;

            // 行テキスト色。切り取り中・隠しファイル（#872 / #865）は背景へ 50% 寄せて
            // グレーアウトする（アイコンの半透明ゴーストと歩調を合わせる）。
            //
            // 選択行は `sel_text` を既定にする。ライト/ダークでは `text` と同値なので見た目は
            // 変わらず、ハイコントラストでのみ選択面（`COLOR_HIGHLIGHT`）の上で読める色へ
            // 分かれる（#905）。
            let default_text = if state.selection.is_selected(index) {
                state.palette.sel_text
            } else {
                state.palette.text
            };
            let dim = |color: COLORREF| {
                if roles.dimmed {
                    dim_toward(color, state.palette.bg)
                } else {
                    color
                }
            };
            // デコレータ（#887）の `text_color`（拡張子別色分け #865・偽装名の警告 #1372・
            // 属性の色分け #1438）は**名前列だけ**に効かせる。
            // 行全体へ広げると、サイズ・種類・日時まで色が付いて一覧が読みにくくなる。
            // 日時の 2 列は別ロール（`modified_color` #1416 / `created_color` #1438）を持ち、
            // [`cell_text_color`] が引く。
            // 薄表示（`dimmed`）は逆に行の状態そのものなので、全列とグリフに一律で効く。
            let name_text = dim(roles.text_color.map(COLORREF).unwrap_or(default_text));
            let cell_text = dim(default_text);
            SetTextColor(hdc, cell_text);

            let mut x = 0;
            for spec in &state.metrics.columns {
                if spec.column == columns::NAME {
                    // 名前列の先頭: List はチェックボックス、Tree は展開トグル。矩形の算出は
                    // インラインリネーム（#899）と共有する（同じ位置に EDIT を重ねるため）。
                    let geom = name_cell_geometry(state, x, row_y, row_h, spec.width, roles.level);
                    let glyph = geom.glyph;
                    // チェックのレ点も展開トグルも行の面の上に載るため、行テキストと同じ色で描く
                    // （ハイコントラストの選択行では地が変わる, #905）。拡張子別色（#865）は
                    // 名前そのものに掛ける色なので**使わない**——赤いチェックボックスは操作部品の
                    // 状態を誤って伝える。
                    if state.mode == ViewMode::Tree {
                        if roles.expandable {
                            draw_expander(hdc, glyph, roles.expanded, cell_text);
                        }
                    } else {
                        draw_checkbox(hdc, glyph, state.selection.is_checked(index), cell_text);
                    }
                    let (icon_x, icon_y) = (geom.icon_x, geom.icon_y);
                    // 実 HICON を取り出し DrawIconEx で icon_w×icon_h（ウィンドウ DPI 基準）へ
                    // スケール描画する。GDI の補間が効き、ソースサイズに関わらず欠けずに収まる。
                    // 解決済み override は安定 ID（source index）キー。差分で表示 index が
                    // ずれても正しいアイテムのアイコンを引く (#548)。ツリーは stable_id 既定が
                    // index 恒等で icon_overrides は空のため placeholder（data() 畳み込み済み）を使う。
                    let icon_key = model.stable_id(index).unwrap_or(index);
                    let icon_ref = effective_icon(&state.icon_overrides, icon_key, roles.icon);
                    // CUSTOM_ICON_BASE 以上はカスタム（SVG）専用リスト、それ以外は
                    // システムイメージリストから引く（複製スナップショットは使わない）。
                    let icon = if icon_ref.index >= CUSTOM_ICON_BASE {
                        match state.custom_image_list {
                            Some(list) => ImageList_GetIcon(
                                list,
                                icon_ref.index - CUSTOM_ICON_BASE,
                                ILD_TRANSPARENT,
                            ),
                            None => HICON::default(),
                        }
                    } else {
                        ImageList_GetIcon(state.image_list, icon_ref.index, ILD_TRANSPARENT)
                    };
                    if !icon.is_invalid() {
                        // 切り取り中（#872）はアイコンを半透明ゴーストで描く（描画前の背景を控え、
                        // 描画後に 50% で戻す）。シェルのオーバーレイ（#898）もアイコンの一部
                        // なので、同じゴースト区間の中で重ねる。
                        let ghost = if roles.dimmed {
                            dim_begin(hdc, icon_x, icon_y, icon_w, icon_h)
                        } else {
                            None
                        };
                        let _ = DrawIconEx(
                            hdc, icon_x, icon_y, icon, icon_w, icon_h, 0, None, DI_NORMAL,
                        );
                        // シェルのオーバーレイはベースアイコンと同じ枠へ重ねる（#898）。
                        draw_shell_overlay(
                            hdc,
                            state.image_list,
                            icon_ref.overlay,
                            icon_x,
                            icon_y,
                            icon_w,
                            icon_h,
                        );
                        if let Some(g) = ghost {
                            dim_end(hdc, g);
                        }
                        let _ = DestroyIcon(icon);
                    }
                    // 行オーバーレイ/バッジ（#887）をアイコン枠の隅へ描く。既定は空＝現行描画。
                    draw_overlays(
                        hdc,
                        &roles.overlays,
                        icon_x,
                        icon_y,
                        icon_w,
                        icon_h,
                        state.dpi,
                    );
                    // インライン編集中の行（#899）は EDIT が名前を表示しているため描かない。
                    if !inline_edit::is_editing_index(state, index) {
                        // 名前だけ拡張子別色（#865）で描き、他の列のために既定色へ戻す。
                        // 戻し忘れると以降の列も色付きになり「名前列だけ」が崩れる。
                        SetTextColor(hdc, name_text);
                        draw_name_text(
                            hdc,
                            state,
                            &display_name(&roles),
                            &roles.name,
                            geom.text,
                            roles.is_dir,
                            name_text,
                            state.selection.is_checked(index),
                        );
                        SetTextColor(hdc, cell_text);
                    }
                } else {
                    let cell = RECT {
                        left: x + CELL_PADDING,
                        top: row_y,
                        right: x + spec.width - CELL_PADDING,
                        bottom: row_y + row_h,
                    };
                    // 永続キャッシュ（#1415）から復元しただけで、まだその場で測り直していない
                    // セルは背景へ寄せて薄く描く（`dimmed` 行の薄表示と重ねてよい）。
                    let stale = super::is_cell_override_stale(
                        &state.cell_overrides,
                        model.stable_id(index),
                        spec.column,
                    );
                    // 日時の 2 列は経過時間の色（#1416 / #1438）で描く。どの列がどの色を使うかは
                    // [`cell_text_color`] が 1 か所で決め、ここは毎セル入れ直すだけにする
                    // （色付きの列が増えても「戻し忘れて隣の列へ滲む」形の欠陥が作れない）。
                    SetTextColor(
                        hdc,
                        stale_cell_color(
                            match cell_text_color(spec.column, &roles) {
                                Some(color) => dim(COLORREF(color)),
                                None => cell_text,
                            },
                            state.palette.bg,
                            stale,
                        ),
                    );
                    // 値を非同期解決で埋める列（「状態」列, #1105）は解決済みサイドテーブルから、
                    // それ以外は行データから引く。キーはアイコンと同じ安定 ID（source index）。
                    draw_text(
                        hdc,
                        &effective_cell_text(
                            &state.cell_overrides,
                            model.stable_id(index),
                            spec.column,
                            &roles,
                        ),
                        cell,
                        spec.right_aligned,
                    );
                }
                x += spec.width;
            }
        }
    }
}

// ============================================================
// グリッド（大アイコン/サムネイル）描画（#535）
// ============================================================

/// グリッドモードの描画本体。可視セルの選択背景・サムネイル/大アイコン・ファイル名ラベルを描く。
fn draw_grid(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let (first, last) = state.layouter.visible_range();

    // パス 1: GDI+ で選択/hover/フォーカスのバックプレートを描き切る（GDI と混ぜられない）。
    draw_grid_backplates(hdc, state, has_focus, first, last, area);

    // グループ見出し（#1291）は GDI のみで描くので、GDI+ のバックプレート描画（パス 1）より後。
    // 詳細表示と同じ関数を通す＝見出しの見た目は表示モードによらず同じになる。
    draw_group_headers(hdc, state, has_focus, area);

    // パス 2: 以降は GDI。サムネイル/大アイコンとラベル。
    for index in first..last {
        // 更新矩形に掛からないセルは `data()` を引く前に飛ばす（#1660）。ラベルの実描画が
        // 1 セル 68〜204µs（#1651 実測）なので、ここを通す/通さないが 1 コマの大半を決める。
        if !item_touches(state, index, area) {
            continue;
        }
        let Some(cell) = state.layouter.cell_rect(index) else {
            continue;
        };
        let Some(roles) = model.data(index) else {
            continue;
        };
        draw_grid_cell(hdc, state, index, &roles, cell);
    }
}

/// グリッドセルの選択/hover/フォーカスのバックプレート（角丸）を全可視セル分描く。
/// リスト（コンテンツペイン）と同じ配色を使う。
fn draw_grid_backplates(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    first: usize,
    last: usize,
    area: &PaintArea,
) {
    let sel_bg = if has_focus {
        state.palette.sel_bg
    } else {
        state.palette.sel_bg_inactive
    };
    let sel_hover_bg = if has_focus {
        state.palette.sel_hover_bg
    } else {
        state.palette.sel_hover_bg_inactive
    };
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // 行と同じ扱い: ハイコントラストは角丸なし・未選択 hover は枠のみ（#905）。
    let hc = state.palette.high_contrast;
    let backplate = BackplateColors {
        selected: sel_bg,
        selected_hover: sel_hover_bg,
        hover: state.palette.hover_bg,
        high_contrast: hc,
    };
    let radius = if hc { 0 } else { scale(BACKPLATE_RADIUS) };
    let inset = scale(BACKPLATE_INSET);
    // 見出し（#1291）がフォーカスを持っている間はセルの枠を描かない。枠を 2 本描くと
    // 「どちらが今のフォーカスか」が画面から読めなくなる（詳細表示の行と同じ扱い）。
    let header_has_focus = group_focus::focused(state).is_some();

    unsafe {
        let canvas = AaCanvas::new(hdc);
        let sel_stroke_brush = CreateSolidBrush(state.palette.sel_stroke);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        let hover_brush = CreateSolidBrush(state.palette.hover_stroke);

        for index in first..last {
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(cell) = state.layouter.cell_rect(index) else {
                continue;
            };
            let selected = state.selection.is_selected(index);
            let alpha = hover_alpha(state, index);
            // セル全体から左右上下へインセットした角丸矩形を選択面にする。
            let bg = RECT {
                left: cell.x + inset,
                top: cell.y + inset,
                right: cell.x + cell.width - inset,
                bottom: cell.y + cell.height - inset,
            };
            if let Some(color) = backplate.fill(selected, alpha, state.palette.bg) {
                fill_backplate(hdc, canvas.as_ref(), bg, radius, color);
            }
            if hc && alpha > 0.0 && !selected {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.hover_stroke,
                    hover_brush,
                );
            }
            // アクティブ選択はアクセント 1px 枠（Explorer 準拠, #731 と同じ合成）。
            if selected && has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.sel_stroke,
                    sel_stroke_brush,
                );
            }
            // キーボードフォーカスセルの実線枠。
            if has_focus && state.selection.current() == Some(index) && !header_has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.focus_stroke,
                    focus_brush,
                );
            }
        }

        let _ = DeleteObject(sel_stroke_brush.into());
        let _ = DeleteObject(focus_brush.into());
        let _ = DeleteObject(hover_brush.into());
    }
}

/// 1 セル分のサムネイル/大アイコンとファイル名ラベルを描く。
fn draw_grid_cell(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    index: usize,
    roles: &crate::application::item_model::ItemRoles,
    cell: Rect,
) {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    // 枠の一辺はアイコンサイズ段（#883）で変わる。セル幾何（`grid_metrics`）と同じ段を見る。
    let thumb = scale(state.icon_size.thumb_px());
    let top_pad = scale(GRID_CELL_TOP_PADDING);

    // サムネイル/アイコン枠（セル内で水平中央・上寄せ）。
    let box_x = cell.x + (cell.width - thumb) / 2;
    let box_y = cell.y + top_pad;

    // 安定 ID キーでビュー側 LRU からサムネイル HBITMAP を引く（描画は LRU 順を変えない peek）。
    let stable_id = state.model.as_deref().and_then(|m| m.stable_id(index));
    let thumb_raw = stable_id.and_then(|sid| state.thumbnails.peek_raw(sid));
    // 解決済み override（安定 ID キー）を優先し、無ければモデルの仮アイコン。サムネイルが
    // 出ている間もシェルのオーバーレイ（#898）はここから引く。
    let icon_ref = match stable_id {
        Some(k) => effective_icon(&state.icon_overrides, k, roles.icon),
        None => roles.icon,
    };

    // 切り取り中（#872）はサムネイル/アイコンを半透明ゴーストで描く（描画前の背景を控え、
    // 描画後に 50% で戻す）。サムネイル・大アイコンのどちらでも同じ経路でゴースト化する。
    let ghost = if roles.dimmed {
        dim_begin(hdc, box_x, box_y, thumb, thumb)
    } else {
        None
    };
    // 実際に絵が乗った矩形を受け取る。サムネイルはアスペクト比維持、大アイコンは枠の 2/3 と、
    // どちらも枠より小さくなり得るため、オーバーレイの位置は**枠でなく実描画矩形**を基準にする。
    let drawn = if let Some(raw) = thumb_raw {
        blit_thumbnail(hdc, raw, box_x, box_y, thumb, thumb)
    } else {
        // 未解決: 大アイコン（システム/カスタムイメージリスト）を枠へスケール描画する。
        draw_grid_placeholder_icon(hdc, state, icon_ref, box_x, box_y, thumb)
    };
    // シェルのオーバーレイ（#898）を実描画矩形の左下へ重ねる（矩形の算出は純関数へ分離）。
    if let Some(r) = drawn {
        let ov = grid_overlay_rect(r, scale(ICON_SIZE));
        draw_shell_overlay(
            hdc,
            state.image_list,
            icon_ref.overlay,
            ov.x,
            ov.y,
            ov.width,
            ov.height,
        );
    }
    if let Some(g) = ghost {
        dim_end(hdc, g);
    }

    // 行オーバーレイ/バッジ（#887）をサムネイル/アイコン枠の隅へ描く。既定は空＝現行描画。
    draw_overlays(hdc, &roles.overlays, box_x, box_y, thumb, thumb, state.dpi);

    // ファイル名ラベル（セル下部・中央寄せ・単一行・末尾省略）。インライン編集中（#899）は
    // EDIT が名前を表示しているため描かない。
    let label_rect = grid_label_rect(state, cell);
    if inline_edit::is_editing_index(state, index) {
        return;
    }
    unsafe {
        // ラベル色: デコレータ（#887）の `text_color` があればそれを、無ければ既定パレット。
        // 選択セルは行と同じく `sel_text` を既定にする（#905）。
        // 切り取り中（#872）は背景へ 50% 寄せてグレーアウトする。
        let default_text = if state.selection.is_selected(index) {
            state.palette.sel_text
        } else {
            state.palette.text
        };
        let base_text = roles.text_color.map(COLORREF).unwrap_or(default_text);
        let label_color = if roles.dimmed {
            dim_toward(base_text, state.palette.bg)
        } else {
            base_text
        };
        SetTextColor(hdc, label_color);
        // 名前列と同じ規則で拡張子を残す（#1554）。矩形はインラインリネーム（#899）の `EDIT` と
        // 共有しているので動かさず、詰めるのは文字列だけ。
        let label = display_name(roles);
        let fitted = fit_name_cached(
            state,
            hdc,
            &label,
            label_rect.right - label_rect.left,
            roles.is_dir,
        );
        let text = fitted.as_deref().unwrap_or(&label);
        // ラベルは `DT_CENTER` で描くので、一致範囲の x も中央寄せで求める。
        let highlight = search_highlight_x_range(
            hdc,
            state,
            &roles.name,
            text,
            label_rect,
            TextAlign::Center,
            state.selection.is_checked(index),
        );
        // 帯の縦範囲はラベル矩形そのもの（#2329）。矩形の高さが描画に選ぶフォント（`state.font`）の
        // 1 行と等しく、単一行のラベルは揃え方によらず矩形いっぱいの行ボックスになるので、
        // 名前セルの `highlight_band_y` を通す必要がない（通しても同じ値になる）
        // （`tests::a_grid_label_rect_is_one_line_box_of_the_drawn_font`）。
        if let Some((x0, x1)) = highlight
            && !state.palette.high_contrast
        {
            fill_highlight_backplate(
                hdc,
                x0,
                x1,
                label_rect.top,
                label_rect.bottom,
                state.palette.search_match_fill,
            );
        }
        let mut r = label_rect;
        crate::presentation::text_draw::draw_text(hdc, text, &mut r, grid_label_format());
        if let Some((x0, x1)) = highlight
            && state.palette.high_contrast
        {
            draw_highlight_underline(hdc, x0, x1, label_rect.bottom, label_color);
        }
    }
}

/// サムネイル未解決時のプレースホルダとして、大アイコンを枠へスケール描画する（#535）。
/// 引くアイコン（解決済み override かモデルの仮アイコンか）の決定は呼び出し側が行う
/// ＝シェルのオーバーレイ（#898）を重ねる側と同じ [`IconRef`] を使う。
///
/// 戻り値は**実際に描いた矩形**（枠より小さい）。呼び出し側がシェルのオーバーレイをその
/// 左下へ重ねるために使う。描けなかった場合は `None`。
fn draw_grid_placeholder_icon(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    icon_ref: crate::application::item_model::IconRef,
    box_x: i32,
    box_y: i32,
    thumb: i32,
) -> Option<Rect> {
    unsafe {
        let icon = if icon_ref.index >= CUSTOM_ICON_BASE {
            match state.custom_image_list {
                Some(list) => {
                    ImageList_GetIcon(list, icon_ref.index - CUSTOM_ICON_BASE, ILD_TRANSPARENT)
                }
                None => HICON::default(),
            }
        } else {
            ImageList_GetIcon(state.image_list, icon_ref.index, ILD_TRANSPARENT)
        };
        if icon.is_invalid() {
            return None;
        }
        // 小アイコン（16px 相当）を大枠へ拡大すると粗いが、実サムネイル解決までの一時表示。
        // 枠より小さめ（枠の 2/3）に中央配置して「アイコンらしさ」を残す。
        let draw = (thumb * 2 / 3).max(1);
        let dx = box_x + (thumb - draw) / 2;
        let dy = box_y + (thumb - draw) / 2;
        let _ = DrawIconEx(hdc, dx, dy, icon, draw, draw, 0, None, DI_NORMAL);
        let _ = DestroyIcon(icon);
        Some(Rect {
            x: dx,
            y: dy,
            width: draw,
            height: draw,
        })
    }
}

/// サムネイル `HBITMAP`（生ハンドル値）を枠 `(bx, by, bw, bh)` へアスペクト比維持で中央描画する。
/// 32bpp は事前乗算アルファとして `AlphaBlend`、それ以外は `StretchBlt`（HALFTONE）で拡縮する。
///
/// 戻り値は**実際に描いた矩形**（アスペクト比維持のため枠より小さい辺がある）。呼び出し側が
/// シェルのオーバーレイ（#898）をその左下へ重ねるために使う。描けなかった場合は `None`。
fn blit_thumbnail(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    raw: isize,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> Option<Rect> {
    unsafe {
        let hbmp = HBITMAP(raw as *mut core::ffi::c_void);
        let mut bm = BITMAP::default();
        if GetObjectW(
            hbmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
        {
            return None;
        }
        let (sw, sh) = (bm.bmWidth, bm.bmHeight);
        // アスペクト比を保って **DPI スケール後の枠いっぱい** に収める（#535 P2）。枠は DPI に
        // 追従して拡大するが、resolver の生成要求は 96px 固定（`DEFAULT_THUMBNAIL_SIZE`）のため、
        // ここで拡大を禁止すると 200% DPI 等で実サムネイルだけ枠の半分の大きさになり、プレース
        // ホルダ/ラベルと不揃いになる。枠へフィットさせるため上下方向いずれにもスケールする
        // （高 DPI では 96px 元画像の拡大でやや甘くなるが、生成側の DPI 対応は #534 の領分）。
        let scale = f32::min(bw as f32 / sw as f32, bh as f32 / sh as f32);
        let dw = ((sw as f32 * scale).round() as i32).max(1);
        let dh = ((sh as f32 * scale).round() as i32).max(1);
        let dx = bx + (bw - dw) / 2;
        let dy = by + (bh - dh) / 2;

        let mem = CreateCompatibleDC(Some(hdc));
        let old = SelectObject(mem, hbmp.into());
        if bm.bmBitsPixel == 32 {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = AlphaBlend(hdc, dx, dy, dw, dh, mem, 0, 0, sw, sh, blend);
        } else {
            SetStretchBltMode(hdc, STRETCH_HALFTONE);
            let _ = StretchBlt(hdc, dx, dy, dw, dh, Some(mem), 0, 0, sw, sh, SRCCOPY);
        }
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        Some(Rect {
            x: dx,
            y: dy,
            width: dw,
            height: dh,
        })
    }
}

/// 切り取り薄表示（#872）のゴースト化に使う、描画前後 2 段のヘルパの前段が控える背景。
///
/// アイコン/サムネイルを描く前の背景（選択バックプレート含む）をメモリ DC へ取り込んでおき、
/// 内容を描いた後 [`dim_end`] で 50% 定数アルファで戻す。結果は「実際の背景に対してアイコンが
/// 50% 不透明」＝ Explorer の `LVIS_CUT` 相当のゴーストで、行の選択状態に依らず正しく溶け込む。
struct DimGhost {
    mem: windows::Win32::Graphics::Gdi::HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// 矩形 `(x,y,w,h)` の現在の背景をメモリ DC へ控える（#872）。失敗時 `None`（＝ゴースト無しで
/// 通常描画にフォールバック）。呼び出し側は内容を描いた後 [`dim_end`] を必ず呼ぶこと。
fn dim_begin(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<DimGhost> {
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return None;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            return None;
        }
        let old = SelectObject(mem, bmp.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(hdc), x, y, SRCCOPY);
        Some(DimGhost {
            mem,
            bmp,
            old,
            x,
            y,
            w,
            h,
        })
    }
}

/// 控えた背景を 50% で戻してゴースト化を完成させ、メモリ DC を解放する（#872）。
fn dim_end(hdc: windows::Win32::Graphics::Gdi::HDC, g: DimGhost) {
    unsafe {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 128,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(hdc, g.x, g.y, g.w, g.h, g.mem, 0, 0, g.w, g.h, blend);
        SelectObject(g.mem, g.old);
        let _ = DeleteObject(g.bmp.into());
        let _ = DeleteDC(g.mem);
    }
}

/// 切り取り薄表示（#872）のラベル色: `color` を背景 `bg` へ 50% 寄せて弱める（グレーアウト）。
fn dim_toward(color: COLORREF, bg: COLORREF) -> COLORREF {
    let (c, b) = (color.0, bg.0);
    let mix = |shift: u32| (((c >> shift) & 0xFF) + ((b >> shift) & 0xFF)) / 2;
    COLORREF(mix(0) | (mix(8) << 8) | (mix(16) << 16))
}

/// 永続キャッシュ（#1415）から復元しただけのセルの文字色。`stale` でなければ `base` を
/// そのまま返す——**stale でないセル・他の列の色を変えてはいけない**（呼び出し側が
/// `is_cell_override_stale` で列ごとに判定してから渡す）。
fn stale_cell_color(base: COLORREF, bg: COLORREF, stale: bool) -> COLORREF {
    if stale { dim_toward(base, bg) } else { base }
}

/// 角丸バックプレートの塗り（#675）。`canvas` があれば GDI+ でアンチエイリアス描画し、
/// 無ければ直角の `FillRect` へフォールバックする。
fn fill_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
) {
    match canvas {
        Some(c) => c.fill_round_rect(rect, radius, color),
        None => unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        },
    }
}

/// 角丸バックプレートの 1px 枠（#675）。フォールバック時は直角の `FrameRect`。
/// `fallback_brush` は呼び出し元が所有・解放する。
fn frame_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
    fallback_brush: windows::Win32::Graphics::Gdi::HBRUSH,
) {
    match canvas {
        Some(c) => c.frame_round_rect(rect, radius, color, 1.0),
        None => unsafe {
            let _ = FrameRect(hdc, &rect, fallback_brush);
        },
    }
}

/// 名前列の内訳矩形。行の描画とインラインリネーム（#899）が**同じ幾何**を使うための単一の
/// 計算元。名前列は「チェックボックス（ツリーは展開トグル）→ アイコン → テキスト」の順に並ぶ。
pub(super) struct NameCellGeometry {
    /// ツリーのインデント（px）。頭打ち後の値（#1907）で、当たり判定とドロップ位置線が
    /// 描画と同じ位置を指すために使う。
    pub indent: i32,
    /// チェックボックス / 展開トグルの glyph 矩形。
    pub glyph: RECT,
    /// アイコンの左上。サイズは [`icon_extent`]。
    pub icon_x: i32,
    pub icon_y: i32,
    /// 名前テキストの矩形。
    pub text: RECT,
}

/// 名前セルへ必ず残すテキスト幅（96 DPI 基準・#1907）。
///
/// ツリーのインデントは階層に比例して伸びる一方、名前列の右端はクライアント幅で止まる
/// （ツリーは横スクロールを持たない——[`sync_tree_column_width`] が `col_width = client_width`
/// を入れる）。頭打ちが無いと残り幅が 0 以下になり、[`draw_name_text`] が `right <= left` で
/// 描画そのものを打ち切るため**名前ラベルもインラインリネームの `EDIT` も 1px も出ない**。
/// 144 DPI・ツリー幅 318px の実測では level 10 が「…」だけ、level 11 以降が完全な無表示だった。
///
/// 値は列ドラッグで作れる最小の列幅（[`COL_MIN_WIDTH`]）を借りる。同じ桁の「これ以上狭いセルは
/// 作らない」下限が既にあるのだから、定数をもう 1 つ増やさない——という以上の意味は持たせない。
/// **`COL_MIN_WIDTH` の側は列全体の下限で、こちらはテキスト矩形の下限**。名前列の下限幅は
/// この 2 つから [`name_col_min_width`] が導く（#1911）。
///
/// [`sync_tree_column_width`]: super::sync_tree_column_width
const NAME_MIN_TEXT_WIDTH: i32 = COL_MIN_WIDTH;

/// アイコンの一辺（ウィンドウ DPI 基準。100% で [`ICON_SIZE`]）。
pub(super) fn icon_extent(dpi: u32) -> i32 {
    ICON_SIZE * dpi as i32 / 96
}

/// 名前セルの「インデント以外」の左オフセット（余白＋グリフ＋余白＋アイコン＋余白）。
/// 96 DPI で 41、144 DPI で 55（#1907 の実測式 `text.left = 24*level + 55` の後半）。
fn name_cell_fixed_width(dpi: u32) -> i32 {
    let checkbox = (CHECKBOX_SIZE * dpi as i32 / 96).max(1);
    CELL_PADDING + checkbox + CELL_PADDING + icon_extent(dpi) + CELL_PADDING
}

/// インデントの上限（px）。名前テキストへ `min_text` を残す位置で頭打ちにする（#1907）。
///
/// `fixed` は [`name_cell_fixed_width`]、`col_width` は名前列の幅。列がその 3 つを足した幅に
/// 満たないときは 0＝インデントを付けない（負のインデントで左へはみ出させない）。
fn max_name_indent(col_width: i32, fixed: i32, min_text: i32) -> i32 {
    (col_width - CELL_PADDING - fixed - min_text).max(0)
}

/// 名前列を縮められる下限幅（device px, #1911）。[`max_name_indent`] が 0 を返す境界そのもので、
/// この幅ちょうどでインデント 0・テキスト幅 = `min_text` になる。
///
/// 名前セルの左端は**チェックボックスとアイコンのぶんだけ内側**から始まるので、テキストが左端から
/// 始まる列と同じ [`COL_MIN_WIDTH`] を当てると矩形が反転する。96 DPI・列幅 40 の実測では
/// `text = [41, 36)`＝幅 −5 で、名前ラベルは 1px も出ず（`draw_name_text` が `right <= left` で
/// 打ち切る）インラインリネームの `EDIT` は**幅 0** で作られた（`CreateWindowExW` に −1 が渡る）。
/// 144 DPI では下限が 60px になるぶん反転こそしないが、テキスト幅 1px・`EDIT` 幅 7px で
/// 読めないことに変わりはない。
///
/// 呼ぶのは [`col_min_width`](super::col_min_width) だけ——列幅が入る 3 経路の下限をそこ 1 か所へ
/// 集めている。
pub(super) fn name_col_min_width(dpi: u32) -> i32 {
    let min_text = NAME_MIN_TEXT_WIDTH * dpi as i32 / 96;
    CELL_PADDING + name_cell_fixed_width(dpi) + min_text
}

/// 名前テキスト矩形の右端。列が [`name_col_min_width`] に満たなくても**反転した矩形を配らない**
/// （#1911）。
///
/// 列幅を下限で押さえられない経路が 1 つ残る——ツリーは横スクロールを持たず
/// [`sync_tree_column_width`](super::sync_tree_column_width) が `col_width = client_width` を
/// 入れるため、列幅の側からは止められない。**そこが実際に反転まで届くかは測っていない**
/// （窓幅とプレビュー幅の組み合わせ次第）。ここが保証するのは到達性ではなく「どう呼ばれても
/// 反転した矩形は返さない」ことだけで、潰れた側は幅 0 の矩形になる——
/// [`draw_name_text`] は描画を打ち切り、`inline_edit::edit_rect` の `EDIT` は
/// **`2 * EDIT_PAD_X`**（96 DPI で 4px）になる。読めないが、`CreateWindowExW` へ負の幅は渡らない。
fn name_text_right(col_x: i32, col_width: i32, text_left: i32) -> i32 {
    (col_x + col_width - CELL_PADDING).max(text_left)
}

/// 名前セルが実際に使うインデント（px）。[`name_cell_geometry`] が通す唯一の経路で、
/// **テストが叩くのもここ**——`ViewState` は hwnd を作る経路でしか組めないため、幾何そのものは
/// 単体テストから呼べない。頭打ちを外す変異をここで受け止める。
fn name_cell_indent(dpi: u32, col_width: i32, raw_indent: i32) -> i32 {
    let min_text = NAME_MIN_TEXT_WIDTH * dpi as i32 / 96;
    raw_indent.min(max_name_indent(
        col_width,
        name_cell_fixed_width(dpi),
        min_text,
    ))
}

/// 名前列（`col_x` が左端・幅 `col_width`）の内訳矩形を求める。`level` はツリーのインデント段数。
///
/// インデントは [`name_cell_indent`] で頭打ちにする（#1907）。頭打ちに掛かった深さでは階層の
/// 段差が読めなくなるが、掛からなければ**名前も展開トグルも画面の外**になる（実測）ので、
/// 見えないより浅く見えるほうを採る。
pub(super) fn name_cell_geometry(
    state: &ViewState,
    col_x: i32,
    row_y: i32,
    row_h: i32,
    col_width: i32,
    level: u16,
) -> NameCellGeometry {
    let icon = icon_extent(state.dpi);
    let fixed = name_cell_fixed_width(state.dpi);
    let indent = name_cell_indent(state.dpi, col_width, state.layouter.indent_x(level));
    let glyph = checkbox_rect(state, col_x, row_y, row_h, indent);
    let icon_x = glyph.right + CELL_PADDING;
    let icon_y = row_y + (row_h - icon) / 2;
    let text_left = icon_x + icon + CELL_PADDING;
    let text = RECT {
        left: text_left,
        top: row_y,
        right: name_text_right(col_x, col_width, text_left),
        bottom: row_y + row_h,
    };
    // `fixed` は上の積み上げを畳んだ値。片方だけ動かすと頭打ちの位置が静かにずれる。
    debug_assert_eq!(
        text.left - col_x - indent,
        fixed,
        "name_cell_fixed_width が積み上げと食い違っている"
    );
    NameCellGeometry {
        indent,
        glyph,
        icon_x,
        icon_y,
        text,
    }
}

/// 行 `index` の名前セル幾何をビューから解決する。当たり判定（[`super::input`]）とドロップ
/// 位置線が**描画と同じ矩形**を使うための入口。インデントの頭打ち（#1907）は列幅に依るので、
/// `level` から直に [`Layouter::indent_x`] を引く経路を残すと描画とずれる。
///
/// 名前列は正準順で先頭に置かれる（`item_list_view` の metrics 構築が保証し、そのテストが
/// 固定している）ので `col_x = 0`。
///
/// [`Layouter::indent_x`]: super::super::layouter::Layouter::indent_x
pub(super) fn row_name_cell_geometry(state: &ViewState, index: usize) -> Option<NameCellGeometry> {
    let row = state.layouter.row_rect(index)?;
    let col = state.metrics.columns.first()?;
    debug_assert_eq!(col.column, columns::NAME, "名前列は正準順で先頭");
    let level = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .map_or(0, |r| r.level);
    Some(name_cell_geometry(
        state, 0, row.y, row.height, col.width, level,
    ))
}

/// グリッドのラベルを描く `DT_*`（#1624）。**単一行**で中央寄せし、はみ出しは末尾省略へ倒す。
///
/// 折り返し（`DT_WORDBREAK`）を使わないのは、ラベル枠がフォント 1 行ぶんだから——というより
/// 逆で、折り返しても得が無いから 1 行に決めた: `DT_WORDBREAK` が折るのは**空白と日本語だけ**
/// で、`_`/`-`/`.`/キャメルで区切られた長い名前は折れずに横へはみ出す（実測）。名前列（#1470）
/// と同じ「1 行＋拡張子を残す中間省略（#1554）」へ揃えたほうが、どの名前でも同じ規則になる。
///
/// テスト（`tests::a_grid_label_is_drawn_on_a_single_line`）が**同じ関数**で計測するので、
/// ここへ `DT_WORDBREAK` を戻すと枠に入らないことが検査で出る。
fn grid_label_format() -> DRAW_TEXT_FORMAT {
    DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX
}

/// グリッドセル（#535）のファイル名ラベル矩形。行と同じく、描画とインラインリネーム（#899）で
/// 共有する。
///
/// 高さは実測したフォント 1 行ぶん（#1624）。セル高（[`IconSize::cell_height_px`]）も同じ値から
/// 導いているので、**枠を広げる/狭めるときは片方だけ動かない**。
pub(super) fn grid_label_rect(state: &ViewState, cell: Rect) -> RECT {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    let thumb = scale(state.icon_size.thumb_px());
    let pad = scale(CELL_PADDING);
    let top = cell.y + scale(GRID_CELL_TOP_PADDING) + thumb + scale(GRID_THUMB_LABEL_GAP);
    RECT {
        left: cell.x + pad,
        top,
        right: cell.x + cell.width - pad,
        bottom: top + state.label.line_height().max(1),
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
/// `canvas` があれば GDI+ でアンチエイリアス描画する（バックプレートと同じパスで描くため、
/// GDI と GDI+ を交互に呼ばずに済む）。無ければ GDI の `CreateRoundRectRgn` へフォールバックする。
fn draw_selection_indicator(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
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
    let rect = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    match canvas {
        // 棒の左右端を丸め切る（半径＝幅の半分）。GDI の RoundRect の楕円幅 `width` と同義。
        Some(c) => c.fill_round_rect(rect, width / 2, color),
        None => unsafe {
            let rgn =
                CreateRoundRectRgn(rect.left, rect.top, rect.right, rect.bottom, width, width);
            let brush = CreateSolidBrush(color);
            let _ = FillRgn(hdc, rgn, brush);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(rgn.into());
        },
    }
}

/// 現行ネイティブ ListView の state image と同じく、枠は描かず未チェック時は無表示。
/// `rect` は名前列先頭のチェック領域（ヒットテストと共通の矩形）。
fn draw_checkbox(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    checked: bool,
    color: COLORREF,
) {
    if !checked {
        return;
    }
    unsafe {
        // レ点。左中ほど → 下端 → 右上 の 2 線分。
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let check_pen: HPEN = CreatePen(PS_SOLID, 2, color);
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
    color: COLORREF,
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
        let brush = CreateSolidBrush(color);
        let pen: HPEN = CreatePen(PS_SOLID, 1, color);
        let old_brush = SelectObject(hdc, brush.into());
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// ファイル名を幅 `width` へ中間省略して返す（#1470 / #1554）。`None` は「中間省略を使わない」
/// ＝呼び出し側は元の名前をそのまま `DT_END_ELLIPSIS` で描け、という意味。
///
/// 幅に収まらないファイル名は、語幹側を中間省略して**拡張子を必ず見せる**
/// （`長いファイル名….txt`）。幅が狭まった途端に何のファイルか分からなくなるのを避ける。
/// 次のいずれかでは従来どおり末尾省略へ倒れる。
///
/// - フォルダー（`is_dir`）——残す拡張子という概念が無く、`v1.2` のようなフォルダー名を
///   拡張子扱いして途中を削るのはただの改悪になる
/// - 拡張子が無い・詰めても割に合わない（[`fit_with_extension`] の規則）
///
/// 詳細一覧・ツリーの名前列とグリッドのラベルで共有する。**どちらも単一行**で描くので
/// （グリッドは #1624 で `DT_WORDBREAK` をやめた）、判定も「単一行の幅」1 つで足りる。
/// 行数で判定する案は、折り返しを含む `DT_CALCRECT` が日本語 1 回で 0.8ms 級（フォント
/// リンク）になり、二分探索を掛けると 1 セルで数 ms に達するため採らない。
///
/// [`fit_with_extension`]: crate::presentation::text_ellipsis::fit_with_extension
fn fit_name_for_width(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    name: &str,
    width: i32,
    is_dir: bool,
) -> Option<String> {
    if is_dir {
        return None;
    }
    // 幅は描画と同じ `DrawTextW`（`DT_CALCRECT`）で測る。別の API で測ると丸めがずれ、
    // 幅ぴったりに組み立てた文字列の末尾——残したはずの拡張子——を `DT_END_ELLIPSIS` が食う。
    crate::presentation::text_ellipsis::fit_with_extension(name, width, |s| unsafe {
        crate::presentation::text_draw::measure_width(hdc, s)
    })
}

/// [`fit_name_for_width`] をフォント世代のキャッシュ越しに引く（#1625）。描画からはこちらを使う。
///
/// 二分探索の 1 回 1 回が `DrawTextW` で、日本語はフォントリンク（`Segoe UI Variable Text` →
/// `Yu Gothic UI`）を通るため 1 回 85.7µs（96 DPI・実測）。枠に収まらない日本語名 1 件で 324µs、
/// 可視セルが数百ある `WM_PAINT` では数十 ms になる。同じフォント・同じ幅・同じ名前なら結果は
/// 変わらないので覚えておく。
///
/// `is_dir` はそのまま渡す。フォルダーを弾くのは [`LabelLayout::fitted`] 側で、そこが**キャッシュ
/// へ触れる前**の唯一の門番になっている（ここで先に弾くと、門番が 2 つに割れて片方を外しても
/// テストが緑のまま通る）。
///
/// [`LabelLayout::fitted`]: super::label_layout::LabelLayout::fitted
fn fit_name_cached(
    state: &ViewState,
    hdc: windows::Win32::Graphics::Gdi::HDC,
    name: &str,
    width: i32,
    is_dir: bool,
) -> Option<String> {
    state.label.fitted(name, width, is_dir, || {
        fit_name_for_width(hdc, name, width, is_dir)
    })
}

/// 名前列のテキストを描く（#1470）。
///
/// 詰めるのは文字列だけで矩形は変えない。名前セルの矩形はインラインリネーム（#899 / #1050）の
/// `EDIT` と共有しているので、ここを動かすと編集枠がずれる。`DT_END_ELLIPSIS` は付けたままに
/// して、はみ出しではなく省略へ倒す保険にする。
#[allow(clippy::too_many_arguments)]
fn draw_name_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    name: &str,
    orig_name: &str,
    rect: RECT,
    is_dir: bool,
    text_color: COLORREF,
    is_checked: bool,
) {
    if rect.right <= rect.left {
        return;
    }
    let fitted = fit_name_cached(state, hdc, name, rect.right - rect.left, is_dir);
    let text = fitted.as_deref().unwrap_or(name);
    let highlight = search_highlight_x_range(
        hdc,
        state,
        orig_name,
        text,
        rect,
        TextAlign::Left,
        is_checked,
    );
    let band = highlight.map(|(x0, x1)| {
        let h = unsafe { crate::presentation::text_draw::line_height(hdc) };
        (x0, x1, highlight_band_y(rect.top, rect.bottom, h))
    });
    if let Some((x0, x1, (y_top, y_bottom))) = band
        && !state.palette.high_contrast
    {
        fill_highlight_backplate(
            hdc,
            x0,
            x1,
            y_top,
            y_bottom,
            state.palette.search_match_fill,
        );
    }
    draw_text(hdc, text, rect, false);
    if let Some((x0, x1, (_, y_bottom))) = band
        && state.palette.high_contrast
    {
        draw_highlight_underline(hdc, x0, x1, y_bottom, text_color);
    }
}

/// 名前セルの一致範囲の帯の縦範囲 `(y_top, y_bottom)`（#2325）。1 行の文字の行ボックス
/// （高さ `line_h`）をセル `top..bottom` の縦中央に置き、セルからはみ出す分は切る。
/// 塗り（[`fill_highlight_backplate`]）とハイコントラストの下線（[`draw_highlight_underline`]
/// の下端）はどちらもこの帯を使う。
///
/// グリッドのラベルは矩形そのものが 1 行の行ボックスなので、この式を通さず矩形の上下端を
/// そのまま帯にしている（#2329。`draw_grid_cell` 参照）。
fn highlight_band_y(top: i32, bottom: i32, line_h: i32) -> (i32, i32) {
    let cy = (top + bottom) / 2;
    let y_top = (cy - line_h / 2).max(top);
    (y_top, (y_top + line_h).min(bottom))
}

/// 一致範囲を描く文字列の水平位置の取り方。`draw_text` の書式（`DT_LEFT` / `DT_CENTER`）と揃える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAlign {
    /// 行の名前列（`DT_LEFT`）。
    Left,
    /// グリッドのラベル（`DT_CENTER`）。
    Center,
}

/// `DrawTextW` の `DT_END_ELLIPSIS` が末尾に付ける省略記号。
const DRAWTEXT_END_ELLIPSIS: &str = "...";

/// [`state.search_highlight`](ViewState::search_highlight) と `orig_name` の一致範囲を、
/// 実際に描く文字列 `drawn_text` 上の x 座標範囲へ写す（#1469）。一致が無い・空範囲・
/// 検索していない・見えている部分に掛からないなら `None`。マークサーチ中（#2293 M2、
/// [`state.search_highlight_marked_only`](ViewState::search_highlight_marked_only)）は、
/// `is_checked` が偽の行を測定より前に `None` で弾く。
///
/// 文字列の幅を測るのは一致があるときだけ（検索していない通常の `WM_PAINT` に `DrawTextW` の
/// 測定を足さない。#1625 がキャッシュで消したのと同じ種類の費用）。
fn search_highlight_x_range(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    orig_name: &str,
    drawn_text: &str,
    rect: RECT,
    align: TextAlign,
    is_checked: bool,
) -> Option<(i32, i32)> {
    if state.search_highlight_marked_only && !is_checked {
        return None;
    }
    let matcher = state.search_highlight.as_ref()?;
    let span = matcher.match_span(orig_name)?;
    if span.start >= span.end {
        return None;
    }
    let mapped = search_highlight::drawn_span(orig_name, drawn_text, span)?;
    highlight_fill_x_range(
        drawn_text,
        mapped,
        rect.left,
        rect.right,
        align,
        |s| unsafe { crate::presentation::text_draw::measure_width(hdc, s) },
    )
}

/// [`search_highlight_x_range`] の幾何を測定関数の注入で計算する純関数。`text` は実際に描く
/// 文字列、`span` はその上のバイト範囲、`left..right` は描画矩形の水平範囲。
///
/// `text` が矩形に収まらない場合（フォルダー名・拡張子なし等で中間省略されず、`DrawTextW` の
/// `DT_END_ELLIPSIS` が末尾を省略する場合）は、文字列は矩形の左端から描かれ（中央寄せでも
/// はみ出す幅は寄せられない）、`right` から省略記号の幅を引いた位置より右は見えない。一致範囲は
/// その見えている部分で切り、見えている部分に掛からなければ `None`（中間省略の
/// [`search_highlight::drawn_span`] と同じ「消えた部分は塗らない・跨ぐなら見えている所まで」）。
fn highlight_fill_x_range(
    text: &str,
    span: std::ops::Range<usize>,
    left: i32,
    right: i32,
    align: TextAlign,
    measure: impl Fn(&str) -> i32,
) -> Option<(i32, i32)> {
    if span.start >= span.end || span.end > text.len() || right <= left {
        return None;
    }
    let avail = right - left;
    let full = measure(text);
    let (text_left, visible_right) = if full > avail {
        (left, right - measure(DRAWTEXT_END_ELLIPSIS))
    } else {
        let offset = match align {
            TextAlign::Left => 0,
            TextAlign::Center => (avail - full) / 2,
        };
        (left + offset, right)
    };
    let x0 = (text_left + measure(&text[..span.start])).max(left);
    let x1 = (text_left + measure(&text[..span.end])).min(visible_right);
    (x0 < x1).then_some((x0, x1))
}

/// 一致範囲の背面へ不透明マーカー色を塗る（ハイコントラストでは呼ばない）。
fn fill_highlight_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x0: i32,
    x1: i32,
    y_top: i32,
    y_bottom: i32,
    color: COLORREF,
) {
    unsafe {
        let r = RECT {
            left: x0,
            top: y_top,
            right: x1,
            bottom: y_bottom,
        };
        let brush = CreateSolidBrush(color);
        let _ = FillRect(hdc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// ハイコントラストで一致範囲を示す下線（現在の文字色、2px）。
fn draw_highlight_underline(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x0: i32,
    x1: i32,
    y_bottom: i32,
    color: COLORREF,
) {
    unsafe {
        let r = RECT {
            left: x0,
            top: y_bottom - 2,
            right: x1,
            bottom: y_bottom,
        };
        let brush = CreateSolidBrush(color);
        let _ = FillRect(hdc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// 1 セルのテキストを単一行・垂直中央・末尾省略で描く。
fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    right_aligned: bool,
) {
    if rect.right <= rect.left {
        return;
    }
    let align = if right_aligned { DT_RIGHT } else { DT_LEFT };
    unsafe {
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackplateColors, CELL_PADDING, INDENT_PER_LEVEL, NAME_MIN_TEXT_WIDTH, PaintArea, Rect,
        ScrollGuards, ScrollShift, TextAlign, ViewMode, cell_text_color, dim_toward, dirty_rect,
        draw_name_text, fit_name_for_width, grid_label_format, grid_label_rect, grid_overlay_rect,
        highlight_band_y, highlight_fill_x_range, item_extent_rect, name_cell_fixed_width,
        name_cell_indent, name_col_min_width, name_text_right, overlay_badge_rect, overlay_bleed,
        overlay_step, row_is_striped, scroll_shift, search_highlight_x_range, stale_cell_color,
        state_mut, touches, view_stripe_color,
    };
    use crate::presentation::theme::TextStyle;
    use crate::presentation::theme::typography::create_font;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::CreateRectRgn;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, DeleteDC,
        DeleteObject, HDC, HGDIOBJ, SelectObject,
    };

    const GROUND: COLORREF = COLORREF(0x0000_0000);
    const SELECTED: COLORREF = COLORREF(0x0000_0040);
    const SELECTED_HOVER: COLORREF = COLORREF(0x0000_0080);
    const HOVER: COLORREF = COLORREF(0x0000_0020);

    /// 交互行色（#1430）の帯を敷いた行の地。地と hover の間にある値を選ぶ。
    const STRIPE: COLORREF = COLORREF(0x0000_0010);

    fn colors(high_contrast: bool) -> BackplateColors {
        BackplateColors {
            selected: SELECTED,
            selected_hover: SELECTED_HOVER,
            hover: HOVER,
            high_contrast,
        }
    }

    #[test]
    fn only_the_modified_column_takes_the_age_color() {
        // #1416 の色が乗るのは更新日時列だけ。対照は列レジストリ全体から採る——ここを
        // 手で並べた表にすると、あとから足した列（作成日時 #1500 のような近い意味の列を
        // 含む）が静かに検査を迂回する。
        use crate::application::item_model::ItemRoles;
        use crate::presentation::itemviews::columns;

        const AGE: u32 = 0x0000_00FF;
        let roles = ItemRoles {
            // 名前列の色（#865 / #1372）も入れておく。両者が混線していれば、
            // 更新日時列がこちらを返すか、名前以外の列が色を持つ形で出る。
            text_color: Some(0x00FF_0000),
            modified_color: Some(AGE),
            ..Default::default()
        };
        assert_eq!(cell_text_color(columns::MODIFIED, &roles), Some(AGE));
        for id in columns::all_columns().filter(|id| *id != columns::MODIFIED) {
            assert_eq!(
                cell_text_color(id, &roles),
                None,
                "{} 列にも経過時間の色が乗っている",
                id.as_str()
            );
        }
        // 色を持たない行は、更新日時列でも既定色（`None`）のまま。
        assert_eq!(
            cell_text_color(columns::MODIFIED, &ItemRoles::default()),
            None
        );
    }

    #[test]
    fn the_two_date_columns_do_not_cross_their_age_colors() {
        // #1438: 作成日時列は `created_color`、更新日時列は `modified_color`。同じ帯の色表を
        // 共用するぶん、ロールを取り違えても**同じ設定なら同じ色が出て気付けない**——
        // 片方だけ有効にした行（もう片方が `None`）で測る。
        use crate::application::item_model::ItemRoles;
        use crate::presentation::itemviews::columns;

        const MODIFIED_AGE: u32 = 0x0000_00FF;
        const CREATED_AGE: u32 = 0x0000_FF00;

        let only_created = ItemRoles {
            text_color: Some(0x00FF_0000),
            created_color: Some(CREATED_AGE),
            ..Default::default()
        };
        assert_eq!(
            cell_text_color(columns::CREATED, &only_created),
            Some(CREATED_AGE)
        );
        for id in columns::all_columns().filter(|id| *id != columns::CREATED) {
            assert_eq!(
                cell_text_color(id, &only_created),
                None,
                "{} 列にも作成日時の経過時間色が乗っている",
                id.as_str()
            );
        }

        // 両方持つ行では、列ごとにそれぞれのロールが出る（片方がもう片方を上書きしない）。
        let both = ItemRoles {
            modified_color: Some(MODIFIED_AGE),
            created_color: Some(CREATED_AGE),
            ..Default::default()
        };
        assert_eq!(
            cell_text_color(columns::MODIFIED, &both),
            Some(MODIFIED_AGE)
        );
        assert_eq!(cell_text_color(columns::CREATED, &both), Some(CREATED_AGE));
    }

    #[test]
    fn the_cell_color_is_actually_wired_into_the_row_drawing() {
        // 上の検査は `cell_text_color` を純関数として測るだけなので、**呼び出し口ごと消えても
        // 緑のまま**になる（色が 1 つも出なくなっても CI は通る）。GDI の描画そのものは
        // 単体テストから観測できないので、代わりに「セル描画の直前で色を入れている」ことを
        // 製品側のソースで固定する（セルフレビュー medium）。
        //
        // 数えるのは `#[cfg(test)]` より前のスライスだけ——テストコードにも同じ綴りがあるため、
        // ファイル全体で `contains` すると本数が合わなくなる。
        let src = crate::source_of!("renderer.rs");
        let product = src
            .split_once("#[cfg(test)]")
            .expect("テストモジュールの目印が見つからない")
            .0;
        assert_eq!(
            product
                .matches("cell_text_color(spec.column, &roles)")
                .count(),
            1,
            "セル描画から `cell_text_color` の呼び出しが消えている（経過時間の色が出なくなる）"
        );
        // 引いた色が `SetTextColor` へ渡っていること。整形に依存しないよう、綴りの位置ではなく
        // 「呼び出しの直前 200 文字の中にある」で見る（前後は日本語コメントなので**文字**単位。
        // バイトで切ると UTF-8 の境界を割って panic する）。
        let call = product
            .find("cell_text_color(spec.column, &roles)")
            .expect("呼び出しが無い");
        let before = &product[..call];
        let window: String = before
            .chars()
            .skip(before.chars().count().saturating_sub(200))
            .collect();
        assert!(
            window.contains("SetTextColor"),
            "`cell_text_color` の戻り値が `SetTextColor` へ渡っていない:\n{window}"
        );
    }

    #[test]
    fn a_settled_backplate_matches_the_pre_motion_colors() {
        // フェード（#682）は状態の**間**を埋めるだけで、静止した見た目は #675 / #731 のまま。
        // 端がずれると、アニメーションを切っている環境で配色が変わってしまう。
        let c = colors(false);
        assert_eq!(
            c.fill(false, 0.0, GROUND),
            None,
            "hover 無しの未選択行は塗らない"
        );
        assert_eq!(c.fill(false, 1.0, GROUND), Some(HOVER));
        assert_eq!(c.fill(true, 0.0, GROUND), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, GROUND), Some(SELECTED_HOVER));
    }

    /// #1430: hover の補間の始点は**その行の地**。帯を敷いた行では帯の色から始まる。
    ///
    /// 地をビュー共通の [`Palette::bg`] に決め打つと、hover が乗り始めた瞬間にその行の帯が
    /// 消えて地色へ飛ぶ（`alpha` が小さいほど帯との差が大きい）。`ground` を引数にしたのは
    /// そのため——フィールドに残すと、行ごとに差し替え忘れても型が教えてくれない。
    #[test]
    fn a_striped_row_fades_from_the_stripe_not_the_view_ground() {
        let c = colors(false);
        assert_eq!(
            c.fill(false, 0.0, STRIPE),
            None,
            "hover 前は塗らない（帯は行の描画側が既に敷いている）"
        );
        let start = c.fill(false, 0.01, STRIPE).expect("入りぎわは塗る");
        assert!(
            start.0 >= STRIPE.0 && start.0 < HOVER.0,
            "帯の色から hover へ向かっていない: {start:?}"
        );
        // 同じ濃さでも、地が違えば結果が違う（＝地を無視していない）。
        assert_ne!(
            c.fill(false, 0.5, STRIPE),
            c.fill(false, 0.5, GROUND),
            "行の地が補間に効いていない"
        );
        // 乗り切ったところは地に依らず hover 色（静止した見た目は #675 のまま）。
        assert_eq!(c.fill(false, 1.0, STRIPE), Some(HOVER));
        // 選択面は行の地を覆うので、帯があっても無くても同じ。
        assert_eq!(c.fill(true, 0.0, STRIPE), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, STRIPE), Some(SELECTED_HOVER));
    }

    #[test]
    fn a_partial_hover_lands_between_the_two_states() {
        let c = colors(false);
        let midway = c.fill(false, 0.5, GROUND).expect("途中の hover は塗る");
        assert!(
            midway.0 > GROUND.0 && midway.0 < HOVER.0,
            "地と hover の間に無い: {midway:?}"
        );
        let midway = c.fill(true, 0.5, GROUND).expect("選択行は常に塗る");
        assert!(
            midway.0 > SELECTED.0 && midway.0 < SELECTED_HOVER.0,
            "選択面と選択+hover 面の間に無い: {midway:?}"
        );
    }

    #[test]
    fn high_contrast_never_fills_an_unselected_hover() {
        // HC の hover は面ではなく 1px 枠（#905）。濃さに関わらず塗らない。
        let c = colors(true);
        for alpha in [0.0, 0.5, 1.0] {
            assert_eq!(c.fill(false, alpha, GROUND), None, "alpha={alpha}");
            assert_eq!(c.fill(false, alpha, STRIPE), None, "帯があっても同じ");
        }
        // 選択面は HC でも塗る（塗らないとどれが選択中か分からない）。
        assert_eq!(c.fill(true, 0.0, GROUND), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, GROUND), Some(SELECTED_HOVER));
    }

    /// #1430: 帯を敷くのは詳細（List）表示だけ。
    ///
    /// グリッドとツリーは同じ `ItemListView` の別モードで、行の描画経路（`draw_row_backplates`）を
    /// ツリーと共有している。モードを見ないと**ツリーにも縞が出る**——階層をインデントで読ませる
    /// 場所に、親子関係と無関係な 1 行おきの帯が重なる。
    #[test]
    fn only_the_details_view_gets_a_stripe() {
        assert_eq!(
            view_stripe_color(ViewMode::List, Some(STRIPE)),
            Some(STRIPE)
        );
        assert_eq!(view_stripe_color(ViewMode::Grid, Some(STRIPE)), None);
        assert_eq!(view_stripe_color(ViewMode::Tree, Some(STRIPE)), None);
        // 設定オフ・ハイコントラスト（`Theme::alternating_row_fill` が `None`）はモードに依らず
        // 敷かない。
        for mode in [ViewMode::List, ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(view_stripe_color(mode, None), None, "{mode:?}");
        }
    }

    /// #1430: 行の当たり判定は帯と同じくクライアント幅いっぱい。
    ///
    /// 帯は列の合計幅ではなくクライアント幅まで敷く（列が幅に届かないと縞が画面の途中で切れて
    /// 縦の継ぎ目が出るため）。塗りだけ広げて判定を `row_rect` の幅のままにすると、**列より右
    /// だけが更新矩形になったコマでその行が飛ばされ**、帯の右側が地のまま残る。
    ///
    /// グリッドのセルは広げない——セルは隙間なく並ぶので、広げると 1 セルの無効化がその行の
    /// セル全部を巻き込む。
    #[test]
    fn a_row_is_measured_across_the_client_width_only_while_striped() {
        let row = Rect {
            x: 0,
            y: 40,
            width: 300, // 列の合計幅
            height: 20,
        };
        let widened = item_extent_rect(Some(STRIPE), row, 900);
        assert_eq!((widened.x, widened.width), (0, 900));
        assert_eq!(
            (widened.y, widened.height),
            (row.y, row.height),
            "縦は動かさない"
        );
        // 帯を敷かない構成（既定オフ・グリッド・ツリー）では #1430 以前の幾何のまま。広げると、
        // 列より右だけが更新矩形になったコマで、描くものが無いのに全可視行を通すことになる。
        assert_eq!(
            item_extent_rect(None, row, 900),
            row,
            "帯を敷かないのに広げている"
        );
        for mode in [ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(
                item_extent_rect(view_stripe_color(mode, Some(STRIPE)), row, 900),
                row,
                "{mode:?} は帯を敷かないので広げない"
            );
        }
        // クライアントより列が広い（横スクロールぶん）ときは狭めない。
        assert_eq!(item_extent_rect(Some(STRIPE), row, 100).width, 300);

        // 列より右だけが汚れたコマ: 広げた矩形なら拾い、`row_rect` のままだと落とす。
        let dirty = RECT {
            left: 500,
            top: 40,
            right: 900,
            bottom: 60,
        };
        let area = PaintArea {
            bounds: dirty,
            region: None,
        };
        assert!(area.touches(widened, 0), "帯を敷く幅で測れば拾う");
        assert!(
            !area.touches(row, 0),
            "列の合計幅のままだと落ちる（この差が #1430 の穴）"
        );
        assert!(
            !area.touches(item_extent_rect(None, row, 900), 0),
            "帯オフでは拾わないまま（#1430 以前と同じ）"
        );
    }

    /// #1430: 縞は 2 行目から始まり、1 行おきに続く。
    ///
    /// 先頭行を地のままにするのは、設定を切ったときと一覧の上端が一致するため。偶数側を塗ると
    /// 「オンにした瞬間に一番上の行の色が変わる」ので、切り替えたことに気付きにくい。
    #[test]
    fn the_stripe_starts_at_the_second_row() {
        let striped: Vec<bool> = (0..6).map(row_is_striped).collect();
        assert_eq!(striped, [false, true, false, true, false, true]);
    }

    #[test]
    fn grid_overlay_sits_at_bottom_left_of_the_drawn_image() {
        // 枠いっぱいのサムネイル（144×144）: 短辺の半分＝72 の正方形が左下へ。
        let r = grid_overlay_rect(
            Rect {
                x: 10,
                y: 20,
                width: 144,
                height: 144,
            },
            24,
        );
        assert_eq!(
            (r.x, r.y, r.width, r.height),
            (10, 20 + 144 - 72, 72, 72),
            "左端は絵の左端、下端は絵の下端に揃う"
        );
    }

    #[test]
    fn grid_overlay_uses_short_side_of_non_square_image() {
        // アスペクト比維持で横長になったサムネイル: 基準は短辺（高さ）。
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 144,
                height: 80,
            },
            24,
        );
        assert_eq!((r.width, r.height), (40, 40));
        // 下端は絵の下端（枠ではない）に揃う。
        assert_eq!(r.y, 80 - 40);
    }

    #[test]
    fn grid_overlay_respects_min_size_but_never_exceeds_the_image() {
        // 絵が小さいと短辺の半分が下限を割るので下限まで持ち上げる。
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 40,
            },
            24,
        );
        assert_eq!((r.width, r.height), (24, 24));
        // ただし絵そのものより大きくはしない（下限が短辺を超える場合）。
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
            24,
        );
        assert_eq!((r.width, r.height), (16, 16));
        assert_eq!(r.y, 0, "絵と同じ大きさなら上端も一致する");
    }

    #[test]
    fn grid_overlay_stays_positive_for_degenerate_rects() {
        // 退化した矩形でも 0 以下の幅を `DrawIconEx` へ渡さない。
        let r = grid_overlay_rect(
            Rect {
                x: 5,
                y: 5,
                width: 0,
                height: 10,
            },
            0,
        );
        assert!(r.width >= 1 && r.height >= 1);
    }

    // ---- 部分再描画の更新矩形（#1660）----

    /// 更新矩形。100x100 の正方形で、辺で接するだけの項目と 1px 重なる項目を作り分けられる。
    const DIRTY: RECT = RECT {
        left: 100,
        top: 100,
        right: 200,
        bottom: 200,
    };

    /// 左上が `(x, y)` の 50x50 の項目（セル相当）。
    fn item(x: i32, y: i32) -> Rect {
        Rect {
            x,
            y,
            width: 50,
            height: 50,
        }
    }

    #[test]
    fn the_dirty_rect_is_clamped_to_the_client() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // `rcPaint` はクライアントの外側まで来ることがある（BeginPaint の更新領域は
        // ウィンドウの移動・リサイズで一時的にはみ出す）。背景・クリップ・`BitBlt` が
        // 同じ矩形を見る以上、ここで 1 度だけ切り詰める。
        let wide = RECT {
            left: -20,
            top: -10,
            right: 900,
            bottom: 700,
        };
        assert_eq!(dirty_rect(wide, client), Some(client));
        // 内側はそのまま。
        let inner = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert_eq!(dirty_rect(inner, client), Some(inner));
    }

    #[test]
    fn an_empty_dirty_rect_is_none() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // 面積 0（`BeginPaint` は更新領域が空でも呼ばれ得る）。
        assert_eq!(
            dirty_rect(
                RECT {
                    left: 5,
                    top: 5,
                    right: 5,
                    bottom: 50
                },
                client
            ),
            None
        );
        // クライアントの外だけを指している（0 件時にサイズが 0 になったビュー等）。
        assert_eq!(
            dirty_rect(
                RECT {
                    left: 900,
                    top: 0,
                    right: 1000,
                    bottom: 600
                },
                client
            ),
            None
        );
        assert_eq!(
            dirty_rect(
                inner_rect(),
                RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0
                }
            ),
            None,
            "クライアントが 0 幅なら描くものは無い"
        );
    }

    // ------------------------------------------------------------
    // スクロールの部分再描画（#1661）
    // ------------------------------------------------------------

    /// クライアント 800x600・ヘッダー 24px。行領域は y=24..600（高さ 576）。
    const CLIENT: RECT = RECT {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    const HEADER_H: i32 = 24;

    /// どの門番も立っていない状態。
    const OPEN: ScrollGuards = ScrollGuards {
        rubber_band: false,
        dragging: false,
        inline_edit: false,
    };

    fn shift(prev: i32, next: i32) -> Option<ScrollShift> {
        scroll_shift(prev, next, CLIENT, HEADER_H, OPEN)
    }

    #[test]
    fn scrolling_shifts_the_rows_area_by_the_offset_delta() {
        // 下へスクロール（offset が増える）＝内容は上へ動くので dy は負。
        let down = shift(0, 30).expect("ずらせる");
        assert_eq!(down.dy, -30);
        // 上へスクロール（offset が減る）＝内容は下へ動くので dy は正。
        assert_eq!(shift(30, 0).expect("ずらせる").dy, 30);
    }

    #[test]
    fn the_header_band_never_moves() {
        // ヘッダー（#834）はスクロールしない。ここを `client` のままにすると、列見出しごと
        // 上下へ流れて露出した帯にも描かれない（`paint` はヘッダーを常に y=0 から描くため）。
        let area = shift(0, 30).expect("ずらせる").area;
        assert_eq!(area.top, HEADER_H);
        assert_eq!(
            (area.left, area.right, area.bottom),
            (CLIENT.left, CLIENT.right, CLIENT.bottom)
        );
    }

    #[test]
    fn a_frame_that_did_not_scroll_falls_back_to_a_full_repaint() {
        // `sync_scroll_pos` は選択・フォーカスを変えた経路からも呼ばれ、その再描画をこの
        // 全面無効化へ委ねている（`input::apply_outcome` は呼んだら `return` する）。
        // 動いていないコマでずらす側へ倒すと、**何も無効化しないまま選択が映らない**。
        assert_eq!(shift(120, 120), None);
    }

    #[test]
    fn a_jump_larger_than_the_rows_area_falls_back_to_a_full_repaint() {
        let height = CLIENT.bottom - HEADER_H;
        assert_eq!(shift(0, height - 1).expect("ずらせる").dy, -(height - 1));
        // ちょうど高さぶん動くと残る画素が 1 行も無い（`ScrollWindowEx` の `BitBlt` が無駄）。
        assert_eq!(shift(0, height), None);
        assert_eq!(shift(height + 500, 0), None);
    }

    #[test]
    fn a_view_without_a_rows_area_falls_back_to_a_full_repaint() {
        // ヘッダーがクライアントを埋めている / 幅が無い。
        assert_eq!(scroll_shift(0, 30, CLIENT, CLIENT.bottom, OPEN), None);
        let no_width = RECT { right: 0, ..CLIENT };
        assert_eq!(scroll_shift(0, 30, no_width, HEADER_H, OPEN), None);
    }

    #[test]
    fn client_fixed_drawing_falls_back_to_a_full_repaint() {
        // クライアント座標に固定された描画があるコマは画素をずらせない。3 つを**別々に**
        // 立てて確かめる——1 つにまとめると、判定から 1 つ落としても検査が緑のまま通る。
        for (name, guards) in [
            (
                "ラバーバンド（#838）は起点がコンテンツ座標・現在位置がクライアント座標で形が変わる",
                ScrollGuards {
                    rubber_band: true,
                    ..OPEN
                },
            ),
            (
                "D&D（#587）の DropHighlight::View はビュー外周の枠",
                ScrollGuards {
                    dragging: true,
                    ..OPEN
                },
            ),
            (
                "インラインリネーム（#899）の EDIT は子ウィンドウで画素と一緒には動かない",
                ScrollGuards {
                    inline_edit: true,
                    ..OPEN
                },
            ),
        ] {
            assert_eq!(
                scroll_shift(0, 30, CLIENT, HEADER_H, guards),
                None,
                "{name}"
            );
        }
    }

    fn inner_rect() -> RECT {
        RECT {
            left: 10,
            top: 10,
            right: 20,
            bottom: 20,
        }
    }

    /// 離れた 2 か所を無効化したコマでは、**外接矩形に入るだけ**の項目は描かない（#1695）。
    ///
    /// スクロールで露出した帯（全幅・薄い）と、選択が変わったセル（狭い・離れた位置）を
    /// 同じコマで無効化する形。外接矩形だけで判定していた頃は、間に挟まれた項目まで
    /// 描き直していた（グリッドの実測で 3 セルのはずが 45 セル）。
    #[test]
    fn an_item_inside_the_bounds_but_outside_the_region_is_skipped() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 400,
        };
        // 上端の帯（0..400 x 0..50）と、左下のセル（0..50 x 350..400）。
        let between = item(100, 175);
        unsafe {
            let region = CreateRectRgn(0, 0, 400, 50);
            let cell = CreateRectRgn(0, 350, 50, 400);
            windows::Win32::Graphics::Gdi::CombineRgn(
                Some(region),
                Some(region),
                Some(cell),
                windows::Win32::Graphics::Gdi::RGN_OR,
            );
            let area = PaintArea {
                bounds,
                region: Some(region),
            };
            // 帯・セルに掛かる項目は描く。
            assert!(area.touches(item(100, 0), 0), "露出した帯の項目");
            assert!(area.touches(item(0, 350), 0), "選択が変わったセル");
            // 外接矩形の内側だが領域の外＝描かない。
            assert!(!area.touches(between, 0), "帯とセルの間の項目");
            // 余裕（隅バッジ）は領域の判定にも効く。
            assert!(area.touches(item(100, 51), 25), "帯へはみ出す項目");

            // 領域を持たない（`GetUpdateRgn` が使えなかった）ときは外接矩形へ落ちる
            // ＝ #1660 までの挙動。同じ項目を描いてしまう側なので表示は変わらない。
            let bounds_only = PaintArea {
                bounds,
                region: None,
            };
            assert!(bounds_only.touches(between, 0));

            let _ = DeleteObject(region.into());
            let _ = DeleteObject(cell.into());
        }
    }

    #[test]
    fn only_items_that_overlap_the_dirty_rect_are_drawn() {
        // 完全に外（左上・右下）。
        assert!(!touches(item(0, 0), DIRTY, 0));
        assert!(!touches(item(300, 300), DIRTY, 0));
        // 辺で接するだけ＝掛かっていない（更新矩形は半開区間）。ここを `>=` にすると、
        // 1 セルの無効化で必ず隣の 1 列・1 行も描き直すことになる。
        assert!(!touches(item(50, 100), DIRTY, 0), "右端が left と一致");
        assert!(!touches(item(200, 100), DIRTY, 0), "左端が right と一致");
        assert!(!touches(item(100, 50), DIRTY, 0), "下端が top と一致");
        assert!(!touches(item(100, 200), DIRTY, 0), "上端が bottom と一致");
        // 1px 重なれば掛かっている。
        assert!(touches(item(51, 100), DIRTY, 0));
        assert!(touches(item(199, 199), DIRTY, 0));
        assert!(touches(item(100, 51), DIRTY, 0));
        // 内側・跨ぎ。
        assert!(touches(item(120, 120), DIRTY, 0));
        assert!(touches(
            Rect {
                x: 0,
                y: 0,
                width: 400,
                height: 400
            },
            DIRTY,
            0
        ));
    }

    #[test]
    fn an_item_that_bleeds_into_the_dirty_rect_is_still_drawn() {
        // 隅バッジ（#887）は項目の矩形の外へ出る。余裕を足した側だけが掛かる位置に置いて、
        // 余裕 0 では飛ばされ、余裕 5 では描かれることを対にする——ここを取り違えると、
        // 隣の項目だけを無効化したコマでバッジが消える。
        let just_outside = item(45, 100); // 右端 95、更新矩形の左端 100 の 5px 手前
        assert!(!touches(just_outside, DIRTY, 0));
        assert!(
            !touches(just_outside, DIRTY, 5),
            "余裕ちょうどでは接するだけ"
        );
        assert!(touches(just_outside, DIRTY, 6));
        // 上下も同じ規則で効く。
        let above = item(100, 45);
        assert!(!touches(above, DIRTY, 0));
        assert!(touches(above, DIRTY, 6));
    }

    #[test]
    fn a_corner_badge_never_leaves_the_icon_box_by_more_than_the_bleed() {
        use crate::application::item_model::OverlayCorner;
        // 「掛からない項目を飛ばしてよい」根拠そのもの。バッジの径・重ねの間隔・枠に収める
        // 個数（`draw_overlays` の `fits`）と、余裕 `overlay_bleed` が同じ幾何から出ている
        // ことを固定する。径だけ変えて余裕を変え忘れると、ここが落ちる。
        for dpi in [96_u32, 120, 144, 192, 240] {
            // 詳細表示のアイコン枠（16 論理 px）とグリッドの 3 段（96 / 144 / 192）。
            for icon_px in [16, 96, 144, 192] {
                let size = icon_px * dpi as i32 / 96;
                let icon = RECT {
                    left: 40,
                    top: 60,
                    right: 40 + size,
                    bottom: 60 + size,
                };
                let bleed = overlay_bleed(dpi);
                // `draw_overlays` が実際に描く個数（枠幅に収まるぶん）。
                let fits = (size / overlay_step(dpi) + 1).max(1);
                for corner in [
                    OverlayCorner::TopLeft,
                    OverlayCorner::TopRight,
                    OverlayCorner::BottomLeft,
                    OverlayCorner::BottomRight,
                ] {
                    for i in 0..fits {
                        let b = overlay_badge_rect(corner, icon, i, dpi);
                        assert!(
                            b.left >= icon.left - bleed
                                && b.top >= icon.top - bleed
                                && b.right <= icon.right + bleed
                                && b.bottom <= icon.bottom + bleed,
                            "バッジが余裕 {bleed} を超えてはみ出した \
                             (dpi={dpi}, icon={icon_px}, {corner:?}, i={i}): {b:?} ⊄ {icon:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_corner_badge_really_does_leave_the_row() {
        use crate::application::item_model::OverlayCorner;
        // 対照: 余裕がそもそも要るのか。詳細表示は行高 20・アイコン 16（上下の余白 2）で、
        // 上隅のバッジは**行の外**へ出る。ここが成り立たなくなったら（バッジが枠の内側へ
        // 収まる設計に変わったら）余裕は不要になり、上のテストは何も守らなくなる。
        let dpi = 96;
        let row_top = 100;
        let icon = RECT {
            left: 40,
            top: row_top + 2,
            right: 56,
            bottom: row_top + 18,
        };
        let b = overlay_badge_rect(OverlayCorner::TopLeft, icon, 0, dpi);
        assert!(b.top < row_top, "バッジが行の外へ出ていない: {b:?}");
        assert!(
            row_top - b.top <= overlay_bleed(dpi),
            "余裕が足りない: {b:?}"
        );
    }

    #[test]
    fn dim_toward_blends_each_channel_at_50_percent() {
        // 白を黒背景へ 50% 寄せると各チャンネル 0x7F。
        assert_eq!(
            dim_toward(COLORREF(0x00FF_FFFF), COLORREF(0)).0,
            0x007F_7F7F
        );
        // 同色どうしは不変（自分自身への 50% ブレンド）。
        assert_eq!(
            dim_toward(COLORREF(0x0012_3456), COLORREF(0x0012_3456)).0,
            0x0012_3456
        );
        // COLORREF は 0x00BBGGRR。R=0xFF のみを黒背景へ寄せると 0x7F が R チャンネルへ入る。
        assert_eq!(
            dim_toward(COLORREF(0x0000_00FF), COLORREF(0)).0,
            0x0000_007F
        );
    }

    /// stale なセルだけ `dim_toward` へ寄る。stale でなければ `base` をそのまま返す——
    /// ここが `stale` を無視して常に寄せる変異を入れると、他の列（stale でない）まで
    /// 薄く描かれてしまう。
    #[test]
    fn stale_cell_color_only_dims_when_stale() {
        let base = COLORREF(0x0000_00FF);
        let bg = COLORREF(0);
        assert_eq!(
            stale_cell_color(base, bg, false).0,
            base.0,
            "stale でなければ base のまま（他の列の色を変えてはいけない）"
        );
        assert_eq!(
            stale_cell_color(base, bg, true).0,
            dim_toward(base, bg).0,
            "stale なら dim_toward と同じ結果になるべき"
        );
        assert_ne!(
            stale_cell_color(base, bg, true).0,
            base.0,
            "stale なのに色が変わっていない"
        );
    }

    // ---- グリッドのラベルの中間省略（#1554）と 1 行運用（#1624）----
    //
    // ここだけは擬似メジャーではなく**実フォント**で測る。規則そのもの（幅に収まるまで語幹を
    // 削る）は `presentation::text_ellipsis` の純粋テストが押さえているので、ここが確かめるのは
    // 「実際の描画フラグで描いたラベルが枠 1 行に収まる」——グリッドへ名前列と同じ規則を
    // 流用してよい根拠そのもの。

    /// タイプランプの Body（一覧本文）を選んだメモリ DC で `f` を走らせる。
    fn with_body_font<R>(f: impl FnOnce(HDC) -> R) -> R {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = create_font(TextStyle::Body, 96, None, None);
            let old = SelectObject(hdc, HGDIOBJ(font.0));
            let out = f(hdc);
            SelectObject(hdc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteDC(hdc);
            out
        }
    }

    /// 幅 `width` で折り返したときに必要な (幅, 高さ)。フラグはラベルの描画と同じ
    /// （`DT_END_ELLIPSIS` だけは外す——付けたまま測ると幅が枠へ丸められ、はみ出しているのか
    /// 収まっているのかが分からなくなる。実測: 幅 168 の名前が 93 として返る）。
    fn wrapped_extent(hdc: HDC, text: &str, width: i32) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        unsafe {
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rect,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
            );
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// 幅 `width` の枠へ**実際の描画フラグ**でラベルを描くのに要する高さ（#1624）。
    ///
    /// フラグは [`grid_label_format`] を通す——テストが自前で `DT_*` を並べると、実装から
    /// `DT_SINGLELINE` が消えてもここは 1 行のままで緑になる。
    fn label_extent(hdc: HDC, text: &str, width: i32) -> i32 {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        unsafe {
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rect,
                grid_label_format() | DT_CALCRECT,
            );
        }
        rect.bottom - rect.top
    }

    /// グリッドのラベル幅（96 DPI）。`IconSize` の 3 段（枠 96 / 144 / 192）＋左右の余白から
    /// [`grid_label_rect`] が作る幅と一致する。
    const GRID_LABEL_WIDTHS: [i32; 3] = [112, 160, 208];

    /// どの段の幅にも収まらない長さの名前と、残るべき拡張子。
    const LONG_NAMES: [(&str, &str); 4] = [
        (
            "very-long-report-name-for-the-2026-fiscal-year-final.txt",
            ".txt",
        ),
        (
            "my very long document name here for the 2026 fiscal year.docx",
            ".docx",
        ),
        (
            "とても長い日本語のファイル名です2026年度の集計結果.txt",
            ".txt",
        ),
        (
            "archive-of-something-really-large-and-verbose-2026.tar.gz",
            ".gz",
        ),
    ];

    /// 実際に描くフラグでラベルを描いたとき、必要な高さが**枠 1 行ぶんで足りる**（#1624）。
    ///
    /// 旧実装はラベル枠を 96 DPI 基準の 34px（＝ #535 当時のフォントの 2 行ぶん）で固定し、
    /// `DT_WORDBREAK` で折り返していた。Body 14px の行高 19px では 2 行 = 38px が枠に入らず、
    /// 2 行目が下端で縦に切られる。ここでは
    ///
    /// - 対照として、折り返しを許すと 1 行に収まらない名前であることを先に確かめ（これが
    ///   無いと「元から 1 行の名前」で緑になり、検査が何も守らない）、
    /// - 実際の描画フラグ（[`grid_label_format`]）では行高ちょうどで収まり、
    /// - 詰めた文字列は拡張子（#1554）を残したまま単一行の幅に収まる
    ///
    /// ことを対にする。**詰めないフォルダー名（#1554 は `is_dir` で早期 return する）まで
    /// 対象に含める**——実機で切れていたのはまさにその経路。
    #[test]
    fn a_grid_label_is_drawn_on_a_single_line() {
        with_body_font(|hdc| {
            let lh = unsafe { crate::presentation::text_draw::line_height(hdc) };
            assert!(lh > 0, "行高が測れていない");
            // 空白入り・日本語のフォルダー名（詰めない側）。`_`/`-` 区切りは元から折れないので
            // 対照にならない。
            const WRAPPING_FOLDERS: [&str; 2] = [
                "Annual Report 2026 Final Version For The Fiscal Committee",
                "とても長い日本語のフォルダー名です2026年度の集計結果と補足資料",
            ];
            for width in GRID_LABEL_WIDTHS {
                for (name, ext) in LONG_NAMES {
                    // 対照: 詰める前は枠に収まっていない（横へはみ出すか、折り返せば 2 行以上）。
                    // これが無いと「元から収まっていた」名前で緑になり、検査が何も守らない。
                    let (raw_w, raw_h) = wrapped_extent(hdc, name, width);
                    assert!(
                        raw_w > width || raw_h > lh,
                        "元の名前が幅 {width} に収まっている＝検査の対象になっていない: {name}"
                    );
                    let fitted = fit_name_for_width(hdc, name, width, false)
                        .unwrap_or_else(|| panic!("幅 {width} で詰められていない: {name}"));
                    assert!(
                        fitted.ends_with(ext),
                        "拡張子が残っていない（幅 {width}）: {fitted}"
                    );
                    // 詰める判定に使った尺度（単一行の幅）そのもので枠に収まる。
                    let single =
                        unsafe { crate::presentation::text_draw::measure_width(hdc, &fitted) };
                    assert!(single <= width, "単一行で幅 {width} を超えた: {fitted}");
                    assert_eq!(
                        label_extent(hdc, &fitted, width),
                        lh,
                        "詰めたラベルが 1 行に収まらない（幅 {width}）: {fitted}"
                    );
                }
                for name in WRAPPING_FOLDERS {
                    // 対照: 折り返しを許すと 2 行以上になる＝旧実装で切れていた名前。
                    assert!(
                        wrapped_extent(hdc, name, width).1 > lh,
                        "折り返しても 1 行のまま＝対照になっていない（幅 {width}）: {name}"
                    );
                    // フォルダーは詰めない（#1554）。それでも枠 1 行に収まる。
                    assert_eq!(fit_name_for_width(hdc, name, width, true), None);
                    assert_eq!(
                        label_extent(hdc, name, width),
                        lh,
                        "フォルダー名が 1 行に収まらない（幅 {width}）: {name}"
                    );
                }
            }
        });
    }

    #[test]
    fn a_grid_label_that_fits_is_left_alone() {
        // 収まる名前は詰めない（`None` = 元の名前をそのまま描く）。ここが `Some` を返すように
        // なると、収まっているのに `…` が入る。
        with_body_font(|hdc| {
            for width in GRID_LABEL_WIDTHS {
                assert_eq!(fit_name_for_width(hdc, "a.txt", width, false), None);
            }
        });
    }

    #[test]
    fn a_folder_label_falls_back_to_end_ellipsis() {
        // フォルダーは拡張子という概念が無い。`v1.2` のような名前の途中を削るのは改悪なので、
        // 名前列（#1470）と同じく末尾省略へ倒す。同じ名前でもファイルなら詰まることを対にして
        // 確かめる——`is_dir` を見なくなっても片方だけでは気付けない。
        with_body_font(|hdc| {
            let name = "very-long-folder-name-for-the-2026-fiscal-year.v1.2";
            assert_eq!(fit_name_for_width(hdc, name, 112, true), None);
            assert!(fit_name_for_width(hdc, name, 112, false).is_some());
        });
    }

    /// 名前セルの固定分（インデント以外の左オフセット）。#1907 の実測 `text.left = 24*level + 55`
    /// が拠って立つ値なので、積み上げを変えたらここで落ちる。
    #[test]
    fn the_name_cell_fixed_offset_matches_the_measured_constant() {
        assert_eq!(name_cell_fixed_width(96), 4 + 13 + 4 + 16 + 4);
        assert_eq!(
            name_cell_fixed_width(144),
            55,
            "144 DPI: 4 + 19 + 4 + 24 + 4"
        );
    }

    /// 深い階層でもインデントは名前テキストを食い尽くさない（#1907）。
    ///
    /// 144 DPI・ツリー幅 318px（実測時のペイン幅）で測る。叩くのは幾何が実際に通す
    /// [`name_cell_indent`]——`name_cell_geometry` は `ViewState` を要るので単体では呼べないが、
    /// インデントを決める判断はこの 1 関数に閉じているので、ここが頭打ちを外す変異を受け止める。
    ///
    /// 頭打ちが無い側（`raw`）は **level 11 で残り幅が負**になり、`draw_name_text` が
    /// `right <= left` で描画を打ち切る＝ラベルも `EDIT` も 1px も出ない
    /// （実機で level 11/12 が無表示・level 10 は「…」だけ）。
    #[test]
    fn a_deep_tree_indent_keeps_a_minimum_name_width() {
        const DPI: i32 = 144;
        const COL_WIDTH: i32 = 318;
        let fixed = name_cell_fixed_width(DPI as u32);
        let min_text = NAME_MIN_TEXT_WIDTH * DPI / 96;
        let indent_per = INDENT_PER_LEVEL * DPI / 96;
        // `name_cell_geometry` の text.left / text.right と同じ引き算。
        let text_width = |indent: i32| COL_WIDTH - CELL_PADDING - fixed - indent;

        for level in 0..20i32 {
            let raw = level * indent_per;
            let indent = name_cell_indent(DPI as u32, COL_WIDTH, raw);
            assert!(
                text_width(indent) >= min_text,
                "level {level}: 頭打ち後の残り幅が最小幅を割った"
            );
            // 収まる階層は素のインデントのまま（浅い側で段差が読めなくならない）。
            if text_width(raw) >= min_text {
                assert_eq!(indent, raw, "level {level}: 収まる階層まで頭打ちにした");
            }
        }

        // 頭打ちが要る理由（実測と一致することを式で固定する）。上のループはこの 2 行が
        // 示す状態を `name_cell_indent` が防いでいることを見ている。
        assert!(
            text_width(11 * indent_per) <= 0,
            "level 11 の素のインデントは残り幅を 0 以下にする"
        );
        assert!(
            text_width(10 * indent_per) < min_text,
            "level 10 は「…」だけ"
        );
    }

    /// 名前列が固定分＋最小テキスト幅に満たないときも、インデントは負にならない（#1907）。
    ///
    /// `col_width = 0` は列幅を測る側（`autofit`）が `text.left` を引くために渡す値。
    /// そこは `level = 0` なので頭打ちの有無で `text.left` は変わらない。
    #[test]
    fn a_narrow_name_column_gets_no_indent_instead_of_a_negative_one() {
        for col_width in [0, 50, 85] {
            // 85 = CELL_PADDING + fixed(41) + min_text(40) - 0
            assert_eq!(
                name_cell_indent(96, col_width, 10 * INDENT_PER_LEVEL),
                0,
                "col_width={col_width}: 余地が無ければインデントを付けない"
            );
        }
        // 余地があるぶんだけは効く（下限へ張り付いたままにならない）。
        assert_eq!(name_cell_indent(96, 200, 10 * INDENT_PER_LEVEL), 115);
        // 上限より浅い階層はそのまま。
        assert_eq!(name_cell_indent(96, 200, 3 * INDENT_PER_LEVEL), 48);
    }

    /// 名前列の下限幅ちょうどで、テキストへ最小幅がまるごと残る（#1911）。
    ///
    /// 下限を 1px 割ると最小幅を満たせない——**その 1px が「借りてきた `COL_MIN_WIDTH`」と
    /// 「名前セルの下限」を別物にしている**ことの検査。実測（96 DPI・列幅 40）ではここが
    /// 一致しておらず、テキスト幅が −5 になって名前ラベルも `EDIT` も出なかった。
    #[test]
    fn the_name_column_minimum_width_leaves_the_whole_minimum_text_width() {
        for dpi in [96u32, 120, 144, 192] {
            let d = dpi as i32;
            let min_w = name_col_min_width(dpi);
            let min_text = NAME_MIN_TEXT_WIDTH * d / 96;
            // `name_cell_geometry` の text.left / text.right と同じ引き算。
            let text_width = |col_width: i32| {
                col_width
                    - CELL_PADDING
                    - name_cell_fixed_width(dpi)
                    - name_cell_indent(dpi, col_width, 0)
            };
            assert_eq!(
                text_width(min_w),
                min_text,
                "dpi={dpi}: 下限幅でテキストへ最小幅が残らない"
            );
            assert!(
                text_width(min_w - 1) < min_text,
                "dpi={dpi}: 下限が 1px 緩い（もっと狭くても最小幅を満たしている）"
            );
            // 深い階層でも下限幅ならインデントは付かない（頭打ちの境界と同じ点・#1907）。
            assert_eq!(
                name_cell_indent(dpi, min_w, 10 * INDENT_PER_LEVEL * d / 96),
                0
            );
        }
        // 96 DPI の実測値を式で固定する: 4(padding) + 41(fixed) + 40(min_text)。
        assert_eq!(name_col_min_width(96), 85);
    }

    /// 列幅が下限に満たなくても、名前テキストの矩形は反転しない（#1911）。
    ///
    /// 列幅を押さえられない経路がツリーに残る（`col_width = client_width`）ので、幾何の側でも
    /// 受ける。反転した矩形は `draw_name_text` が捨てるだけで済まず、
    /// [`inline_edit::edit_rect`] 経由で `CreateWindowExW` に**負の幅**が渡る
    /// （実測: 96 DPI・列幅 40 で `EDIT` の幅が 0 になった）。
    ///
    /// [`inline_edit::edit_rect`]: super::super::inline_edit
    #[test]
    fn a_narrow_name_column_never_yields_an_inverted_text_rect() {
        const TEXT_LEFT: i32 = 41; // 96 DPI の fixed（level 0・col_x = 0）
        for col_width in 0..=120 {
            let right = name_text_right(0, col_width, TEXT_LEFT);
            assert!(
                right >= TEXT_LEFT,
                "col_width={col_width}: 矩形が反転した（right={right} < left={TEXT_LEFT}）"
            );
        }
        // 余地があるときは素の右端のまま（正規化が広い側まで食い込まない）。
        assert_eq!(name_text_right(0, 240, TEXT_LEFT), 236);
        assert_eq!(name_text_right(100, 240, TEXT_LEFT), 336);
    }

    // ---- インクリメンタルサーチの一致範囲ハイライト（#1469 M2）----

    /// [`highlight_fill_x_range`] の x0/x1 が一致範囲のバイトオフセットどおりに測定関数を
    /// 呼ぶ（純関数・擬似メジャー）。
    #[test]
    fn highlight_fill_x_range_uses_the_span_boundaries() {
        // 擬似メジャー: 1 バイト = 幅 1（ASCII 前提）。
        let measure = |s: &str| s.len() as i32;
        let (x0, x1) =
            highlight_fill_x_range("kessan.txt", 0..4, 10, 300, TextAlign::Left, measure)
                .expect("一致あり");
        assert_eq!(
            (x0, x1),
            (10, 14),
            "text_left からのオフセットが一致範囲どおり"
        );
    }

    /// 空範囲・範囲外は塗らない。
    #[test]
    fn highlight_fill_x_range_rejects_empty_or_out_of_bounds_spans() {
        let measure = |s: &str| s.len() as i32;
        assert_eq!(
            highlight_fill_x_range("name.txt", 2..2, 0, 300, TextAlign::Left, measure),
            None
        );
        assert_eq!(
            highlight_fill_x_range("name.txt", 0..100, 0, 300, TextAlign::Left, measure),
            None
        );
    }

    /// グリッドのラベル（`DT_CENTER`）は、収まる文字列なら中央寄せぶん右へずらす。
    #[test]
    fn highlight_fill_x_range_centers_a_fitting_label() {
        let measure = |s: &str| s.len() as i32;
        // 幅 100 の枠に 10 文字（幅 10）→ 左端は 45。
        assert_eq!(
            highlight_fill_x_range("kessan.txt", 0..4, 0, 100, TextAlign::Center, measure),
            Some((45, 49))
        );
    }

    /// 枠に収まらず `DT_END_ELLIPSIS` で末尾省略される文字列（フォルダー名など）は、中央寄せでも
    /// 左端から描かれる。一致範囲は省略記号より左の見えている部分で切り、見えない部分だけに
    /// 当たったら塗らない。中央寄せの補正をそのまま掛けると左端より左へずれて、別の文字を塗る
    /// （#1469 セルフレビュー）。
    #[test]
    fn highlight_fill_x_range_clips_an_end_ellipsized_label() {
        let measure = |s: &str| s.len() as i32;
        let long = "a-very-long-folder-name-kessan-2026"; // 35 文字、枠は 20
        for align in [TextAlign::Left, TextAlign::Center] {
            // 先頭の一致は左端から。
            assert_eq!(
                highlight_fill_x_range(long, 0..6, 0, 20, align, measure),
                Some((0, 6)),
                "{align:?}"
            );
            // 省略記号（幅 3）を跨ぐ一致は 20 - 3 = 17 で切る。
            assert_eq!(
                highlight_fill_x_range(long, 12..23, 0, 20, align, measure),
                Some((12, 17)),
                "{align:?}"
            );
            // 省略で見えない部分だけに当たったら塗らない。
            assert_eq!(
                highlight_fill_x_range(long, 24..30, 0, 20, align, measure),
                None,
                "{align:?}"
            );
        }
    }

    /// 行ボックスがセルより低ければ、帯はセルの縦中央に行の高さぶん置かれる（#2325）。
    #[test]
    fn highlight_band_y_centers_line_in_cell() {
        // セル 0..24（中央 12）に行高 16 → 4..20。
        assert_eq!(highlight_band_y(0, 24, 16), (4, 20));
        // セルの上端が 0 でなくても中央基準（100..124 → 104..120）。
        assert_eq!(highlight_band_y(100, 124, 16), (104, 120));
        // 行高が奇数なら、切り捨てた半分だけ上へ寄せるので余りの 1px は下側に付く（12 - 7 = 5）。
        assert_eq!(highlight_band_y(0, 24, 15), (5, 20));
    }

    /// 行ボックスがセルより高ければ、帯はセルの上下で切られてセルちょうどになる。塗りと
    /// ハイコントラストの下線は同じ帯を使うので、下線の下端もセルの下端に揃う（#2325）。
    #[test]
    fn highlight_band_y_clips_to_cell_when_line_is_taller() {
        assert_eq!(highlight_band_y(0, 24, 30), (0, 24));
        assert_eq!(highlight_band_y(100, 110, 25), (100, 110));
    }

    /// グリッドのラベル矩形は、描画に選ぶフォント（`state.font`）の 1 行の行ボックスそのもの
    /// （#2329）。`draw_grid_cell` はこれを前提に、一致範囲の帯へ矩形の上下端をそのまま使う
    /// （[`highlight_band_y`] は通さない）。落ちるのは次のどちらかで、どちらも帯が文字の
    /// 行ボックスから外れる:
    ///
    /// - 矩形の高さだけを広げた／狭めた（帯が矩形に合わせて伸び縮みし、文字の行とずれる。
    ///   揃え方によっては文字の位置も動く）、
    /// - ラベルの行高（`state.label`）を描画と別のフォントから測った。
    ///
    /// 高さが一致している限り単一行のラベルは揃え方によらず矩形いっぱいに収まるので、
    /// 書式（[`grid_label_format`]）はここでは縛らない。
    #[test]
    fn a_grid_label_rect_is_one_line_box_of_the_drawn_font() {
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let (label_h, drawn_line_h) = unsafe {
            let state = state_mut(view.get_handle()).expect("生成直後は state がある");
            let cell = Rect {
                x: 10,
                y: 20,
                width: 120,
                height: 200,
            };
            let label = grid_label_rect(state, cell);
            // 描画（`paint`）と同じく `state.font` を選んだ DC で 1 行の高さを実測する。
            let hdc = CreateCompatibleDC(None);
            let old = SelectObject(hdc, HGDIOBJ(state.font.0));
            let lh = crate::presentation::text_draw::line_height(hdc);
            SelectObject(hdc, old);
            let _ = DeleteDC(hdc);
            (label.bottom - label.top, lh)
        };
        drop(view);
        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(drawn_line_h > 0, "行高が測れていない");
        assert_eq!(
            label_h, drawn_line_h,
            "ラベル矩形の高さが描画フォントの 1 行と違う＝矩形を帯に使えない"
        );
    }

    /// [`highlight_fill_lands_under_matched_chars`] で名前セルを 1 つ描いた結果。
    struct NameCellShot {
        /// 上から下へ並ぶ 32bpp DIB の画素（`COLORREF` と同じ 0x00BBGGRR へ並べ替え済み）。
        pixels: Vec<COLORREF>,
        /// 一致範囲の x 範囲（実描画と同じ幾何。ハイライトなしで描いたときは `None`）。
        span_x: Option<(i32, i32)>,
        /// 一致範囲の帯の縦範囲（`draw_name_text` と同じ [`highlight_band_y`]。塗りはこの範囲、
        /// HC の下線はこの下端 2px）。描画と同じ関数から作るので、画素テストが守るのは「描画が
        /// この帯を使うこと」で、帯の式そのものの正しさは `highlight_band_y_*` の純関数テストが担う。
        band_y: (i32, i32),
    }

    impl NameCellShot {
        const WIDTH: i32 = 400;
        const HEIGHT: i32 = 40;

        fn at(&self, x: i32, y: i32) -> COLORREF {
            self.pixels[(y * Self::WIDTH + x) as usize]
        }
    }

    /// 地色（描かれなかった所と区別するための番兵）。
    const SHOT_GROUND: COLORREF = COLORREF(0x00FF_FFFF);
    /// 名前の文字色。
    const SHOT_TEXT: COLORREF = COLORREF(0x0000_0000);

    /// `state` のフォント・パレット・照合器のまま `draw_name_text` で `name` を描き、画素を返す。
    ///
    /// 描き先は画面 DC に依存しないメモリ DC＋32bpp の DIB セクション（画面の色深度や
    /// ロック・スリープに左右されない）。
    unsafe fn shoot_name_cell(state: &super::ViewState, name: &str, rect: RECT) -> NameCellShot {
        use windows::Win32::Graphics::Gdi::{
            BACKGROUND_MODE, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection,
            CreateSolidBrush, DIB_RGB_COLORS, FillRect, GdiFlush, SetBkMode, SetTextColor,
            TRANSPARENT,
        };
        unsafe {
            let memdc = CreateCompatibleDC(None);
            assert!(!memdc.is_invalid(), "メモリ DC を作れない");
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: NameCellShot::WIDTH,
                    // 上から下へ並ぶ DIB（走査線の向きを気にせず添字で引けるようにする）。
                    biHeight: -NameCellShot::HEIGHT,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dib = CreateDIBSection(Some(memdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("DIB を作れない");
            let old_bmp = SelectObject(memdc, dib.into());
            let old_font = SelectObject(memdc, HGDIOBJ(state.font.0));
            // 実描画（`paint`）と同じく透過背景で描く。既定の OPAQUE のままだと `DrawTextW` が
            // 文字の行ボックスへ白の背景矩形を塗り、直前に敷いた一致範囲の塗りを消してしまう。
            SetBkMode(memdc, BACKGROUND_MODE(TRANSPARENT.0));

            let ground = CreateSolidBrush(SHOT_GROUND);
            let full = RECT {
                left: 0,
                top: 0,
                right: NameCellShot::WIDTH,
                bottom: NameCellShot::HEIGHT,
            };
            let _ = FillRect(memdc, &full, ground);
            let _ = DeleteObject(ground.into());

            // 名前は幅に収まるので中間省略なし＝ `name` がそのまま描かれる文字列。
            let span_x =
                search_highlight_x_range(memdc, state, name, name, rect, TextAlign::Left, true);
            SetTextColor(memdc, SHOT_TEXT);
            draw_name_text(memdc, state, name, name, rect, false, SHOT_TEXT, true);

            let band_y = highlight_band_y(
                rect.top,
                rect.bottom,
                crate::presentation::text_draw::line_height(memdc),
            );

            let _ = GdiFlush();
            let raw = std::slice::from_raw_parts(
                bits as *const u32,
                (NameCellShot::WIDTH * NameCellShot::HEIGHT) as usize,
            );
            // DIB は 0x00RRGGBB、COLORREF は 0x00BBGGRR。
            let pixels = raw
                .iter()
                .map(|&p| COLORREF(((p & 0xFF) << 16) | (p & 0xFF00) | ((p >> 16) & 0xFF)))
                .collect();

            SelectObject(memdc, old_font);
            SelectObject(memdc, old_bmp);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(memdc);

            NameCellShot {
                pixels,
                span_x,
                band_y,
            }
        }
    }

    /// **実際の描画経路**で、一致範囲の背面が `search_match_fill` 色、範囲外の余白が地色に
    /// なること（ハイコントラストでは塗らずに文字色の下線）。純関数
    /// （[`highlight_fill_x_range`]）のテストだけでは `draw_name_text` が実際にそれを呼んで
    /// いることまでは守れないため、ここは `ItemListView::new` で作った実ビューの状態を使って
    /// `draw_name_text` を直接呼ぶ。
    ///
    /// パレットは OS の設定から切り離して固定する。`Theme::new` は実機のハイコントラスト状態を
    /// 読むため、OS でコントラストテーマを有効にしたまま走らせると下線の経路へ倒れ、塗りを
    /// 期待する検証が帯の下端に引かれた文字色の下線を拾って落ちていた。
    ///
    /// 文字のインク（ClearType の縁を含む）は、同じセルを**ハイライトなしで描いた画素**が
    /// 地色でない所として除外する。固定の 1 画素で見るとフォント・DPI 次第で字形に当たる。
    /// 前提は「白地で被覆 0 に丸まる画素は、塗り色の上でも被覆 0」（ClearType のガンマ補正で
    /// 極小の被覆の丸め方が地色によって変わる画素があれば、その画素は検査から漏れる）。
    #[test]
    fn highlight_fill_lands_under_matched_chars() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        const FILL: COLORREF = COLORREF(0x007A_E2FF);

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let orig_name = "kessan.txt";
        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        assert_eq!(
            matcher.match_span(orig_name),
            Some(0..4),
            "前提: 一致範囲は先頭 4 バイト"
        );

        let rect = RECT {
            left: 10,
            top: 0,
            right: 300,
            bottom: 24,
        };

        let (plain, filled, underlined) = unsafe {
            let state = state_mut(view.get_handle()).expect("生成直後は state がある");
            state.palette.search_match_fill = FILL;

            state.search_highlight = None;
            state.palette.high_contrast = false;
            let plain = shoot_name_cell(state, orig_name, rect);

            state.search_highlight = Some(matcher);
            let filled = shoot_name_cell(state, orig_name, rect);

            state.palette.high_contrast = true;
            let underlined = shoot_name_cell(state, orig_name, rect);

            (plain, filled, underlined)
        };
        drop(view);
        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(plain.span_x, None, "前提: ハイライトなしでは範囲が出ない");
        let (x0, x1) = filled.span_x.expect("一致があるので範囲が出る");
        assert_eq!(
            underlined.span_x,
            Some((x0, x1)),
            "前提: 幾何は配色に依らない"
        );
        let (y_top, y_bottom) = filled.band_y;
        assert!(
            x0 < x1 && y_top + 2 < y_bottom && x1 < rect.right,
            "前提: 帯が潰れていない x0={x0} x1={x1} y={y_top}..{y_bottom}"
        );
        // インクの無い（ハイライトなしで地色のまま残る）画素だけを見る。
        let ink_free = |x: i32, y: i32| plain.at(x, y) == SHOT_GROUND;

        // 塗り: 一致範囲の帯の中はインク以外すべて塗り色、範囲の右（名前の残りと後ろの余白）は
        // インク以外すべて地色。
        let mut inside = 0;
        let mut outside = 0;
        for y in y_top..y_bottom {
            for x in x0..x1 {
                if ink_free(x, y) {
                    inside += 1;
                    assert_eq!(
                        filled.at(x, y),
                        FILL,
                        "一致範囲の背面が search_match_fill 色でない (x={x}, y={y})"
                    );
                }
            }
            for x in x1..rect.right {
                if ink_free(x, y) {
                    outside += 1;
                    assert_eq!(
                        filled.at(x, y),
                        SHOT_GROUND,
                        "一致範囲の外が地色でない (x={x}, y={y})"
                    );
                }
            }
        }
        assert!(
            inside > 0 && outside > 0,
            "検証した画素が無い（inside={inside}, outside={outside}）"
        );

        // ハイコントラスト: 塗らず、帯の下端 2px に一致範囲の幅だけ文字色の下線を引く。
        for y in y_top..y_bottom {
            let on_underline = y >= y_bottom - 2;
            for x in x0..x1 {
                if on_underline {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_TEXT,
                        "ハイコントラストの下線が一致範囲の下に無い (x={x}, y={y})"
                    );
                } else if ink_free(x, y) {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_GROUND,
                        "ハイコントラストで一致範囲を塗っている (x={x}, y={y})"
                    );
                }
            }
            for x in x1..rect.right {
                if ink_free(x, y) {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_GROUND,
                        "ハイコントラストで一致範囲の外に描いている (x={x}, y={y})"
                    );
                }
            }
        }
    }

    /// マークサーチ中（#2293 M2、`search_highlight_marked_only`）は未チェック行の一致箇所を
    /// 測定より前に弾き、チェック済み行は塗る。フラグが偽なら未チェックでも塗る（M1 の挙動）。
    #[test]
    fn highlight_skips_unmarked_rows_in_marked_only() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, SelectObject};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let orig_name = "kessan.txt";
        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        let rect = RECT {
            left: 10,
            top: 0,
            right: 300,
            bottom: 24,
        };

        let result = unsafe {
            let state = state_mut(view.get_handle()).expect("生成直後は state がある");
            state.search_highlight = Some(matcher);

            let screen = GetDC(None);
            let old_font = SelectObject(screen, HGDIOBJ(state.font.0));

            // フラグ偽: 未チェックでも塗る（M1 のまま）。
            state.search_highlight_marked_only = false;
            let unmarked_off = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                false,
            );

            // フラグ真・未チェック: 測定より前に None。
            state.search_highlight_marked_only = true;
            let unmarked_on = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                false,
            );

            // フラグ真・チェック済み: 塗る。
            let marked_on = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                true,
            );

            SelectObject(screen, old_font);
            ReleaseDC(None, screen);

            (unmarked_off, unmarked_on, marked_on)
        };
        unsafe {
            let _ = DestroyWindow(host);
        }

        let (unmarked_off, unmarked_on, marked_on) = result;
        assert!(
            unmarked_off.is_some(),
            "フラグ偽なら未チェック行も塗る（M1 の挙動）"
        );
        assert!(
            unmarked_on.is_none(),
            "マークサーチ中は未チェック行を塗ってはいけない"
        );
        assert!(
            marked_on.is_some(),
            "マークサーチ中でもチェック済み行は塗る"
        );
    }

    /// 同じ照合器のまま `marked_only` だけ変えても状態が更新される（no-op で握り潰されない）。
    #[test]
    fn set_search_highlight_updates_on_flag_change_only() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        view.set_search_highlight(Some(matcher.clone()), false);
        unsafe {
            let state = state_mut(view.get_handle()).expect("生成直後は state がある");
            assert!(!state.search_highlight_marked_only, "前提: フラグは偽");
        }

        // 同じ照合器のまま marked_only だけ真へ変える。
        view.set_search_highlight(Some(matcher.clone()), true);
        unsafe {
            let state = state_mut(view.get_handle()).expect("state がある");
            assert!(
                state.search_highlight_marked_only,
                "同じ照合器でも marked_only の変化は反映されるべき"
            );
            assert!(
                Arc::ptr_eq(
                    state.search_highlight.as_ref().expect("照合器は付いたまま"),
                    &matcher
                ),
                "照合器は変えていないので同じものが残るはず"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
