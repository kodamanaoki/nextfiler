/// トースト通知コンポーネント
///
/// メインウィンドウの左下（ステータスバー上）に一時的なポップアップ通知を表示する。
/// `ToastManager::show()` を呼び出すだけで使用できる汎用設計。
///
/// # 使い方
/// ```ignore
/// state.ui.toast_manager.show(ToastOptions::success("フォルダーを登録しました"));
/// state.ui.toast_manager.show(ToastOptions::error("コピーに失敗しました").with_duration(5000));
/// ```
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, CreateCompatibleDC, CreateSolidBrush, DRAW_TEXT_FORMAT,
    DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetClientRect, GetWindowLongPtrW, GetWindowRect, IDC_ARROW, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, LoadCursorW, RegisterClassW, SW_SHOWNA, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_DESTROY, WM_LBUTTONUP, WM_NCCREATE, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::notification_history::NotificationHistory;
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::theme::ColorTokens;

/// トーストのウィンドウクラス名。
const CLASS_NAME: PCWSTR = w!("NextFilerToast");

// ---- レイアウト定数 (96 DPI 基準の論理ピクセル値) ----
const TOAST_WIDTH: i32 = 320;
/// トーストの最小の高さ。2 行までの文言はこの高さに収まり、3 行目から伸びる（#2772）。
const TOAST_HEIGHT: i32 = 56;
/// 折り返した文言の上下の余白。2 行（Caption 12px で 32px）+ 上下 12px が最小の高さ 56px に一致する。
const TOAST_TEXT_VERTICAL_PADDING: i32 = 12;
/// トーストが伸びる上限の行数（#2772）。超えた分は最終行の末尾が `…` になる——全文は
/// 通知履歴（#1411）で読める。窓の左下から積み上がるので、際限なく伸ばすと上の窓を覆う。
const TOAST_MAX_TEXT_LINES: i32 = 8;
/// メッセージを測る・描く書式（#2772）。
///
/// - `DT_WORDBREAK`: 幅で折り返す。日本語は空白が無くても文字単位で折れる（実測）。
/// - `DT_EDITCONTROL`: 空白の無い長い語（パス・URL）を幅の中で折る。`DT_WORDBREAK` だけだと
///   語は折れず、矩形の右へはみ出して切られる（実測: 幅 276px に対し 574px）。上限の行数で
///   止めたときに、最終行が途中で縦に切れた姿を出さないのもこのフラグ。
/// - `DT_NOPREFIX`: 名前の `&` を下線の指示として食わない。
///
/// `DT_END_ELLIPSIS` は描く側だけで足す——測る側に付けると、`DT_CALCRECT` が折り返す代わりに
/// 省略した形の矩形を返しうる。
const TOAST_TEXT_FORMAT: DRAW_TEXT_FORMAT =
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_WORDBREAK.0 | DT_EDITCONTROL.0 | DT_NOPREFIX.0);
/// ウィンドウ左端からの余白
const TOAST_MARGIN: i32 = 16;
/// トーストが重なるときの間隔
const TOAST_SPACING: i32 = 8;
/// 左端のアクセントバーの幅
const TOAST_ACCENT_WIDTH: i32 = 6;
/// テキスト左余白（アクセントバー右 + 内側パディング）
const TOAST_TEXT_LEFT_PADDING: i32 = TOAST_ACCENT_WIDTH + 10;
/// テキスト右余白
const TOAST_TEXT_RIGHT_PADDING: i32 = 10;
/// ハイコントラストで種別を示すグリフの一辺（#1108）
const TOAST_GLYPH_SIZE: i32 = 16;
/// ハイコントラストのグリフ左余白
const TOAST_GLYPH_LEFT_PADDING: i32 = 10;
/// ハイコントラストのグリフとテキストの間隔
const TOAST_GLYPH_TEXT_GAP: i32 = 8;
/// デフォルト表示時間 (ms)
const TOAST_DEFAULT_DURATION_MS: u32 = 3000;
/// タイマー ID（各トーストウィンドウが独自 HWND を持つため衝突しない）
const TOAST_TIMER_ID: usize = 1;

static TOAST_CLASS_ONCE: Once = Once::new();

// ============================================================
// 公開 API
// ============================================================

/// トーストの種類。ライト/ダークでは左端のアクセントバーの色に、ハイコントラストでは
/// 左端のグリフの形に反映される（#1108）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    /// 情報（`SystemFillColorAttention` = 青）
    Info,
    /// 成功（`SystemFillColorSuccess` = 緑）
    Success,
    /// 警告（`SystemFillColorCaution` = アンバー）
    Warning,
    /// エラー（`SystemFillColorCritical` = 赤）
    Error,
}

/// トーストの配色（`COLORREF` = 0x00BBGGRR）。
///
/// [`ColorTokens`] からの薄い導出ビュー。`LayoutController::apply_theme_all` が
/// [`ToastManager::apply_theme`] へ配る（#1108）。
#[derive(Clone, Copy)]
pub struct ToastColors {
    /// 本体背景。
    pub bg: COLORREF,
    /// メッセージのテキストと、ハイコントラストの種別グリフ。
    pub text: COLORREF,
    /// 外周 1px の枠線。
    pub border: COLORREF,
    /// [`ToastKind::Info`] のアクセント。
    pub info: COLORREF,
    /// [`ToastKind::Success`] のアクセント。
    pub success: COLORREF,
    /// [`ToastKind::Warning`] のアクセント。
    pub warning: COLORREF,
    /// [`ToastKind::Error`] のアクセント。
    pub error: COLORREF,
    /// ハイコントラスト配色か。真のとき 4 つのアクセントは同値になるため、種別は色ではなく
    /// [`ToastKind::glyph`] の形で示す。
    pub high_contrast: bool,
}

impl ToastColors {
    /// カラートークンからトースト配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            // 一覧の上に浮くポップアップなので、面はコンテンツレイヤーではなくウィンドウ
            // 最下層の地を使う（インフォチップ #896 と同じ扱い）。
            bg: tokens.solid_background_base,
            text: tokens.text_primary,
            border: tokens.control_stroke_default,
            info: tokens.system_fill_attention,
            success: tokens.system_fill_success,
            warning: tokens.system_fill_caution,
            error: tokens.system_fill_critical,
            high_contrast: tokens.high_contrast,
        }
    }
}

/// トースト表示オプション
pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    /// 表示時間 (ms)。`None` の場合はデフォルト値 (3000ms) を使用。
    pub duration_ms: Option<u32>,
    /// クリックしたときに既定のハンドラーで開く URI（#803）。`None` ならクリックは
    /// 「閉じる」だけ。
    pub click_uri: Option<String>,
}

impl ToastOptions {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Info,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Success,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Warning,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Error,
            duration_ms: None,
            click_uri: None,
        }
    }

    /// 表示時間を上書きする
    pub fn with_duration(mut self, ms: u32) -> Self {
        self.duration_ms = Some(ms);
        self
    }

    /// クリック時に開く URI を設定する（#803 の更新通知でリリースページへ誘導する）。
    /// 開いた後もトーストは閉じる（クリック＝了解、の既存挙動を保つ）。
    pub fn with_click_uri(mut self, uri: impl Into<String>) -> Self {
        self.click_uri = Some(uri.into());
        self
    }
}

/// トースト通知を管理する。`UIState` に格納して使う。
pub struct ToastManager {
    parent: HWND,
    /// ウィンドウ下端から確保する追加オフセット（ステータスバー等の高さ、96 DPI 基準の論理ピクセル）
    bottom_offset: i32,
    /// 現在の DPI（デフォルト 96）
    dpi: u32,
    /// 現在のテーマから導出した配色（#1108）
    colors: ToastColors,
    /// 現在表示中のトースト HWND 一覧（下から上へ積み上げ）
    active_toasts: Vec<HWND>,
    /// 主窓が画面に無い間に来た通知。非表示（トレイ格納・`--tray` 隠し起動、#2200）と
    /// 最小化（#2206）の両方。主窓が画面へ戻ったときに [`flush_pending`](Self::flush_pending)
    /// が来た順に出す。
    pending: Vec<ToastOptions>,
    /// 出した通知の履歴（#1411）。自動消去されたトーストを後から見返すための控え。
    history: NotificationHistory,
}

impl ToastManager {
    /// `bottom_offset`: ウィンドウ下端から除外する高さ（96 DPI 基準の論理ピクセル）
    pub fn new(parent: HWND, bottom_offset: i32, colors: ToastColors) -> Self {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi > 0 { dpi } else { 96 };
        Self {
            parent,
            bottom_offset,
            dpi,
            colors,
            active_toasts: Vec::new(),
            pending: Vec::new(),
            history: NotificationHistory::new(),
        }
    }

    /// ウィンドウ下端から除外する高さ（96 DPI 論理px）を差し替える。
    ///
    /// ステータスバーの表示/非表示（#1505）で余白が変わる。表示中のトーストは動かさない
    /// （数秒で消えるものを移動させるほうが目に付く）——次に出すものから新しい位置になる。
    pub fn set_bottom_offset(&mut self, bottom_offset: i32) {
        self.bottom_offset = bottom_offset;
    }

    /// DPI 変更時に呼び出す（`WM_DPICHANGED` ハンドラーから）
    pub fn update_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    /// テーマ変更時に配色を差し替える（`LayoutController::apply_theme_all` から, #1108）。
    ///
    /// 表示中のトーストは作成時の配色を保持したまま寿命（既定 3 秒）を終える。ダイアログ
    /// （#903）と同じ「開いている窓は作成時のモードを凍結し、次に開いた窓が新モード」の方針。
    pub fn apply_theme(&mut self, colors: ToastColors) {
        self.colors = colors;
    }

    /// 論理ピクセルを物理ピクセルに変換する
    fn scale(&self, px: i32) -> i32 {
        px * self.dpi as i32 / 96
    }

    /// 出した通知の履歴（#1411）。一覧ダイアログが読む。
    pub fn history(&self) -> &NotificationHistory {
        &self.history
    }

    /// トーストを表示する。同時に複数表示した場合は下から上へ積み上がる。
    ///
    /// 主窓が画面に無い——非表示（トレイ格納中・`--tray` の隠し起動、#2200）か最小化中
    /// （#2206）——なら**表示は保留**し、主窓が画面へ戻ったときに
    /// [`flush_pending`](Self::flush_pending) が出す。オーナーが隠れていても最小化されていても
    /// owned popup は画面に出る（実測: `IsWindowVisible=1`、非表示なら画面 DC で見え、最小化なら
    /// `GetWindowRect` が `(-32000,-32000)` 基準の画面外に建つ）ので、ここで見ないと利用者から
    /// 見て何も無い場所へトーストだけが浮く。
    pub fn show(&mut self, options: ToastOptions) {
        // 履歴へ控える（#1411）。**ウィンドウの生成可否より前に**記録するのは、ここが
        // 「通知を出す」という動詞の唯一の合流点だから——`CreateWindowExW` が失敗した
        // 通知こそ利用者は一度も見ていないので、成功したものだけ残すのは逆向きになる。
        // 保留した通知も同じ理由でここで積む（履歴ダイアログは格納中でも開ける）。
        self.history.push(options.kind, options.message.clone());

        if !self.parent_is_on_screen() {
            self.pending.push(options);
            return;
        }
        self.present(options);
    }

    /// 主窓が画面に無い間に保留した通知（#2200 / #2206）を来た順に出す。主窓の
    /// `WM_SHOWWINDOW`（非表示からの復帰）と `WM_SIZE(SIZE_RESTORED|SIZE_MAXIMIZED)`
    /// （最小化からの復帰）から `AppMessage::ToastsFlushRequested` 経由で呼ばれる。投函から
    /// 処理までの間に再び画面から消えていたら出さずに持ち続ける（次の合図でまた呼ばれる）。
    /// 最小化中に `WM_CLOSE` でトレイへ格納した窓（非表示かつ最小化）は `SW_SHOW` の
    /// `WM_SHOWWINDOW` ではまだ最小化のままなので持ち続け、続く `SW_RESTORE` の `WM_SIZE` で流れる。
    pub fn flush_pending(&mut self) {
        if self.pending.is_empty() || !self.parent_is_on_screen() {
            return;
        }
        for options in std::mem::take(&mut self.pending) {
            self.present(options);
        }
    }

    /// 保留中の通知があるか。主窓の `WM_SIZE` はドラッグリサイズ中にも毎フレーム届くので、
    /// 復帰の腕はこれを見てから `ToastsFlushRequested` を投函する（#2206）。
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// 主窓が画面にあるか。`IsWindowVisible` は `WS_VISIBLE` の有無なので、`--tray` 起動で
    /// `WS_VISIBLE` を外して建てた窓も `hide_to_tray` の `SW_HIDE` も同じく偽になる。最小化
    /// （#2206）は `WS_VISIBLE` を保ったまま `(-32000,-32000)` へ移るだけなので `IsIconic` で
    /// 別に見る——トレイ格納が無効なら `SC_MINIMIZE` は `DefWindowProc` へ落ちて普通に最小化する。
    fn parent_is_on_screen(&self) -> bool {
        unsafe { IsWindowVisible(self.parent).as_bool() && !IsIconic(self.parent).as_bool() }
    }

    /// トーストの窓を建てて出す。呼ぶのは [`show`](Self::show)（主窓が表示中）と
    /// [`flush_pending`](Self::flush_pending)（保留分）の 2 か所だけ。履歴は `show` が積み
    /// 済みなのでここでは積まない。
    fn present(&mut self, options: ToastOptions) {
        // 既に閉じられたウィンドウを除去
        self.active_toasts
            .retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });

        // 高さは文言を折り返して測った結果から決める（#2772）。測る幅・フォントは `paint_toast`
        // が描くものと同じ（`text_width_px` / Caption / `TOAST_TEXT_FORMAT`）。
        let measured = measure_message(&options.message, self.dpi, self.colors.high_contrast);
        let text_height = capped_text_height(measured);
        let height = toast_height(self.dpi, text_height);
        let (x, y) = self.next_position(height);
        let duration_ms = options.duration_ms.unwrap_or(TOAST_DEFAULT_DURATION_MS);

        // UTF-16 エンコード（null 終端あり）
        let message_wide: Vec<u16> = options
            .message
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let state = Box::new(ToastState {
            message: message_wide,
            kind: options.kind,
            dpi: self.dpi,
            colors: self.colors,
            text_height,
            click_uri: options.click_uri,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!(""),
                WS_POPUP,
                x,
                y,
                self.scale(TOAST_WIDTH),
                height,
                Some(self.parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )
        };

        if let Ok(hwnd) = hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                let _ = SetTimer(Some(hwnd), TOAST_TIMER_ID, duration_ms, None);
            }
            self.active_toasts.push(hwnd);
        }
    }

    /// 高さ `toast_h`（物理 px）の次のトーストを表示するスクリーン座標を計算する（左下からスタック）
    ///
    /// 表示中のトーストは高さがまちまちなので（#2772）、件数 × 固定高ではなく各窓の実際の
    /// 高さを積む。DPI が変わる前に建てた窓も、その窓の実寸で数えられる。
    fn next_position(&self, toast_h: i32) -> (i32, i32) {
        unsafe {
            // GetWindowRect はスクリーン座標を物理ピクセルで返す
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);

            // 全定数を物理ピクセルに変換してから計算する
            let margin = self.scale(TOAST_MARGIN);
            let spacing = self.scale(TOAST_SPACING);
            let bottom_off = self.scale(self.bottom_offset);

            let stack_offset: i32 = self
                .active_toasts
                .iter()
                .map(|&hwnd| {
                    let mut toast = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut toast);
                    toast.bottom - toast.top + spacing
                })
                .sum();
            let x = rect.left + margin;
            let y = rect.bottom - bottom_off - toast_h - margin - stack_offset;
            (x, y)
        }
    }
}

impl Drop for ToastManager {
    fn drop(&mut self) {
        // 残存トーストを破棄（メインウィンドウ終了時のクリーンアップ）
        for &hwnd in &self.active_toasts {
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

/// トーストウィンドウが保持する状態（GWLP_USERDATA に格納）
struct ToastState {
    /// null 終端 UTF-16 文字列
    message: Vec<u16>,
    kind: ToastKind,
    /// 描画時に使う DPI
    dpi: u32,
    /// 作成時に凍結した配色（#1108）
    colors: ToastColors,
    /// 折り返した文言の高さ（物理 px、上限の行数で頭打ち, #2772）。`present` が測った値で、
    /// 描画はこの高さの帯を窓の縦中央に置く（複数行には `DT_VCENTER` が効かない）。
    text_height: i32,
    /// クリックで開く URI（#803）。`None` ならクリックは閉じるだけ。
    click_uri: Option<String>,
}

impl ToastKind {
    /// 左端アクセントバーの色。ハイコントラストでは 4 種が同値になるため、そちらでは
    /// バーを描かず [`glyph`](Self::glyph) の形で種別を示す。
    fn accent_color(self, colors: &ToastColors) -> COLORREF {
        match self {
            ToastKind::Info => colors.info,
            ToastKind::Success => colors.success,
            ToastKind::Warning => colors.warning,
            ToastKind::Error => colors.error,
        }
    }

    /// ハイコントラストで種別を示す Fluent グリフ（#1108）。
    ///
    /// ハイコントラストの配色は「見える／見えない」の 2 値で組まれていて 4 色に塗り分け
    /// られないため、色ではなく**形**で区別する。
    fn glyph(self) -> u16 {
        match self {
            ToastKind::Info => glyph::INFO,
            ToastKind::Success => glyph::SUCCESS,
            ToastKind::Warning => glyph::WARNING,
            ToastKind::Error => glyph::ERROR,
        }
    }
}

/// テキスト左端の余白。ハイコントラストではアクセントバーを描かず、その位置に種別グリフを
/// 置くため、グリフぶん右へ寄る（#1108）。
const fn text_left_padding(high_contrast: bool) -> i32 {
    if high_contrast {
        TOAST_GLYPH_LEFT_PADDING + TOAST_GLYPH_SIZE + TOAST_GLYPH_TEXT_GAP
    } else {
        TOAST_TEXT_LEFT_PADDING
    }
}

fn ensure_class_registered() {
    TOAST_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // 地と枠をテーマトークンから採ると（#1108）、ライトでは地 #F3F3F3・枠 #E5E5E5 が
            // 一覧の面 #F9F9F9 に対して数階調しか離れない。浮いている感じは配色ではなく OS の
            // ドロップシャドウで出す（テーマにもハイコントラストにも依存しない）。同型の自前
            // ポップアップであるインフォチップ（#896）と同じ扱い。
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // クラスカーソル（#1746）。`hCursor` が NULL の窓は「カーソルは直前の形のまま」を
            // 宣言しているのと同じで、`DefWindowProc` は `WM_SETCURSOR` で `SetCursor` を呼ばない。
            // トーストは窓の左下（`next_position`）に出るので、窓幅によっては `IDC_SIZEWE` を出す
            // ツリー境界帯と x 範囲が重なり、境界帯からそのまま降りると左右リサイズカーソルが
            // トースト内へ持ち込まれる。`WM_LBUTTONUP` でクリック URI を開く実マウス対象なので
            // インフォチップ（#896）のように `HTTRANSPARENT` で透過させることはできない。
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                // lpCreateParams (Box<ToastState> の生ポインタ) を GWLP_USERDATA に保存
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastState;
                if !state_ptr.is_null() {
                    paint_toast(hwnd, &*state_ptr);
                } else {
                    // state が未設定の場合も BeginPaint/EndPaint で更新領域をクリアする
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TOAST_TIMER_ID {
                    let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // クリック URI があれば開いてから閉じる（#803）。開く前に閉じると
                // ShellExecuteW の親ウィンドウが無効になるため、順序は「開く → 閉じる」。
                //
                // URI は `ToastState` から**取り出してから**開く。`ShellExecuteW` は内部で
                // メッセージを処理しうるため、その間に WM_TIMER / 2 度目のクリックが再入して
                // `DestroyWindow` → `WM_DESTROY` で `ToastState` が解放されうる。借用のまま
                // 渡すと解放済みメモリを指したままになる。
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastState;
                let click_uri = if state_ptr.is_null() {
                    None
                } else {
                    (*state_ptr).click_uri.clone()
                };
                if let Some(uri) = click_uri
                    && let Err(e) =
                        crate::infrastructure::external_open::open_uri(&uri, Some(hwnd.0 as isize))
                {
                    // 既定ブラウザーが開けなくてもトーストは閉じる。ここで通知を重ねない。
                    log::warn!("failed to open toast click uri {uri}: {e}");
                }
                let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // Box を再構築して解放
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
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

fn scale_px(dpi: u32, px: i32) -> i32 {
    px * dpi as i32 / 96
}

/// メッセージを描く幅（物理 px）。`paint_toast` の文字矩形の幅と同じ式。
fn text_width_px(dpi: u32, high_contrast: bool) -> i32 {
    scale_px(dpi, TOAST_WIDTH)
        - scale_px(dpi, text_left_padding(high_contrast))
        - scale_px(dpi, TOAST_TEXT_RIGHT_PADDING)
}

/// 折り返して測った文言の寸法。
#[derive(Clone, Copy, Debug)]
struct MeasuredText {
    /// 全文を折り返した高さ（物理 px）。空文字列は 0。
    height: i32,
    /// 1 行の高さ（物理 px）。折り返した高さはこの整数倍になる（`text_draw::line_height`）。
    line_height: i32,
}

/// `message` を `paint_toast` と同じフォント・幅・書式で折り返したときの寸法（#2772）。
///
/// 描く窓はまだ無いので、画面互換のメモリ DC で測る。フォントの大きさは `dpi` で決まり DC の
/// 解像度には依存しない（`create_font` が DPI から高さを組む）。
fn measure_message(message: &str, dpi: u32, high_contrast: bool) -> MeasuredText {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        let font = crate::presentation::theme::typography::create_font(
            crate::presentation::theme::TextStyle::Caption,
            dpi,
            None,
            None,
        );
        let old = SelectObject(hdc, font.into());
        let line_height = crate::presentation::text_draw::line_height(hdc);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: text_width_px(dpi, high_contrast),
            bottom: 0,
        };
        crate::presentation::text_draw::draw_text(
            hdc,
            message,
            &mut rect,
            TOAST_TEXT_FORMAT | DT_CALCRECT,
        );
        SelectObject(hdc, old);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(hdc);
        MeasuredText {
            height: rect.bottom - rect.top,
            line_height,
        }
    }
}

/// 窓に載せる文言の高さ。上限の行数（[`TOAST_MAX_TEXT_LINES`]）で頭打ちにする。行高の整数倍で
/// 止めるので、`DT_EDITCONTROL` が最終行を半端に切って描くことはない。
fn capped_text_height(measured: MeasuredText) -> i32 {
    measured
        .height
        .min(measured.line_height * TOAST_MAX_TEXT_LINES)
}

/// 文言の高さ `text_height`（物理 px）を載せるトーストの窓の高さ。最小は [`TOAST_HEIGHT`]。
fn toast_height(dpi: u32, text_height: i32) -> i32 {
    (text_height + 2 * scale_px(dpi, TOAST_TEXT_VERTICAL_PADDING)).max(scale_px(dpi, TOAST_HEIGHT))
}

fn paint_toast(hwnd: HWND, state: &ToastState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);

        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);

        // 背景塗りつぶし
        let bg_brush = CreateSolidBrush(state.colors.bg);
        FillRect(hdc, &rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        SetBkMode(hdc, BACKGROUND_MODE(TRANSPARENT.0));
        SetTextColor(hdc, state.colors.text);

        if state.colors.high_contrast {
            // ハイコントラストではアクセントバーを描かず、その位置に種別グリフを置く（#1108）。
            // 色で 4 種を分けられない配色なので、形で区別する。
            let glyph_px = scale_px(state.dpi, TOAST_GLYPH_SIZE);
            let glyph_left = scale_px(state.dpi, TOAST_GLYPH_LEFT_PADDING);
            let mut glyph_rect = RECT {
                left: glyph_left,
                top: 0,
                right: glyph_left + glyph_px,
                bottom: rect.bottom,
            };
            // HFONT はキャッシュの所有物なので破棄せず、元のフォントへ戻すだけにする。
            let glyph_font = glyph_icon::icon_font(glyph_icon::round_size(glyph_px));
            let old_glyph_font = SelectObject(hdc, glyph_font.into());
            let mut glyph_buf = [state.kind.glyph(), 0];
            DrawTextW(
                hdc,
                &mut glyph_buf,
                &mut glyph_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old_glyph_font);
        } else {
            // 左端アクセントバー（DPI スケール済み）
            let accent_w = scale_px(state.dpi, TOAST_ACCENT_WIDTH);
            let accent_rect = RECT {
                left: 0,
                top: 0,
                right: accent_w,
                bottom: rect.bottom,
            };
            let accent_brush = CreateSolidBrush(state.kind.accent_color(&state.colors));
            FillRect(hdc, &accent_rect, accent_brush);
            let _ = DeleteObject(accent_brush.into());
        }

        // 枠線（1px、FrameRect は論理ピクセル 1 単位）
        let border_brush = CreateSolidBrush(state.colors.border);
        FrameRect(hdc, &rect, border_brush);
        let _ = DeleteObject(border_brush.into());

        // テキスト描画。折り返した文言の帯（`present` が測った高さ）を窓の縦中央に置く——
        // 複数行には `DT_VCENTER` が効かない（#2772）。幅は `text_width_px` と同じ式。
        let text_top = (rect.bottom - state.text_height) / 2;
        let mut text_rect = RECT {
            left: scale_px(state.dpi, text_left_padding(state.colors.high_contrast)),
            top: text_top,
            right: rect.right - scale_px(state.dpi, TOAST_TEXT_RIGHT_PADDING),
            bottom: text_top + state.text_height,
        };

        // 補助情報トーストはタイプランプの Caption（Segoe UI Variable Small 12px）。
        let h_font = crate::presentation::theme::typography::create_font(
            crate::presentation::theme::TextStyle::Caption,
            state.dpi,
            None,
            None,
        );
        let old_obj = SelectObject(hdc, h_font.into());

        // null 終端を除いたスライスを渡す（DrawTextW は &mut [u16] を要求）
        let text_len = if state.message.last() == Some(&0) {
            state.message.len() - 1
        } else {
            state.message.len()
        };
        let mut text_buf: Vec<u16> = state.message[..text_len].to_vec();
        crate::presentation::text_draw::draw_text_wide(
            hdc,
            &mut text_buf,
            &mut text_rect,
            // 上限の行数で止めた文言だけ、最終行の末尾が `…` になる。
            TOAST_TEXT_FORMAT | DT_END_ELLIPSIS,
        );

        SelectObject(hdc, old_obj);
        let _ = DeleteObject(h_font.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// このモジュールのソース。配線の検査（下記 2 本）が読む。
    ///
    /// 改行は `source_of!` が LF に均す（#2039）。
    fn source() -> String {
        crate::source_of!("toast_notification.rs")
    }

    /// `#[cfg(test)]` より前＝製品コードの部分。
    fn production() -> String {
        let source = source();
        let cut = source
            .find("#[cfg(test)]")
            .expect("テストモジュールの境界が見つからない");
        source[..cut].to_string()
    }

    /// `signature` で始まるメソッドの本体（次の同インデントの `}` まで）。
    fn fn_body<'a>(production: &'a str, signature: &str) -> &'a str {
        let at = production.find(signature).unwrap_or_else(|| {
            panic!("`{signature}` の綴りが変わった。配線の検査が空振りしている")
        });
        let rest = &production[at..];
        let end = rest
            .find("\n    }\n")
            .unwrap_or_else(|| panic!("`{signature}` の終わりを見つけられない"));
        &rest[..end]
    }

    fn show_body(production: &str) -> &str {
        fn_body(
            production,
            "    pub fn show(&mut self, options: ToastOptions) {",
        )
    }

    fn flush_body(production: &str) -> &str {
        fn_body(production, "    pub fn flush_pending(&mut self) {")
    }

    /// **トーストの窓を建てるのは `present` の中だけで、`present` を呼ぶのは `show` と
    /// `flush_pending` だけ**（#1411 / #2200）。
    ///
    /// 履歴（`NotificationHistory`）は `show` の 1 か所で積んでいる。その前提は「トーストを
    /// 出す経路が `show` しかない」ことに全面的に乗っているので、別の場所が `NextFilerToast`
    /// の窓を直に建て始めたら、その通知は**黙って履歴から漏れる**（画面には出るので、抜けに
    /// 気付く手掛かりが無い）。`flush_pending` が `present` を呼んでよいのは、流すのが
    /// `show` で積み済みの `pending` だけだから。
    #[test]
    fn a_toast_window_is_created_only_inside_present() {
        let production = production();
        let total = production.matches("CreateWindowExW(").count();
        assert_eq!(
            total, 1,
            "`CreateWindowExW` の呼び出しが {total} か所ある。トーストの窓を建てる場所が \
             増えたなら、履歴（#1411）もそこで積むか、`show` へ合流させること"
        );
        assert!(
            fn_body(
                &production,
                "    fn present(&mut self, options: ToastOptions) {"
            )
            .contains("CreateWindowExW("),
            "唯一の `CreateWindowExW` が `present` の外にある"
        );
        let callers = production.matches("self.present(").count();
        assert_eq!(
            callers, 2,
            "`present` の呼び手が {callers} か所ある（`show` と `flush_pending` の 2 か所の \
             はず）。増やしたなら、そこへ来る通知が履歴（#1411）へ積まれているか確かめること"
        );
        assert!(show_body(&production).contains("self.present("));
        assert!(flush_body(&production).contains("self.present("));
    }

    /// **`show` は履歴へ積む**（#1411）。
    ///
    /// 積む行を消しても既存のテストは 1 つも落ちない——トーストは今までどおり出るし、
    /// リングバッファ自体のテストは `NotificationHistory` を直に叩いているため。
    /// 一覧が常に空になったことに気付くのは実機で開いたときだけなので、ここで固定する。
    #[test]
    fn show_records_the_notification_into_the_history() {
        assert!(
            show_body(&production()).contains("self.history.push("),
            "`show` が履歴へ積んでいない。通知履歴（#1411）が常に空になる"
        );
    }

    // ---- 主窓が非表示のときの保留（#2200） ----
    //
    // 親は画面外（-32000）に置いた `STATIC` 窓。表示へ戻す手順でも画面には何も出ない
    // （トーストは親の左下＝やはり画面外）。`WS_EX_TOPMOST` の窓を CI の画面で光らせない。

    /// 画面外の親窓。`Drop` で壊す。
    struct OffscreenParent(HWND);

    impl OffscreenParent {
        fn hidden() -> Self {
            use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;
            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!(""),
                    WS_OVERLAPPEDWINDOW,
                    -32000,
                    -32000,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("画面外の親窓を建てられない");
            Self(hwnd)
        }

        fn show(&self) {
            unsafe {
                let _ = ShowWindow(self.0, SW_SHOWNA);
            }
        }

        /// 表示したうえで最小化する（トレイ格納が無効なときの `SC_MINIMIZE` と同じ結果。
        /// `WS_VISIBLE` は残り、矩形は `(-32000,-32000)` 基準になる）。
        fn minimized() -> Self {
            use windows::Win32::UI::WindowsAndMessaging::SW_MINIMIZE;
            let parent = Self::hidden();
            parent.show();
            unsafe {
                let _ = ShowWindow(parent.0, SW_MINIMIZE);
            }
            parent
        }

        fn restore(&self) {
            use windows::Win32::UI::WindowsAndMessaging::SW_RESTORE;
            unsafe {
                let _ = ShowWindow(self.0, SW_RESTORE);
            }
        }

        fn rect(&self) -> RECT {
            let mut rect = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.0, &mut rect);
            }
            rect
        }
    }

    impl Drop for OffscreenParent {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    fn manager_for(parent: &OffscreenParent) -> ToastManager {
        ToastManager::new(parent.0, 0, light())
    }

    /// 主窓が非表示なら窓を建てず保留する。履歴には積む（格納中でも履歴ダイアログは開ける）。
    #[test]
    fn show_holds_the_toast_while_the_parent_is_hidden() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::warning("held"));
        assert!(
            manager.active_toasts.is_empty(),
            "主窓が隠れているのにトーストの窓を建てた（隠れた主窓の矩形基準で画面に浮く）"
        );
        assert_eq!(manager.pending.len(), 1);
        assert_eq!(
            manager.history().newest_first().count(),
            1,
            "保留した通知が履歴に無い"
        );
    }

    /// 主窓が表示へ戻ったら保留分を来た順に出す。
    #[test]
    fn flush_presents_held_toasts_in_order_once_the_parent_is_visible() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("first"));
        manager.show(ToastOptions::error("second"));
        assert_eq!(manager.pending.len(), 2);

        parent.show();
        manager.flush_pending();
        assert!(manager.pending.is_empty(), "流した後も保留が残っている");
        assert_eq!(manager.active_toasts.len(), 2, "保留分の窓が建っていない");
        // 下から上へ積むので、先に来たものが下（y が大きい）。
        let ys: Vec<i32> = manager
            .active_toasts
            .iter()
            .map(|&hwnd| {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rect);
                }
                rect.top
            })
            .collect();
        assert!(ys[0] > ys[1], "保留した順に積まれていない: {ys:?}");
        // 表示中は保留しない。
        manager.show(ToastOptions::success("third"));
        assert!(manager.pending.is_empty());
        assert_eq!(manager.active_toasts.len(), 3);
    }

    /// **主窓は表示へ戻るときに保留分を流すよう投函し、その投函先が `flush_pending` を呼ぶ**
    /// （#2200 の配線）。
    ///
    /// どちらかが消えても保留の単体テストは全部通る——`flush_pending` を呼ぶ者が誰も
    /// いなくなるだけで、症状は「格納中に来た通知が復帰後も永久に出ない」。実機で格納中に
    /// 通知を起こさないと見えないので、ここで固定する。`WM_SHOWWINDOW` の腕を見るのは、
    /// 主窓を戻す側（`resident::bring_to_front` / `show_hidden_windows`）が複数あり、
    /// どれで戻しても同期にこのメッセージへ合流するため（戻す側を数えて回るより 1 か所で受ける）。
    #[test]
    fn the_main_window_flushes_held_toasts_when_it_is_shown() {
        let lifecycle = crate::source_of!("../windows/main_window/lifecycle.rs");
        let arm = lifecycle
            .find("        WM_SHOWWINDOW => {")
            .expect("主窓に `WM_SHOWWINDOW` の腕が無い（保留したトーストを流す合図が出ない）");
        let arm_body = &lifecycle[arm..];
        let end = arm_body.find("\n        }\n").expect("腕の終わり");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("AppMessage::ToastsFlushRequested"),
            "`WM_SHOWWINDOW` の腕が `ToastsFlushRequested` を投函していない"
        );
        assert!(
            arm_body.contains("wparam.0 != 0"),
            "隠す側（`wParam == 0`）でも投函している。害は無いが意図と違う"
        );

        let handler = crate::source_of!("../windows/main_window/app_messages.rs");
        let arm = handler
            .find("AppMessage::ToastsFlushRequested =>")
            .expect("`ToastsFlushRequested` の腕が無い");
        let arm_body = &handler[arm..];
        let end = arm_body.find("\n            }\n").expect("腕の終わり");
        assert!(
            arm_body[..end].contains(".flush_pending()"),
            "`ToastsFlushRequested` の腕が `flush_pending` を呼んでいない"
        );
    }

    /// 投函から処理までの間に再び隠れていたら、出さずに持ち続ける。
    #[test]
    fn flush_keeps_holding_while_the_parent_is_still_hidden() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("held"));
        manager.flush_pending();
        assert_eq!(manager.pending.len(), 1, "主窓が隠れたままなのに流した");
        assert!(manager.active_toasts.is_empty());
    }

    // ---- 主窓が最小化中の保留（#2206） ----
    //
    // トレイ格納が無効なら `SC_MINIMIZE` は普通に最小化する。最小化中の窓は `WS_VISIBLE` を
    // 保ったまま `(-32000,-32000)` へ移るので `IsWindowVisible` だけでは保留に入らず、その間に
    // 建てた owned popup は可視のまま画面外に出る（実測）。

    /// 主窓が最小化中なら窓を建てず保留する。
    #[test]
    fn show_holds_the_toast_while_the_parent_is_minimized() {
        let parent = OffscreenParent::minimized();
        assert!(
            unsafe { IsIconic(parent.0).as_bool() },
            "前提: 親が最小化されていない"
        );
        assert!(
            unsafe { IsWindowVisible(parent.0).as_bool() },
            "前提: 最小化中は `WS_VISIBLE` が残るはず（残らないなら #2200 の判定で拾えている）"
        );
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::warning("held"));
        assert!(
            manager.active_toasts.is_empty(),
            "主窓が最小化中なのにトーストの窓を建てた（`(-32000,-32000)` 基準で画面外に出る）"
        );
        assert_eq!(manager.pending.len(), 1);
        assert!(manager.has_pending());
        assert_eq!(
            manager.history().newest_first().count(),
            1,
            "保留した通知が履歴に無い"
        );
    }

    /// 最小化中は流さず持ち続け、復元されたら復元後の矩形を基準に出す。
    #[test]
    fn flush_presents_held_toasts_once_the_parent_is_restored() {
        let parent = OffscreenParent::minimized();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("held"));
        manager.flush_pending();
        assert_eq!(
            manager.pending.len(),
            1,
            "主窓が最小化されたままなのに流した"
        );
        assert!(manager.active_toasts.is_empty());

        parent.restore();
        assert!(!unsafe { IsIconic(parent.0).as_bool() });
        manager.flush_pending();
        assert!(manager.pending.is_empty(), "復元後も保留が残っている");
        assert_eq!(manager.active_toasts.len(), 1, "保留分の窓が建っていない");
        assert!(!manager.has_pending());
        // 復元後の矩形（400×300）の内側。最小化中の矩形（幅 237×高さ 39 程度）を基準に
        // 建てると、下端が親の下端より 250px ほど上に来る。
        let parent_rect = parent.rect();
        let mut toast = RECT::default();
        unsafe {
            let _ = GetWindowRect(manager.active_toasts[0], &mut toast);
        }
        assert!(
            toast.left >= parent_rect.left
                && toast.top >= parent_rect.top
                && toast.bottom <= parent_rect.bottom,
            "トーストが復元後の主窓の内側に無い: toast={toast:?} parent={parent_rect:?}"
        );
    }

    /// **主窓は最小化から復元されるときも保留分を流すよう投函する**（#2206 の配線）。
    ///
    /// 最小化からの復元は `WS_VISIBLE` が変わらないので `WM_SHOWWINDOW` は届かない。届くのは
    /// `WM_SIZE(SIZE_RESTORED)`（最大化中から最小化していたなら `SIZE_MAXIMIZED`）で、
    /// タスクバー（`SC_RESTORE`）・`ShowWindow(SW_RESTORE)`（`resident::bring_to_front`）・
    /// `SetWindowPlacement` のどれで戻してもここへ合流する（実測）。`WM_SYSCOMMAND(SC_RESTORE)`
    /// は前者にしか届かないので、そちらで受けると IPC 経由の復帰を取りこぼす。
    /// `WM_SIZE` はドラッグリサイズ中にも毎フレーム届くので、`has_pending` で門を置く。
    #[test]
    fn the_main_window_flushes_held_toasts_when_it_is_restored_from_minimized() {
        let layout = crate::source_of!("../windows/main_window/layout.rs");
        let arm = layout.find("        WM_SIZE => {").expect(
            "主窓に `WM_SIZE` の腕が無い（最小化から復元したときに保留分を流す合図が出ない）",
        );
        let arm_body = &layout[arm..];
        let end = arm_body.find("\n        }\n").expect("腕の終わり");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("AppMessage::ToastsFlushRequested"),
            "`WM_SIZE` の腕が `ToastsFlushRequested` を投函していない"
        );
        for needle in ["SIZE_RESTORED", "SIZE_MAXIMIZED", "has_pending()"] {
            assert!(
                arm_body.contains(needle),
                "`WM_SIZE` の腕の投函条件に `{needle}` が無い"
            );
        }
    }
    use crate::presentation::theme::{AccentColors, SystemColors};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    const KINDS: [ToastKind; 4] = [
        ToastKind::Info,
        ToastKind::Success,
        ToastKind::Warning,
        ToastKind::Error,
    ];

    fn light() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT))
    }

    fn dark() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT))
    }

    /// ハイコントラスト黒に近い合成システム配色。`GetSysColor` に依存せず導出規則だけを見る。
    fn high_contrast() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        }))
    }

    /// 実際に画面へ出る種別の識別子。ハイコントラストはグリフ（形）、それ以外はアクセント（色）。
    /// `paint_toast` の分岐と対にしてあり、片方だけ描くという実装をそのまま表している。
    fn discriminator(kind: ToastKind, colors: &ToastColors) -> u32 {
        if colors.high_contrast {
            kind.glyph() as u32
        } else {
            kind.accent_color(colors).0
        }
    }

    #[test]
    fn every_palette_keeps_the_four_kinds_apart() {
        // 受け入れ条件の核心: ハイコントラストでも `ToastKind` の区別が失われないこと。
        for colors in [light(), dark(), high_contrast()] {
            for (i, a) in KINDS.iter().enumerate() {
                for b in &KINDS[i + 1..] {
                    assert_ne!(
                        discriminator(*a, &colors),
                        discriminator(*b, &colors),
                        "high_contrast={} で区別できない種別の組がある",
                        colors.high_contrast
                    );
                }
            }
        }
    }

    #[test]
    fn high_contrast_gives_up_color_and_leans_on_shape() {
        // ハイコントラストでは 4 色が同値へ潰れる（そこに頼ってはいけない）。
        let hc = high_contrast();
        assert!(hc.high_contrast);
        for kind in KINDS {
            assert_eq!(kind.accent_color(&hc), hc.info);
        }
        // 逆にライト/ダークではグリフを描かないので、色が唯一の識別子になる。
        for colors in [light(), dark()] {
            assert!(!colors.high_contrast);
            for (i, a) in KINDS.iter().enumerate() {
                for b in &KINDS[i + 1..] {
                    assert_ne!(a.accent_color(&colors), b.accent_color(&colors));
                }
            }
        }
    }

    #[test]
    fn every_palette_keeps_the_message_and_frame_visible() {
        for colors in [light(), dark(), high_contrast()] {
            assert_ne!(colors.text, colors.bg, "文字が地に沈んでいる");
            assert_ne!(colors.border, colors.bg, "枠が地に沈んでいる");
            for kind in KINDS {
                assert_ne!(
                    kind.accent_color(&colors),
                    colors.bg,
                    "アクセントが地に沈んでいる"
                );
            }
        }
    }

    #[test]
    fn palette_follows_light_and_dark() {
        // ライト向けの色をそのまま暗い地へ出さない（ダーク対を持つこと）。
        let (l, d) = (light(), dark());
        assert_ne!(l.bg, d.bg);
        assert_ne!(l.text, d.text);
        for kind in KINDS {
            assert_ne!(kind.accent_color(&l), kind.accent_color(&d));
        }
    }

    #[test]
    fn high_contrast_makes_room_for_the_kind_glyph() {
        // 非ハイコントラストの余白は従来どおり（アクセントバー + 内側パディング）。
        assert_eq!(text_left_padding(false), TOAST_TEXT_LEFT_PADDING);
        // ハイコントラストではグリフの右端より先からテキストが始まる（重ならない）。
        assert!(text_left_padding(true) >= TOAST_GLYPH_LEFT_PADDING + TOAST_GLYPH_SIZE);
        // 左右の余白を引いてもテキスト領域が残る。
        assert!(text_left_padding(true) + TOAST_TEXT_RIGHT_PADDING < TOAST_WIDTH);
    }

    /// #2758 の実機検証で右端が切れて見つかった WPD の案内（#2772）。置換は実機の端末名で埋める。
    fn device_not_connected(locale: &str) -> String {
        crate::presentation::dialogs::layout_constants::ftl_message(
            locale,
            "error-device-not-connected",
        )
        .replace("{$name}", "A208SH")
    }

    /// 3 行以上に折り返す長さの WPD の案内。窓が伸びることを見るのに使う。
    fn device_unresponsive(locale: &str) -> String {
        crate::presentation::dialogs::layout_constants::ftl_message(
            locale,
            "error-device-unresponsive",
        )
        .replace("{$name}", "A208SH")
    }

    /// 窓は 2 行まで最小の高さのまま、3 行目から 1 行ずつ伸び、上限の行数で止まる（#2772）。
    #[test]
    fn toast_height_grows_with_lines_and_stops_at_the_cap() {
        // 96 DPI の Caption 12px は 1 行 16px（`text_draw::line_height` の実測値と同じ桁）。
        let line = 16;
        let measured = |lines: i32| MeasuredText {
            height: line * lines,
            line_height: line,
        };
        let height = |lines| toast_height(96, capped_text_height(measured(lines)));
        assert_eq!(height(0), TOAST_HEIGHT, "空文字列でも最小の高さ");
        assert_eq!(height(1), TOAST_HEIGHT);
        assert_eq!(height(2), TOAST_HEIGHT, "2 行は従来の高さに収まる");
        assert_eq!(height(3), TOAST_HEIGHT + line);
        assert_eq!(
            height(TOAST_MAX_TEXT_LINES),
            line * TOAST_MAX_TEXT_LINES + 2 * TOAST_TEXT_VERTICAL_PADDING
        );
        assert_eq!(
            height(TOAST_MAX_TEXT_LINES + 5),
            height(TOAST_MAX_TEXT_LINES),
            "上限の行数を超えても伸び続けている"
        );
        // 頭打ちは行高の整数倍——`DT_EDITCONTROL` が最終行を半端に描かない。
        assert_eq!(capped_text_height(measured(20)) % line, 0);
    }

    /// **長いエラー文言は折り返して全文が窓に入る**（#2772）。
    ///
    /// 実フォントで測る。旧実装（1 行・末尾省略）では ja の文言が「…「ファイル転送」を選ん…」
    /// で切れていた。単一行の幅が文字の幅を超えること（＝1 行には入らない文言であること）を
    /// 先に確かめ、そのうえで折り返した全文が上限に掛からず窓の高さに収まることを見る。
    #[test]
    fn a_long_error_toast_holds_the_whole_text() {
        for locale in ["ja", "en"] {
            for text in [device_not_connected(locale), device_unresponsive(locale)] {
                for high_contrast in [false, true] {
                    let width = text_width_px(96, high_contrast);
                    let single_line = unsafe {
                        let hdc = CreateCompatibleDC(None);
                        let font = crate::presentation::theme::typography::create_font(
                            crate::presentation::theme::TextStyle::Caption,
                            96,
                            None,
                            None,
                        );
                        let old = SelectObject(hdc, font.into());
                        let w = crate::presentation::text_draw::measure_width(hdc, &text);
                        SelectObject(hdc, old);
                        let _ = DeleteObject(font.into());
                        let _ = DeleteDC(hdc);
                        w
                    };
                    assert!(
                        single_line > width,
                        "前提: {locale} の文言が 1 行に収まってしまう（検査が空振りする）: {text}"
                    );

                    let measured = measure_message(&text, 96, high_contrast);
                    assert!(
                        measured.height > measured.line_height,
                        "{locale} の文言が折り返されていない: {measured:?}"
                    );
                    assert_eq!(
                        capped_text_height(measured),
                        measured.height,
                        "{locale} の文言が上限の行数に掛かって末尾が切れる"
                    );
                    assert_eq!(
                        painted_text(&text, capped_text_height(measured), high_contrast),
                        text,
                        "{locale} の文言を描く側の書式で描くと、測った高さの中で省略される"
                    );
                }
            }
        }
        // 3 行以上に折れる文言では窓そのものが伸びる（2 行までは最小の高さに収まる）。
        for locale in ["ja", "en"] {
            let measured = measure_message(&device_unresponsive(locale), 96, false);
            assert!(
                measured.height > 2 * measured.line_height,
                "前提: {locale} の error-device-unresponsive が 2 行以内に収まる: {measured:?}"
            );
            assert!(
                toast_height(96, capped_text_height(measured)) > TOAST_HEIGHT,
                "{locale} の 3 行以上の文言なのに窓が伸びていない"
            );
        }
    }

    /// `text` を描く側の書式（`TOAST_TEXT_FORMAT | DT_END_ELLIPSIS`）で、幅 `text_width_px`・
    /// 高さ `height` の矩形へ実際に描いたときの文字列（96 DPI）。`DT_MODIFYSTRING` で省略後の
    /// 姿を取り出す——省略されなければ `text` のまま返る。
    ///
    /// 窓の高さは `DT_END_ELLIPSIS` 無しで測るので、描く側でそのフラグが行の割れ方を変えて
    /// いないこと（測った高さの中で `…` が出ないこと）はここでしか確かめられない。
    fn painted_text(text: &str, height: i32, high_contrast: bool) -> String {
        use windows::Win32::Graphics::Gdi::{DT_MODIFYSTRING, HDC};
        // windows-rs の `DrawTextW` は長さをスライスから採るので、`DT_MODIFYSTRING` が書き足す
        // 最大 4 文字の余白を渡せない。NUL 終端（長さ -1）で直に呼ぶ。
        #[link(name = "user32")]
        unsafe extern "system" {
            #[link_name = "DrawTextW"]
            fn draw_text_w(hdc: HDC, text: *mut u16, len: i32, rect: *mut RECT, format: u32)
            -> i32;
        }
        let mut buf: Vec<u16> = text
            .encode_utf16()
            .chain(std::iter::repeat_n(0, 5))
            .collect();
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = crate::presentation::theme::typography::create_font(
                crate::presentation::theme::TextStyle::Caption,
                96,
                None,
                None,
            );
            let old = SelectObject(hdc, font.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: text_width_px(96, high_contrast),
                bottom: height,
            };
            draw_text_w(
                hdc,
                buf.as_mut_ptr(),
                -1,
                &mut rect,
                (TOAST_TEXT_FORMAT | DT_END_ELLIPSIS | DT_MODIFYSTRING).0,
            );
            SelectObject(hdc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(hdc);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// **上限の行数に届かない文言は、描く側で省略されない。届けば最終行の末尾が `…` になる**
    /// （#2772）。
    ///
    /// 空白の無い長い語は、`DT_END_ELLIPSIS` が「末尾でない語のはみ出し」として扱って行を
    /// 切りうる——測る側（`DT_EDITCONTROL` で折る）と行の割れ方がずれれば、窓は伸びたのに
    /// 後半が消える。
    #[test]
    fn painting_keeps_the_text_unless_it_reaches_the_line_cap() {
        let path = format!(
            r"C:\nf2772-missing\{}\{}\target.txt を開けません",
            "とても長いフォルダー名_".repeat(4),
            "very_long_segment_without_spaces_".repeat(3)
        );
        for high_contrast in [false, true] {
            let measured = measure_message(&path, 96, high_contrast);
            assert!(
                measured.height > 2 * measured.line_height,
                "前提: パスが 3 行以上に折れない: {measured:?}"
            );
            assert_eq!(capped_text_height(measured), measured.height);
            assert_eq!(
                painted_text(&path, capped_text_height(measured), high_contrast),
                path,
                "空白の無い長い語を含む文言が、測った高さの中で省略された"
            );

            let overflowing = path.repeat(4);
            let measured = measure_message(&overflowing, 96, high_contrast);
            assert!(
                capped_text_height(measured) < measured.height,
                "前提: 上限の行数に届かない"
            );
            let painted = painted_text(&overflowing, capped_text_height(measured), high_contrast);
            // `DT_MODIFYSTRING` が書き戻す省略記号は ASCII の `...`（画面には `…` で出る。実測）。
            assert!(
                painted != overflowing && painted.ends_with("..."),
                "上限を超えた文言の最終行が `…` で終わっていない: {painted}"
            );
        }
    }

    /// **空白の無い長い語（パス）も幅の中で折れる**（#2772）。
    ///
    /// `DT_WORDBREAK` だけだと語は折れず、矩形の右へはみ出して切られる（実測: 幅 276px に
    /// 対し 574px）。`TOAST_TEXT_FORMAT` から `DT_EDITCONTROL` を外すとここが落ちる。
    #[test]
    fn a_long_word_wraps_within_the_text_width() {
        let path = format!(r"C:\very\long\{}.txt を開けません", "a".repeat(120));
        let width = text_width_px(96, true);
        let rect = unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = crate::presentation::theme::typography::create_font(
                crate::presentation::theme::TextStyle::Caption,
                96,
                None,
                None,
            );
            let old = SelectObject(hdc, font.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 0,
            };
            crate::presentation::text_draw::draw_text(
                hdc,
                &path,
                &mut rect,
                TOAST_TEXT_FORMAT | DT_CALCRECT,
            );
            SelectObject(hdc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(hdc);
            rect
        };
        assert!(
            rect.right <= width,
            "長い語が幅 {width} を超えて {} まで伸びた（右端で切られる）",
            rect.right
        );
        assert!(rect.bottom > 0);
    }

    /// **測る側と描く側は同じ書式を使う**（#2772）。
    ///
    /// 窓の高さは `measure_message` の折り返しで決まり、描画は `paint_toast` の折り返しで
    /// 決まる。片方だけ書式が変わると、測った行数と描いた行数がずれて末尾が窓の外へ落ちる
    /// ——測った側のテストは緑のまま。
    #[test]
    fn measuring_and_painting_share_the_text_format() {
        let production = production();
        let measure = fn_body(
            &production,
            "fn measure_message(message: &str, dpi: u32, high_contrast: bool) -> MeasuredText {",
        );
        assert!(measure.contains("TOAST_TEXT_FORMAT | DT_CALCRECT"));
        let paint = fn_body(
            &production,
            "fn paint_toast(hwnd: HWND, state: &ToastState) {",
        );
        assert!(
            paint.contains("TOAST_TEXT_FORMAT | DT_END_ELLIPSIS"),
            "`paint_toast` が `TOAST_TEXT_FORMAT` で描いていない"
        );
        assert!(
            !paint.contains("DT_LEFT | DT_SINGLELINE"),
            "`paint_toast` が文言を単一行で描いている（長い文言の末尾が `…` に化ける）"
        );
    }

    /// **背の高いトーストの上に次のトーストが重ならない**（#2772）。
    ///
    /// 積み上げを「件数 × 固定高」で数えていると、伸びた窓の上半分に次の窓が被る。
    #[test]
    fn a_taller_toast_pushes_the_next_one_up_by_its_height() {
        let parent = OffscreenParent::hidden();
        parent.show();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::error(device_unresponsive("ja")));
        manager.show(ToastOptions::info("short"));
        assert_eq!(manager.active_toasts.len(), 2);
        let rects: Vec<RECT> = manager
            .active_toasts
            .iter()
            .map(|&hwnd| {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rect);
                }
                rect
            })
            .collect();
        let (tall, short) = (rects[0], rects[1]);
        assert!(
            tall.bottom - tall.top > manager.scale(TOAST_HEIGHT),
            "前提: 長い文言の窓が伸びていない: {tall:?}"
        );
        assert_eq!(
            short.bottom - short.top,
            manager.scale(TOAST_HEIGHT),
            "短い文言の窓の高さが変わった"
        );
        assert_eq!(
            tall.top - short.bottom,
            manager.scale(TOAST_SPACING),
            "2 枚目が 1 枚目の実寸の上に積まれていない: tall={tall:?} short={short:?}"
        );
    }

    /// `toast-*` の文言は、**固定の部分だけで上限の行数に掛からない**こと（#2772）。
    ///
    /// トーストは折り返して伸びるので 1 行に収める必要は無くなった（旧
    /// `the_pattern_mark_toasts_fit_on_one_line` は列挙したキーを 1 行で検査していた）。残る
    /// 切れ方は上限の行数だけで、そこに掛かるのは差し込む値（名前・パス）が長いときに限る
    /// ——文言そのものが上限を食い潰していないことを、キーを列挙せず `toast-*` の全キーで見る。
    ///
    /// 範囲は **`toast-*` の 1 行で書かれた値**だけ。字下げした継続行の値と、トーストに出る
    /// `error-*`（`Recoverable` のエラー）は対象外——`error-*` はどれがトーストに出るかを
    /// カタログからは決められない（重要度は `AppError::severity` が決める）。
    ///
    /// 置換（`{…}`）は取り除いて測る。幅はハイコントラスト（グリフのぶん狭い）で、半角 7px の
    /// 保守的な見積もり（`estimated_label_rows`）を使う。
    #[test]
    fn every_toast_message_stays_within_the_line_cap() {
        use crate::presentation::dialogs::layout_constants::estimated_label_rows;

        let width = TOAST_WIDTH - text_left_padding(true) - TOAST_TEXT_RIGHT_PADDING;
        for locale in ["ja", "en"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/i18n")
                .join(locale)
                .join("nextfiler.ftl");
            let catalog = std::fs::read_to_string(&path).expect("カタログを読めない");
            let mut checked = 0;
            for line in catalog.lines() {
                let Some((key, value)) = line.split_once(" = ") else {
                    continue;
                };
                if !key.starts_with("toast-") {
                    continue;
                }
                let mut fixed = String::new();
                let mut depth = 0;
                for c in value.chars() {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ if depth == 0 => fixed.push(c),
                        _ => {}
                    }
                }
                let rows = estimated_label_rows(&fixed, width);
                assert!(
                    rows <= TOAST_MAX_TEXT_LINES,
                    "{locale} の {key} が固定の部分だけで {rows} 行ある（上限 {TOAST_MAX_TEXT_LINES} \
                     行で末尾が `…` に化ける）: {value}"
                );
                checked += 1;
            }
            assert!(
                checked > 100,
                "{locale} の `toast-*` を拾えていない（{checked} 件）"
            );
        }
    }

    #[test]
    fn kind_glyphs_are_all_distinct() {
        for (i, a) in KINDS.iter().enumerate() {
            for b in &KINDS[i + 1..] {
                assert_ne!(a.glyph(), b.glyph());
            }
        }
    }

    /// クラスカーソルが矢印であること（#1746）。
    ///
    /// `hCursor` が NULL だと `DefWindowProc` は `WM_SETCURSOR` で `SetCursor` を呼ばず、この窓へ
    /// 入る直前のカーソル形が残る。トーストは窓の左下に出るので `IDC_SIZEWE` を出すツリー境界帯と
    /// x 範囲が重なりうる。窓を作らずクラスの登録内容を直接読むので、親窓もタイマーも要らない。
    /// 症状そのものは実カーソルを運ぶ実機検証で見る。
    #[test]
    fn toast_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("トーストのクラスが登録されている");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "クラスカーソルが矢印でないと、ツリー境界帯から入ったリサイズカーソルがトースト内に残る"
        );
    }
}
