//! ファイル項目 hover のインフォチップ（#896）。
//!
//! Explorer の infotip 相当。一覧の行にマウスを止めると、名前（省略なしの全文）と
//! 種類 / サイズ / 更新日時をポップアップで示す。画像・動画のファイルなら、その上にサムネイルを
//! 添える（#1435）。サムネイルは非同期に作るので、届くまではテキストだけで出し、届いたら同じ
//! 位置で出し直す。
//!
//! 既存の [`Tooltip`](super::tooltip::Tooltip) は `TOOLTIPS_CLASS` に「矩形ごとツールを事前登録」
//! する形で、ツール数が固定のツールバー向け。数万件を仮想スクロールする一覧には使えないため、
//! ここは自前描画のポップアップウィンドウ（[`super::toast_notification`] と同型）にしている。
//! 自前描画にすることで [`ColorTokens`] 由来の配色がそのまま効き、ダークモードに確実に追随する。
//!
//! マウスは奪わない（`WM_NCHITTEST` で `HTTRANSPARENT` を返す）。チップがカーソル下に出て
//! 一覧が `WM_MOUSELEAVE` を受け、チップが消えてまた出る……というちらつきループを避けるため。

use std::rc::Rc;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, CreateSolidBrush, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, DeleteObject, EndPaint, FillRect, FrameRect, GetDC,
    GetMonitorInfoW, HDC, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CS_SAVEBITS, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HTTRANSPARENT, HWND_TOPMOST, IsWindow,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WM_DESTROY, WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::application::item_model::ItemRoles;
use crate::application::preview::{PreviewCategory, classify_ext};
use crate::application::roles_updater::ThumbBitmap;
use crate::presentation::theme::{ColorTokens, TextStyle, typography};

// ---- レイアウト定数（96 DPI 基準の論理ピクセル値）----
/// 内容の左右パディング。
const PAD_X: i32 = 10;
/// 内容の上下パディング。
const PAD_Y: i32 = 8;
/// 詳細行どうしの行間。
const LINE_GAP: i32 = 2;
/// 名前行と詳細行の間隔。
const NAME_GAP: i32 = 4;
/// 内容（パディングを除く）の最大幅。これを超える名前は折り返す。
const MAX_CONTENT_WIDTH: i32 = 420;
/// カーソルからチップ左上へのオフセット。カーソル本体に重ならない位置へ置く。
const CURSOR_OFFSET_X: i32 = 16;
const CURSOR_OFFSET_Y: i32 = 22;
/// 画面下端で上へ反転させたときの、カーソルとの間隔。
const FLIP_GAP: i32 = 8;
/// サムネイル（#1435）を収める正方枠の一辺。生成の要求サイズもこれを DPI 換算した値。
/// グリッドの最大段（192）より大きくし、グリッド表示でもチップが「より大きく見る」面になるように
/// している。
pub const TIP_THUMB_PX: i32 = 256;
/// サムネイルと名前行の間隔。
const IMAGE_GAP: i32 = 8;
/// チップのサムネイルを覚えておく件数。往復して見比べる程度の数で足りる。
const TIP_THUMB_CACHE_CAPACITY: usize = 16;

/// サムネイルを添える動画の拡張子（小文字・ドットなし）。画像は [`classify_ext`] の分類に従う。
/// `ts` は TypeScript と衝突するので入れない。
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "avi", "wmv", "asf", "mkv", "webm", "mpg", "mpeg", "m2ts", "mts", "3gp",
    "3g2", "flv",
];

static TIP_CLASS_ONCE: Once = Once::new();
const TIP_CLASS: windows::core::PCWSTR = w!("NextFilerInfoTip");

// ============================================================
// 公開 API
// ============================================================

/// インフォチップの配色（`COLORREF` = 0x00BBGGRR）。
#[derive(Clone, Copy)]
pub struct TipPalette {
    /// 本体背景。
    pub bg: COLORREF,
    /// 外周 1px の枠線。
    pub border: COLORREF,
    /// 名前・値のテキスト。
    pub text: COLORREF,
    /// 「種類」等のラベルのテキスト（一段淡い）。
    pub label: COLORREF,
}

impl TipPalette {
    /// カラートークンからチップ配色を導出する。ダーク/ライトの差はトークン側が持つ。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bg: tokens.solid_background_base,
            border: tokens.control_stroke_default,
            text: tokens.text_primary,
            label: tokens.text_secondary,
        }
    }
}

/// チップに添えるサムネイル（#1435）。キャッシュ（[`TipThumbCache`]）とチップの描画状態が共有し、
/// 最後に手放した側の drop で `HBITMAP` が解放される。キャッシュから外れた直後でも、表示中の
/// チップが描き直すハンドルは生きている。
pub type TipImage = Rc<Box<dyn ThumbBitmap>>;

/// この名前の項目にサムネイルを添えるか（#1435）。画像（[`PreviewCategory::Image`]）と動画の
/// 拡張子だけが対象で、フォルダーは対象外。判定は拡張子だけで中身は見ない。
pub fn wants_thumbnail(name: &str, is_dir: bool) -> bool {
    if is_dir {
        return false;
    }
    let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    classify_ext(Some(ext)) == PreviewCategory::Image
        || VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

/// 画素寸法 `(sw, sh)` の画像を一辺 `max` の正方枠へアスペクト比を保って収めた寸法。
/// **拡大はしない**——小さなアイコン画像やドット絵を枠いっぱいに引き伸ばすと、ぼやけて元の
/// 見た目が分からなくなる。各辺は 1 以上。
pub fn fit_image(sw: i32, sh: i32, max: i32) -> (i32, i32) {
    if sw <= 0 || sh <= 0 || max <= 0 {
        return (0, 0);
    }
    let scale = f64::min(
        1.0,
        f64::min(max as f64 / sw as f64, max as f64 / sh as f64),
    );
    (
        ((sw as f64 * scale).round() as i32).max(1),
        ((sh as f64 * scale).round() as i32).max(1),
    )
}

/// チップを出すときのサムネイルの扱い（#1435）。`wants` は [`wants_thumbnail`] の結果、`cached`
/// は [`TipThumbCache::get`] の結果。戻り値は（添える画像, 生成を頼むか）。
///
/// 手元に絵があれば最初から添え、「作れなかった」記録なら頼み直さない。未記録なら絵なしで出し、
/// 生成を頼む。
pub fn plan_tip_image(wants: bool, cached: Option<Option<TipImage>>) -> (Option<TipImage>, bool) {
    match (wants, cached) {
        (false, _) => (None, false),
        (true, Some(cached)) => (cached, false),
        (true, None) => (None, true),
    }
}

/// ビューが最後に生成を頼んだ項目（#1435）。届いた結果がこれと合うときだけ受け取る。
///
/// 親のジョブ ID の照合だけでは足りない。ナビゲーションではタブの `view_id` が変わらず、
/// 安定 ID も新しい一覧で振り直されるので、移動前に頼んだ結果が移動先の同じ安定 ID の別の項目へ
/// 付いてしまう。差分（内容の更新・改名）の前に頼んだ結果も古い絵になり、DPI 変更の前に頼んだ結果は
/// 小さすぎる。一覧の差し替え・DPI 変更・差分で
/// [`forget`](Self::forget) し、受け取りは [`accept`](Self::accept) で 1 回だけ通す。
#[derive(Default, Debug, PartialEq, Eq)]
pub struct TipThumbRequest(Option<usize>);

impl TipThumbRequest {
    /// `source_id` の生成を頼んだ。前に頼んでいたものは受け取らなくなる。
    pub fn ask(&mut self, source_id: usize) {
        self.0 = Some(source_id);
    }

    /// 頼んだ記録を捨てる（一覧の差し替え）。
    pub fn forget(&mut self) {
        self.0 = None;
    }

    /// `source_id` を頼んでいたら捨てる（その項目の差分）。
    pub fn forget_if(&mut self, source_id: usize) {
        if self.0 == Some(source_id) {
            self.0 = None;
        }
    }

    /// 届いた結果を受け取るか。頼んでいた項目なら `true` を返して記録を消す。
    pub fn accept(&mut self, source_id: usize) -> bool {
        if self.0 == Some(source_id) {
            self.0 = None;
            true
        } else {
            false
        }
    }
}

/// チップのサムネイルのキャッシュ（安定 ID キー・LRU, #1435）。値の `None` は「作れなかった」の
/// 記録で、同じ項目に止まるたびに生成を頼み直さないために持つ。
///
/// グリッドの [`ThumbnailCache`](crate::presentation::itemviews::thumbnail_cache::ThumbnailCache)
/// とは別に持つ。要求サイズが違い（こちらは [`TIP_THUMB_PX`] 固定）、混ぜるとグリッドに大きすぎる
/// 画像が、チップに小さすぎる画像が出る。
pub struct TipThumbCache {
    capacity: usize,
    /// 使用順（先頭＝最古 / 末尾＝最新）。容量は十数件なので線形探索で足りる。
    entries: Vec<(usize, Option<TipImage>)>,
}

impl TipThumbCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::new(),
        }
    }

    /// `source_id` の記録を引き、最新として扱う。未記録なら `None`、作れなかった記録なら
    /// `Some(None)`。
    pub fn get(&mut self, source_id: usize) -> Option<Option<TipImage>> {
        let pos = self.entries.iter().position(|(k, _)| *k == source_id)?;
        let entry = self.entries.remove(pos);
        let value = entry.1.clone();
        self.entries.push(entry);
        Some(value)
    }

    /// `source_id` の結果を記録する。`None` は作れなかった記録。容量を超えたら最古から外す。
    pub fn insert(&mut self, source_id: usize, thumb: Option<Box<dyn ThumbBitmap>>) {
        self.remove(source_id);
        self.entries.push((source_id, thumb.map(Rc::new)));
        while self.entries.len() > self.capacity {
            self.entries.remove(0);
        }
    }

    pub fn remove(&mut self, source_id: usize) {
        self.entries.retain(|(k, _)| *k != source_id);
    }

    /// 全件破棄する。一覧の差し替え（安定 ID が別物になる）と DPI 変更（要求サイズが変わる）で呼ぶ。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for TipThumbCache {
    fn default() -> Self {
        Self::new(TIP_THUMB_CACHE_CAPACITY)
    }
}

/// チップに表示する内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoTipContent {
    /// 先頭に太字で出す名前。一覧で省略（…）されていても、ここは常に全文（幅上限で
    /// 折り返すだけで、行数は切らない）。
    pub name: String,
    /// 2 行目以降の「ラベル」「値」。空になることはない（[`build_content`] が `None` を返す）。
    pub details: Vec<(String, String)>,
}

/// 表示ロールからチップ内容を組み立てる。出す情報が名前しかない項目は `None`。
///
/// - 種類・更新日時は空（`..` の親ディレクトリ行など）ならその行を出さない。
/// - サイズはディレクトリでは出さない（値が `<DIR>` のプレースホルダーで情報量が無いため）。
/// - 詳細行が 1 本も無ければチップ自体を出さない。名前だけのチップは、一覧に見えている
///   情報の反復にしかならない。
pub fn build_content(roles: &ItemRoles) -> Option<InfoTipContent> {
    let mut details = Vec::new();
    if !roles.type_text.is_empty() {
        details.push((crate::fl!("preview-details-type"), roles.type_text.clone()));
    }
    if !roles.is_dir && !roles.size_text.trim().is_empty() {
        details.push((
            crate::fl!("preview-details-size"),
            roles.size_text.trim().to_string(),
        ));
    }
    if !roles.modified_text.is_empty() {
        details.push((
            crate::fl!("preview-details-modified"),
            roles.modified_text.clone(),
        ));
    }
    // 付いているタグ（#1317）。タグのバッジは `label_key` を持てない——名前は利用者が付けるので
    // 静的なメッセージ ID では表せない——ため、下のループでは文字にならない。色の丸だけで
    // 終わらせないよう、ここで名前を出す。列を出していなくてもホバーで読める。
    if !roles.tags_text.is_empty() {
        details.push((
            crate::infrastructure::i18n::tr("label-col-tags"),
            roles.tags_text.clone(),
        ));
    }
    // 状態オーバーレイ（#479）の意味。色の丸だけでは何を表すか伝わらないので、名前を出せる
    // バッジはここで文字にする。ラベルを持たないバッジ（タグ・フォルダー比較マーク等）は飛ばす。
    for overlay in &roles.overlays {
        if let Some(key) = overlay.label_key {
            details.push((
                crate::fl!("overlay-tip-label"),
                crate::infrastructure::i18n::tr(key),
            ));
        }
    }
    if details.is_empty() {
        return None;
    }
    Some(InfoTipContent {
        // チップは折り返して名前を全部見せる面なので、一覧で切れた尻尾がここで初めて読める。
        // 一覧と同じ綴りで出す（#1987）。
        name: crate::domain::suspicious_name::display_safe(&roles.name).into_owned(),
        details,
    })
}

/// インフォチップのポップアップ。ビュー 1 つにつき 1 個保持し、表示のたびに使い回す。
///
/// ウィンドウは初回 [`show`](Self::show) まで作らない。ツリーペインのようにチップを使わない
/// ビューでは、ウィンドウを 1 つも作らずに済む。
#[derive(Default)]
pub struct InfoTip {
    /// ポップアップの HWND。未生成なら `None`。
    hwnd: Option<HWND>,
}

impl InfoTip {
    /// `owner` を所有者としてチップを `anchor`（スクリーン座標。通常はカーソル位置）の近くへ出す。
    /// `image` があれば名前の上に添える（#1435）。
    ///
    /// 画面（`anchor` のあるモニター）の作業領域からはみ出す場合は内側へ寄せ、下端で入らない
    /// ときはカーソルの上へ反転させる。
    pub fn show(
        &mut self,
        owner: HWND,
        content: &InfoTipContent,
        image: Option<TipImage>,
        palette: TipPalette,
        dpi: u32,
        anchor: POINT,
    ) {
        let hwnd = match self.ensure_window(owner) {
            Some(hwnd) => hwnd,
            None => return,
        };

        let name_font = typography::create_font(TextStyle::BodyStrong, dpi, None, None);
        let detail_font = typography::create_font(TextStyle::Caption, dpi, None, None);
        // 寸法が取れない画像は無いものとして組む（枠だけ空いたチップにしない）。
        let image = image.and_then(|img| {
            crate::presentation::paint::bitmap_size(img.hbitmap()).map(|size| (img, size))
        });
        let layout = measure(
            content,
            image.as_ref().map(|(_, size)| *size),
            name_font,
            detail_font,
            dpi,
        );

        // 旧状態のフォントを解放してから差し替える。
        let state = Box::new(TipWindowState {
            content: content.clone(),
            image: image.map(|(img, _)| img),
            layout,
            palette,
            name_font,
            detail_font,
        });
        let (width, height) = (state.layout.width, state.layout.height);
        unsafe {
            let old = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize)
                as *mut TipWindowState;
            if !old.is_null() {
                drop(Box::from_raw(old));
            }
        }

        let (x, y) = place(anchor, width, height, work_area(anchor), dpi);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            // 表示直後に同期描画する。ここを溜めると、内容の無いポップアップが一瞬見える。
            let _ = UpdateWindow(hwnd);
        }
    }

    /// 表示中なら隠す。ウィンドウは次回のために残す。
    pub fn hide(&mut self) {
        if let Some(hwnd) = self.hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    /// ポップアップを生成（初回のみ）してハンドルを返す。生成に失敗したら `None`。
    fn ensure_window(&mut self, owner: HWND) -> Option<HWND> {
        if let Some(hwnd) = self.hwnd
            && unsafe { IsWindow(Some(hwnd)) }.as_bool()
        {
            return Some(hwnd);
        }
        ensure_class_registered();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                TIP_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                None,
                None,
            )
        }
        .ok()?;
        apply_rounded_corners(hwnd);
        self.hwnd = Some(hwnd);
        Some(hwnd)
    }
}

impl Drop for InfoTip {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

// ============================================================
// 内部実装
// ============================================================

/// ポップアップが `GWLP_USERDATA` に持つ描画状態。
struct TipWindowState {
    content: InfoTipContent,
    /// 添えるサムネイル（#1435）。描き直しのたびに使うので、表示中はここが参照を持ち続ける。
    image: Option<TipImage>,
    layout: TipLayout,
    palette: TipPalette,
    /// 名前行のフォント（この状態が所有・破棄する）。
    name_font: HFONT,
    /// 詳細行のフォント（この状態が所有・破棄する）。
    detail_font: HFONT,
}

impl Drop for TipWindowState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.name_font.into());
            let _ = DeleteObject(self.detail_font.into());
        }
    }
}

/// 測定済みのレイアウト（device px・クライアント左上原点）。
struct TipLayout {
    /// ウィンドウ全体の幅・高さ。
    width: i32,
    height: i32,
    /// サムネイルを描く矩形（#1435）。画像が無ければ `None`。
    image: Option<RECT>,
    /// 名前行の矩形。
    name: RECT,
    /// 詳細行の（ラベル矩形, 値矩形）。
    details: Vec<(RECT, RECT)>,
}

fn scale(dpi: u32, px: i32) -> i32 {
    px * dpi as i32 / 96
}

/// 内容を測定してレイアウトを決める。呼び出し側がフォントの所有権を持つ。`image` は添える
/// サムネイルの画素寸法（#1435）。
fn measure(
    content: &InfoTipContent,
    image: Option<(i32, i32)>,
    name_font: HFONT,
    detail_font: HFONT,
    dpi: u32,
) -> TipLayout {
    let pad_x = scale(dpi, PAD_X);
    let pad_y = scale(dpi, PAD_Y);
    let line_gap = scale(dpi, LINE_GAP);
    let name_gap = scale(dpi, NAME_GAP);
    let max_w = scale(dpi, MAX_CONTENT_WIDTH);

    unsafe {
        let hdc = GetDC(None);

        let old = SelectObject(hdc, name_font.into());
        // 幅は 1 行として測り（折り返し時は上限幅に張り付く）、高さは折り返し後の実測を
        // そのまま使う。行数は切らない — 名前を省略なしで見せることがこのチップの目的
        // （#896 受け入れ条件）で、上限を設けると幅広文字が続く名前で再び省略されてしまう。
        // ファイル名長は有限（NTFS で 255 文字）なので、折り返しても高さは知れている。
        let (name_w, _) = measure_text(hdc, &content.name, max_w, false);
        let (_, name_h) = measure_text(hdc, &content.name, max_w, true);

        SelectObject(hdc, detail_font.into());
        // ラベル幅・値幅を個別に測る（ラベルは淡色、値は通常色で 2 回に分けて描くため）。
        let measured: Vec<(i32, i32, i32)> = content
            .details
            .iter()
            .map(|(label, value)| {
                let (label_w, label_h) = measure_text(hdc, &label_text(label), max_w, false);
                let (value_w, value_h) = measure_text(hdc, value, max_w, false);
                (label_w, value_w, label_h.max(value_h))
            })
            .collect();

        SelectObject(hdc, old);
        ReleaseDC(None, hdc);

        let image_size = image.map(|(w, h)| fit_image(w, h, scale(dpi, TIP_THUMB_PX)));
        let content_w = measured
            .iter()
            .map(|(lw, vw, _)| lw + vw)
            .chain(std::iter::once(name_w))
            .chain(image_size.map(|(w, _)| w))
            .max()
            .unwrap_or(0)
            .min(max_w);

        let mut y = pad_y;
        // サムネイルは内容幅の中で水平中央に置く。名前のほうが広ければ名前の幅に合わせて中央。
        let image = image_size.map(|(w, h)| {
            let left = pad_x + (content_w - w) / 2;
            let rect = RECT {
                left,
                top: y,
                right: left + w,
                bottom: y + h,
            };
            y += h + scale(dpi, IMAGE_GAP);
            rect
        });
        let name = RECT {
            left: pad_x,
            top: y,
            right: pad_x + content_w,
            bottom: y + name_h,
        };
        y += name_h + name_gap;

        let mut details = Vec::with_capacity(measured.len());
        for (i, (label_w, value_w, line_h)) in measured.iter().enumerate() {
            if i > 0 {
                y += line_gap;
            }
            let label_w = split_label_width(*label_w, *value_w, content_w);
            let label_rect = RECT {
                left: pad_x,
                top: y,
                right: pad_x + label_w,
                bottom: y + line_h,
            };
            let value_rect = RECT {
                left: pad_x + label_w,
                top: y,
                right: pad_x + content_w,
                bottom: y + line_h,
            };
            details.push((label_rect, value_rect));
            y += line_h;
        }

        TipLayout {
            width: content_w + pad_x * 2,
            height: y + pad_y,
            image,
            name,
            details,
        }
    }
}

/// 現在 `hdc` に選択されているフォントで `text` を測る。`wrap` なら `max_w` で折り返す。
///
/// 戻り値は (幅, 高さ)。空文字列は (0, 0)。
unsafe fn measure_text(hdc: HDC, text: &str, max_w: i32, wrap: bool) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: max_w,
        bottom: 0,
    };
    let format = if wrap {
        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX
    } else {
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX
    };
    unsafe {
        crate::presentation::text_draw::draw_text(hdc, text, &mut rc, format);
    }
    ((rc.right - rc.left).min(max_w), rc.bottom - rc.top)
}

/// ラベルに区切りを付けた表示文字列（`種類` → `種類: `）。
fn label_text(label: &str) -> String {
    format!("{label}: ")
}

/// 詳細 1 行のうちラベルが取る幅を決める。
///
/// ラベルと値が内容幅に収まるならラベルは実測どおり（値は残り全部）。収まらないのは
/// 内容幅が [`MAX_CONTENT_WIDTH`] で切られた行だけで、そのときはラベルが行を占め切って値が
/// 消えないよう、値へ内容幅の 1/3 を残す。
fn split_label_width(label_w: i32, value_w: i32, content_w: i32) -> i32 {
    if label_w + value_w <= content_w {
        label_w
    } else {
        label_w.min(content_w - content_w / 3)
    }
}

/// `anchor` のあるモニターの作業領域（スクリーン座標）。取得に失敗したら仮想画面全体扱いで
/// クランプが効かない広い矩形を返す。
fn work_area(anchor: POINT) -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: i32::MIN / 2,
                top: i32::MIN / 2,
                right: i32::MAX / 2,
                bottom: i32::MAX / 2,
            }
        }
    }
}

/// チップ左上のスクリーン座標を決める。カーソルの右下へ置き、作業領域からはみ出すぶんを
/// 内側へ寄せる。下端で入らないときはカーソルの上へ反転させる。
fn place(anchor: POINT, width: i32, height: i32, work: RECT, dpi: u32) -> (i32, i32) {
    let mut x = anchor.x + scale(dpi, CURSOR_OFFSET_X);
    let mut y = anchor.y + scale(dpi, CURSOR_OFFSET_Y);

    if x + width > work.right {
        x = work.right - width;
    }
    if x < work.left {
        x = work.left;
    }
    if y + height > work.bottom {
        // 下に入らないならカーソルの上へ。
        y = anchor.y - scale(dpi, FLIP_GAP) - height;
    }
    if y < work.top {
        y = work.top;
    }
    (x, y)
}

/// Windows 11 の角丸を要求する。それ以前の OS では属性が未知で失敗するだけ（直角のまま）。
fn apply_rounded_corners(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
    };
    let pref = DWMWCP_ROUNDSMALL;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

fn ensure_class_registered() {
    TIP_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // ドロップシャドウと背景退避はネイティブツールチップと同じ（点いたり消えたりする
            // ポップアップで背後を描き直させない）。
            style: CS_DROPSHADOW | CS_SAVEBITS,
            lpfnWndProc: Some(tip_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: TIP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn tip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // カーソルはこのチップを素通りして背後の一覧へ届く（同一 UI スレッド）。
            // `WS_EX_TRANSPARENT` は本来 sibling 間の描画順を決める style で、トップレベルの
            // ポップアップを hit-test から外すことは保証されない。ここで明示的に
            // `HTTRANSPARENT` を返さないと、カーソルがチップへ入った時点でチップがマウス
            // ターゲットになり、一覧が `WM_MOUSELEAVE` を受けてチップを畳む→行が再び hover
            // され 500ms 後に再表示、という消滅/再表示ループになる（チップ上のクリックも
            // 一覧へ届かなくなる）。
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TipWindowState;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !state_ptr.is_null() {
                    paint_tip(hwnd, hdc, &*state_ptr);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TipWindowState;
                if !state_ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn paint_tip(hwnd: HWND, hdc: HDC, state: &TipWindowState) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);

        let bg = CreateSolidBrush(state.palette.bg);
        FillRect(hdc, &client, bg);
        let _ = DeleteObject(bg.into());
        let border = CreateSolidBrush(state.palette.border);
        FrameRect(hdc, &client, border);
        let _ = DeleteObject(border.into());

        if let (Some(img), Some(rect)) = (state.image.as_ref(), state.layout.image) {
            crate::presentation::paint::blit_bitmap(hdc, img.hbitmap(), rect);
        }

        SetBkMode(hdc, BACKGROUND_MODE(TRANSPARENT.0));

        let old = SelectObject(hdc, state.name_font.into());
        SetTextColor(hdc, state.palette.text);
        // 名前は省略しない（`DT_END_ELLIPSIS` を付けない）。矩形は折り返し後の実測高で、
        // 全行が収まる。
        draw_text(
            hdc,
            &state.content.name,
            state.layout.name,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );

        SelectObject(hdc, state.detail_font.into());
        for ((label, value), (label_rect, value_rect)) in
            state.content.details.iter().zip(&state.layout.details)
        {
            SetTextColor(hdc, state.palette.label);
            draw_text(
                hdc,
                &label_text(label),
                *label_rect,
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SetTextColor(hdc, state.palette.text);
            draw_text(
                hdc,
                value,
                *value_rect,
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        SelectObject(hdc, old);
    }
}

fn draw_text(
    hdc: HDC,
    text: &str,
    rect: RECT,
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut rc = rect;
    unsafe {
        crate::presentation::text_draw::draw_text(hdc, text, &mut rc, format);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(name: &str, size: &str, type_text: &str, modified: &str, is_dir: bool) -> ItemRoles {
        ItemRoles {
            name: name.to_string(),
            size_text: size.to_string(),
            type_text: type_text.to_string(),
            modified_text: modified.to_string(),
            is_dir,
            ..Default::default()
        }
    }

    /// 状態バッジ（#479）の意味がチップへ文字で出ること。色の丸だけでは何を表すか伝わらず、
    /// 色を区別しづらい利用者には手掛かりが残らない（ホバーは合成入力が自前描画のビューへ
    /// 届かないため実機で自動検証できない。ここが唯一の門になる）。
    #[test]
    fn overlay_badges_add_their_meaning_as_a_row() {
        use crate::application::item_model::{OverlayCorner, OverlayKind, RowOverlay};

        let mut r = roles("a.txt", "3", "TXT ファイル", "2026/07/26 10:00", false);
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::BottomRight,
            label_key: Some(crate::domain::overlay_state::OverlayState::Modified.label_key()),
        });
        // ラベルを持たないバッジ（フォルダー比較マーク #861 等）は行を増やさない。
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::TopLeft,
            label_key: None,
        });

        let content = build_content(&r).expect("チップを出す");
        assert_eq!(
            content.details.len(),
            4,
            "状態の行がちょうど 1 本増えること: {:?}",
            content.details
        );
    }

    /// 付いているタグ（#1317）がチップへ文字で出ること。
    ///
    /// タグのバッジは `label_key` を持てない（名前は利用者が付けるので静的なメッセージ ID では
    /// 表せない）ため、上のバッジ経路では 1 行も増えない。ここが無いと、タグの丸は色以外の
    /// 手掛かりを持たないまま残る。
    #[test]
    fn assigned_tags_add_a_row_even_though_their_badges_have_no_label_key() {
        use crate::application::item_model::{OverlayCorner, OverlayKind, RowOverlay};

        let mut r = roles("a.txt", "3", "TXT ファイル", "2026/07/26 10:00", false);
        r.tags_text = "作業中, あとで読む".to_string();
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::TopRight,
            label_key: None,
        });

        let content = build_content(&r).expect("チップを出す");
        assert_eq!(
            content.details.len(),
            4,
            "タグの行がちょうど 1 本増えること: {:?}",
            content.details
        );
        assert!(
            content
                .details
                .iter()
                .any(|(_, v)| v == "作業中, あとで読む"),
            "{:?}",
            content.details
        );
    }

    /// タグが付いていなければ行は増えない。
    #[test]
    fn no_tags_means_no_tag_row() {
        let content = build_content(&roles("a.txt", "3", "TXT", "2026/07/26 10:00", false))
            .expect("チップを出す");
        assert_eq!(content.details.len(), 3);
    }

    #[test]
    fn file_shows_type_size_and_modified() {
        let content = build_content(&roles(
            "report.txt",
            "1,234",
            "テキスト ドキュメント",
            "2026/07/26 10:00",
            false,
        ))
        .expect("ファイルはチップを出す");
        assert_eq!(content.name, "report.txt");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            values,
            vec!["テキスト ドキュメント", "1,234", "2026/07/26 10:00"]
        );
    }

    /// #1987: チップの名前も一覧と同じ綴りで出す。
    ///
    /// チップは名前を**折り返して全部見せる**唯一の面で、列幅で切れた尻尾がここで初めて
    /// 読める。ここだけ素の名前を出すと、「一覧では開いているのにチップでは反転している」
    /// という一番紛らわしい形になる。
    #[test]
    fn the_tip_opens_bidi_controls_in_the_name() {
        let content = build_content(&roles(
            "photo\u{202E}gnp.exe",
            "1,234",
            "アプリケーション",
            "2026/07/26 10:00",
            false,
        ))
        .expect("ファイルはチップを出す");
        assert_eq!(content.name, "photo<U+202E>gnp.exe");
    }

    #[test]
    fn directory_omits_size_row() {
        let content = build_content(&roles(
            "Documents",
            " <DIR>",
            "ファイルフォルダー",
            "2026/07/26 10:00",
            true,
        ))
        .expect("フォルダーもチップを出す");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, vec!["ファイルフォルダー", "2026/07/26 10:00"]);
    }

    #[test]
    fn parent_dir_row_has_no_tip() {
        // `..` は種類・更新日時が空。名前だけのチップは出さない。
        assert!(build_content(&roles("..", "", "", "", true)).is_none());
    }

    #[test]
    fn empty_size_text_is_skipped() {
        let content = build_content(&roles("a.bin", "   ", "BIN ファイル", "", false))
            .expect("種類だけでもチップを出す");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, vec!["BIN ファイル"]);
    }

    #[test]
    fn label_keeps_measured_width_when_line_fits() {
        // 収まる行はラベルを削らない。内容幅の半分を超えるラベルでも実測どおり。
        assert_eq!(split_label_width(70, 30, 200), 70);
        assert_eq!(split_label_width(52, 8, 60), 52);
    }

    #[test]
    fn label_yields_a_third_to_the_value_when_line_overflows() {
        // 上限で切られた行だけラベルを削り、値に 1/3 を残す。
        assert_eq!(split_label_width(300, 200, 420), 420 - 140);
        // 削っても実測幅を超えては広げない。
        assert_eq!(split_label_width(100, 400, 420), 100);
    }

    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn placed_below_right_of_cursor() {
        let (x, y) = place(POINT { x: 100, y: 200 }, 300, 80, WORK, 96);
        assert_eq!((x, y), (100 + CURSOR_OFFSET_X, 200 + CURSOR_OFFSET_Y));
    }

    #[test]
    fn clamped_to_right_edge() {
        let (x, _) = place(POINT { x: 1900, y: 200 }, 300, 80, WORK, 96);
        assert_eq!(x, 1920 - 300);
    }

    #[test]
    fn flipped_above_cursor_at_bottom_edge() {
        let (_, y) = place(POINT { x: 100, y: 1030 }, 300, 80, WORK, 96);
        assert_eq!(y, 1030 - FLIP_GAP - 80);
    }

    #[test]
    fn never_leaves_work_area_when_too_large() {
        // 作業領域より大きいチップでも左上に収める（負座標へはみ出させない）。
        let (x, y) = place(POINT { x: 100, y: 200 }, 3000, 2000, WORK, 96);
        assert_eq!((x, y), (0, 0));
    }

    #[test]
    fn offsets_scale_with_dpi() {
        let (x, y) = place(POINT { x: 100, y: 200 }, 300, 80, WORK, 192);
        assert_eq!(
            (x, y),
            (100 + CURSOR_OFFSET_X * 2, 200 + CURSOR_OFFSET_Y * 2)
        );
    }

    // ---- サムネイル（#1435）----

    #[test]
    fn wants_thumbnail_for_images_and_videos_only() {
        for name in [
            "a.png", "B.JPG", "c.jpeg", "d.webp", "e.mp4", "f.MOV", "g.mkv",
        ] {
            assert!(wants_thumbnail(name, false), "{name}");
        }
        // 画像・動画でない拡張子、拡張子なし、TypeScript と衝突する .ts、フォルダー。
        for name in ["a.txt", "b.pdf", "README", ".gitignore", "c.ts", "d.exe"] {
            assert!(!wants_thumbnail(name, false), "{name}");
        }
        assert!(
            !wants_thumbnail("photos.png", true),
            "フォルダーは名前が画像風でも対象外"
        );
    }

    #[test]
    fn fit_image_keeps_aspect_and_never_upscales() {
        // 横長・縦長は長辺を枠に合わせ、比率を保つ。
        assert_eq!(fit_image(1024, 512, 256), (256, 128));
        assert_eq!(fit_image(300, 600, 256), (128, 256));
        // 枠より小さい画像は拡大しない。
        assert_eq!(fit_image(48, 32, 256), (48, 32));
        // 極端な比率でも辺が 0 にならない。
        assert_eq!(fit_image(10_000, 1, 256), (256, 1));
        // 寸法不正は空。
        assert_eq!(fit_image(0, 10, 256), (0, 0));
    }

    type Freed = std::sync::Arc<std::sync::atomic::AtomicUsize>;

    #[derive(Debug)]
    struct MockThumb {
        id: isize,
        freed: Freed,
    }

    impl ThumbBitmap for MockThumb {
        fn hbitmap(&self) -> isize {
            self.id
        }
    }

    impl Drop for MockThumb {
        fn drop(&mut self) {
            self.freed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn thumb(id: isize, freed: &Freed) -> Option<Box<dyn ThumbBitmap>> {
        Some(Box::new(MockThumb {
            id,
            freed: freed.clone(),
        }))
    }

    fn freed_count(freed: &Freed) -> usize {
        freed.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn tip_thumb_cache_remembers_images_and_failures() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(4);
        assert!(cache.get(1).is_none(), "未記録");
        cache.insert(1, thumb(11, &freed));
        cache.insert(2, None);
        assert_eq!(cache.get(1).unwrap().unwrap().hbitmap(), 11);
        assert!(
            matches!(cache.get(2), Some(None)),
            "作れなかった記録は「未記録」と区別して返る（頼み直さないため）"
        );
    }

    #[test]
    fn tip_thumb_cache_evicts_least_recently_used() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(2);
        cache.insert(1, thumb(11, &freed));
        cache.insert(2, thumb(12, &freed));
        // 1 を引いて最新にする → 次の挿入で外れるのは 2。
        let _ = cache.get(1);
        cache.insert(3, thumb(13, &freed));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(2).is_none(), "最古（2）が外れる");
        assert!(cache.get(1).is_some());
        assert_eq!(freed_count(&freed), 1, "外れた分は解放");
    }

    #[test]
    fn tip_image_outlives_eviction_while_shown() {
        // 表示中のチップが持つ参照は、キャッシュから外れても解放されない。手放して初めて解放。
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(1);
        cache.insert(1, thumb(11, &freed));
        let shown = cache.get(1).unwrap().unwrap();
        cache.insert(2, thumb(12, &freed));
        cache.clear();
        assert_eq!(freed_count(&freed), 1, "2 だけ解放");
        assert_eq!(shown.hbitmap(), 11);
        drop(shown);
        assert_eq!(freed_count(&freed), 2);
    }

    #[test]
    fn plan_requests_only_unrecorded_media() {
        let freed = Freed::default();
        let image: TipImage = Rc::new(thumb(5, &freed).unwrap());
        // 対象外は記録があっても絵も要求も無し。
        assert!(matches!(
            plan_tip_image(false, Some(Some(image.clone()))),
            (None, false)
        ));
        // 手元の絵はそのまま添え、頼み直さない。
        let (img, request) = plan_tip_image(true, Some(Some(image)));
        assert_eq!(img.map(|i| i.hbitmap()), Some(5));
        assert!(!request);
        // 「作れなかった」記録は頼み直さない。
        assert!(matches!(plan_tip_image(true, Some(None)), (None, false)));
        // 未記録なら頼む。
        assert!(matches!(plan_tip_image(true, None), (None, true)));
    }

    #[test]
    fn request_accepts_only_the_latest_ask_once() {
        let mut req = TipThumbRequest::default();
        assert!(!req.accept(1), "頼んでいない結果は受け取らない");
        req.ask(1);
        req.ask(2);
        assert!(!req.accept(1), "置き換えた前の要求は受け取らない");
        assert!(req.accept(2));
        assert!(!req.accept(2), "受け取りは 1 回だけ");
    }

    #[test]
    fn request_is_forgotten_on_list_change_and_on_its_diff() {
        let mut req = TipThumbRequest::default();
        // 一覧の差し替え（ナビゲーション）: 移動先の同じ安定 ID の項目へ付けない。
        req.ask(1);
        req.forget();
        assert!(!req.accept(1));
        // 差分は当の項目だけ捨てる。
        req.ask(3);
        req.forget_if(4);
        assert!(req.accept(3), "別の項目の差分では捨てない");
        req.ask(3);
        req.forget_if(3);
        assert!(!req.accept(3), "内容が変わった項目の古い結果は受け取らない");
    }

    #[test]
    fn replacing_an_entry_releases_the_old_image() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(4);
        cache.insert(1, thumb(11, &freed));
        cache.insert(1, thumb(21, &freed));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(1).unwrap().unwrap().hbitmap(), 21);
        assert_eq!(freed_count(&freed), 1);
        cache.remove(1);
        assert!(cache.is_empty());
    }
}
