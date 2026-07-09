//! オーナードロー統一ビュー本体 `ItemListView`（Dolphin の `KItemListView` 相当）。
//!
//! ネイティブ Win32 ListView に代わり、[`ItemModel`](crate::application::item_model::ItemModel)
//! が供給する [`ItemRoles`] を [`Layouter`] の幾何に従って自前で描画するオーナードロー
//! 子ウィンドウ。本フェーズ（#480 Phase C）は **details モードの描画と仮想スクロール**まで
//! を担い、選択管理・実データ配線・既存 ListView との差し替えは後続フェーズで行う。
//!
//! 設計上のポイント:
//! - モデルへの参照のみ保持し（全件 materialize しない）、`WM_PAINT` で
//!   [`Layouter::visible_range`] が返す可視行だけ `ItemModel::data()` を引いて描画する
//!   （仮想スクロール）。
//! - スクロール範囲は「件数 × 行高」をピクセル単位の標準スクロールバーに設定する。
//! - 描画はオフスクリーン互換 DC へ行ってから `BitBlt` で転送する（ダブルバッファリング）。
//! - DPI は `GetDpiForWindow` で取得し、レイアウト・フォントをスケールする。
//! - ダーク/ライトはテーマモードに応じた配色 [`Palette`] を使う。

use crate::application::item_model::{ItemModel, SortRole};
use crate::application::roles_updater::ViewportRange;
use crate::domain::file_system::FileItem;
use crate::presentation::components::specs::{
    DropEffectKind, ListDiff, ListDiffApplied, PendingDrop,
};
use crate::presentation::icon_helper;
use crate::presentation::itemviews::controller::{InputOutcome, ItemListController, NavKey};
use crate::presentation::itemviews::layouter::{Column, ColumnSpec, LayoutMetrics, Layouter};
use crate::presentation::itemviews::selection_manager::SelectionManager;
use crate::presentation::theme::{ColorTokens, Theme, ThemeMode};
use crate::presentation::windows::window_state::{FileOperationController, WindowState};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawFocusRect,
    DrawTextW, EndPaint, FillRect, FillRgn, FrameRect, HFONT, HGDIOBJ, HPEN, IntersectClipRect,
    PAINTSTRUCT, PS_SOLID, Polygon, Polyline, SRCCOPY, ScreenToClient, SelectClipRgn, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ILC_MASK, ILD_TRANSPARENT, ImageList_Create, ImageList_Destroy,
    ImageList_GetIcon, ImageList_ReplaceIcon, NMHDR, SetScrollInfo, SetWindowTheme,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    DragDetect, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_DOWN,
    VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DrawIconEx, GWLP_USERDATA, GetClassNameW, GetClientRect, GetCursorPos,
    GetDlgCtrlID, GetParent, GetWindowLongPtrW, HCURSOR, HICON, HMENU, IDC_ARROW, IDC_NO,
    KillTimer, LoadCursorW, MoveWindow, RegisterClassW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP,
    SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL,
    SIF_PAGE, SIF_POS, SIF_RANGE, SW_HIDE, SW_SHOW, SendMessageW, SetCursor, SetTimer,
    SetWindowLongPtrW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED,
    WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NOTIFY, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_USER,
    WM_VSCROLL, WS_BORDER, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE, WS_VSCROLL, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

// ---- レイアウト定数（96 DPI 基準の論理ピクセル値）----
const ROW_HEIGHT: i32 = 20;
const HEADER_HEIGHT: i32 = 24;
const INDENT_PER_LEVEL: i32 = 16;
/// 小アイコンの一辺。
const ICON_SIZE: i32 = 16;
/// セル内テキストの左右パディング。
const CELL_PADDING: i32 = 4;
/// ソートインジケータ（▲/▼）が列右端で占める予約幅（96 DPI 基準）。三角の底辺幅（8）＋
/// テキストとの余白（4）。アクティブ列はこの分だけテキスト右端を内側へ詰める（#540 Phase 2）。
const SORT_INDICATOR_WIDTH: i32 = 12;
/// チェックボックス glyph の一辺（96 DPI 基準）。
const CHECKBOX_SIZE: i32 = 13;
/// ホイール 1 ノッチあたりにスクロールする行数。
const WHEEL_ROWS_PER_NOTCH: i32 = 3;

/// `WM_LBUTTONDOWN` の wparam に入る修飾キーフラグ（`MK_CONTROL` / `MK_SHIFT`）。
/// カスタムアイコン（クラウド SVG 等）の iIcon オフセット。この値以上の iIcon は
/// システムイメージリストではなく `custom_image_list` の `iIcon - CUSTOM_ICON_BASE`
/// 番目を指す。システムリストの実 index（数千程度）と衝突しない十分大きな値。
const CUSTOM_ICON_BASE: i32 = 1 << 24;

const MK_CONTROL_BIT: usize = 0x0008;
const MK_SHIFT_BIT: usize = 0x0004;

const COL_NAME_WIDTH: i32 = 240;
const COL_SIZE_WIDTH: i32 = 100;
const COL_TYPE_WIDTH: i32 = 120;
const COL_MODIFIED_WIDTH: i32 = 150;

const CLASS_NAME: PCWSTR = w!("NextFilerItemListView");
static CLASS_ONCE: Once = Once::new();

// ---- 親への WM_NOTIFY カスタム通知コード ----
//
// ネイティブ ListView の `LVN_BEGINSCROLL` / `LVN_ENDSCROLL` 相当を、オーナードロー
// ビューが自前で合成して親へ送る。可視範囲ロール解決（[roles_updater]）の
// pause / resume / update_viewport を親（実アプリでは main window, Phase E の検証では
// デモホスト）が駆動するための契約。親は `NMHDR.code` で分岐し、最新の可視範囲は
// [`ItemListView::viewport_range`] で読む。
//
// システムの `NM_*` / `LVN_*` は 0xFFFFFE00 以上の高位コードのため、低位の独自値で衝突しない。
//
// [roles_updater]: crate::application::roles_updater
/// スクロール開始（最初のスクロール操作）。親は新規ロール解決の投入を止める（pause）。
pub const ILVN_SCROLL_BEGIN: u32 = 0x1B00;
/// スクロール停止（一定時間操作なし）。親は現在の可視範囲で再投入する（resume）。
pub const ILVN_SCROLL_END: u32 = 0x1B01;
/// 可視範囲の変化（スクロール中・リサイズ）。親は現在の可視範囲で `update_viewport` する。
pub const ILVN_VIEWPORT_CHANGED: u32 = 0x1B02;
/// ツリーモードでノードが展開されたが子が未ロード。親は [`ItemListView::take_pending_expand`] で
/// ノードハンドルを取り出し、子を取得して [`ItemListView::set_children`] で戻す（遅延 populate）。
pub const ILVN_EXPAND_NEEDED: u32 = 0x1B03;
/// このビューがキーボードフォーカスを得た（`WM_SETFOCUS`）。ネイティブ ListView の `NM_SETFOCUS`
/// 相当。親は通知元の `idFrom` からアクティブペインを切り替え、フォーカス追跡を更新する。
pub const ILVN_GOT_FOCUS: u32 = 0x1B04;
/// フォーカス行が活性化された（List モードのダブルクリック or Enter）。ネイティブ ListView の
/// `NM_DBLCLK` / `NM_RETURN` 相当。親は [`ItemListView::focused_index`] で対象行を読み、
/// フォルダ進入・アーカイブ進入・ファイル実行を行う。
pub const ILVN_ITEM_ACTIVATED: u32 = 0x1B05;
/// Backspace が押された。ネイティブ ListView の `LVN_KEYDOWN`(VK_BACK) 相当。親は検索中なら
/// クエリ末尾を削り、そうでなければ親フォルダーへ移動する。
pub const ILVN_BACKSPACE: u32 = 0x1B06;
/// ツリーモードで選択ノードがユーザー操作（クリック・矢印キー）で変わった。ネイティブ TreeView の
/// `TVN_SELCHANGEDW` 相当。親は [`ItemListView::selected_node`] で対象ノードを読み、
/// `item_map` から VirtualPath を引いてナビゲートする。プログラム的な
/// [`ItemListView::select_node`] では送出しない（ナビのループ防止）。
pub const ILVN_TREE_SELECTION_CHANGED: u32 = 0x1B07;

/// ツリーモードでユーザー操作により展開/折りたたみ状態が変わった (#537)。親はツリー監視 watcher を
/// 現在の展開状態へ再追従させる（折りたたまれたノードの監視を停止する）。
pub const ILVN_TREE_EXPANSION_CHANGED: u32 = 0x1B08;

/// 内部 D&D（#587）。ソースビューでドロップが確定した。親は通知元（`idFrom`）のビューから
/// [`ItemListView::take_pending_drop`] で確定情報（宛先ビュー/座標/操作種別）を引き取り、
/// 選択アイテム群を解決して転送（`submit_transfer`）へ合流する。
pub const ILVN_DROP: u32 = 0x1B09;

/// 列ヘッダーのクリックでソート要求が発生したことを親へ通知する（#540 Phase 2）。
/// 親は [`ItemListView::take_pending_sort`] で確定した `(SortRole, descending)` を引き取り、
/// ソート（PR-1 は同期、PR-2 は背景ジョブ）を駆動する。
pub const ILVN_HEADER_CLICK: u32 = 0x1B0A;

// ---- 内部 D&D のビュー間 private メッセージ（#587）----
//
// ソースビューがマウスキャプチャ中に、カーソル直下の対象ビューへ送る。同一ウィンドウクラスの
// 間でだけ流れるため `WM_USER` 域で衝突しない。`lparam` は対象ビューのクライアント座標
// （`MAKELPARAM(x, y)`）。
/// ドラッグがビュー上を通過中。対象は座標からドロップ先を判定しハイライトを更新する。
const ILVM_DRAG_OVER: u32 = WM_USER + 0x100;
/// ドラッグがビューから外れた / 終了した。対象はハイライトを消去する。
const ILVM_DRAG_LEAVE: u32 = WM_USER + 0x101;

/// 内部 D&D（#587）のドロップ先ハイライト状態。ドラッグがこのビュー上にあるとき設定される。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DropHighlight {
    /// ハイライト無し。
    None,
    /// 表示順 `index` の行（フォルダ / ツリーノード）をドロップ先として強調。
    Row(usize),
    /// ビュー全体（＝現在表示中ディレクトリ）をドロップ先として強調。
    View,
}

/// 外部 D&D（#588）のドロップ先ハイライト／自動スクロールを更新する。外部 `IDropTarget`
/// （[`external_drop_target`](crate::presentation::itemviews::external_drop_target)）が
/// `DragOver` で呼ぶ。内部 D&D と同じ私的メッセージで対象ビューを駆動する。`(x, y)` は対象ビューの
/// クライアント座標。`droppable` はその位置がドロップ可能か（不可でも端の自動スクロールは動かすため、
/// `DragOver` 中は可否に依らず毎回呼ぶ, #590）。
pub fn send_external_drag_over(view: HWND, x: i32, y: i32, droppable: bool) {
    unsafe {
        SendMessageW(
            view,
            ILVM_DRAG_OVER,
            Some(WPARAM(droppable as usize)),
            Some(LPARAM(pack_point(x, y))),
        );
    }
}

/// 外部 D&D（#588）のドロップ先ハイライトを消去する。`DragLeave` / `Drop` 完了時に呼ぶ。
pub fn send_external_drag_leave(view: HWND) {
    unsafe {
        SendMessageW(view, ILVM_DRAG_LEAVE, None, None);
    }
}

/// 内部 D&D（#587）が進行中か（プロセスグローバル）。キーフィルタの Esc ハンドラが「ドラッグ中の
/// Esc はドラッグ中止のみ・終了確認を出さない」を判定するために参照する。UI スレッド単一前提だが
/// 経路をまたぐため `AtomicBool` で持つ。
static DRAG_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 内部 D&D（#587）が進行中か。
pub fn is_drag_in_progress() -> bool {
    DRAG_IN_PROGRESS.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_drag_in_progress(active: bool) {
    DRAG_IN_PROGRESS.store(active, std::sync::atomic::Ordering::Relaxed);
}

/// 内部 D&D 中に表示すべきカーソルのハンドル（プロセスグローバル）。`0` は未設定。ドラッグ中は
/// カーソル下のウィンドウ（ソース／対象どちらでも）が `WM_SETCURSOR` を受けたとき、これを再設定して
/// クラスカーソルへの上書きを防ぐ。`apply_drag_cursor` で更新し、終了/中断時に `0` へ戻す。
static DRAG_CURSOR: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn set_global_drag_cursor(cursor: Option<HCURSOR>) {
    DRAG_CURSOR.store(
        cursor.map_or(0, |c| c.0 as isize),
        std::sync::atomic::Ordering::Relaxed,
    );
}

fn global_drag_cursor() -> Option<HCURSOR> {
    let v = DRAG_CURSOR.load(std::sync::atomic::Ordering::Relaxed);
    if v == 0 {
        None
    } else {
        Some(HCURSOR(v as *mut std::ffi::c_void))
    }
}

thread_local! {
    /// コピー操作用カーソル（矢印＋枠＋「＋」バッジ）のキャッシュ。`0` は未生成。
    static COPY_CURSOR: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// 移動操作用カーソル（矢印＋枠バッジ・記号なし）のキャッシュ。`0` は未生成。ストックの
    /// `IDC_ARROW` はドラッグ中に表示されないため、自作合成カーソルを使う（#587）。
    static MOVE_CURSOR: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// スクロール停止を検出する `SetTimer` の ID。
const SCROLL_END_TIMER_ID: usize = 1;
/// 最後のスクロール操作から `ILVN_SCROLL_END` を送るまでの遅延（ミリ秒）。
const SCROLL_END_DELAY_MS: u32 = 120;
/// ドラッグ中、ビュー端ホバーでの自動スクロール用 `SetTimer` の ID（#590）。
const AUTOSCROLL_TIMER_ID: usize = 2;
/// 自動スクロールの繰り返し間隔（ミリ秒）。
const AUTOSCROLL_INTERVAL_MS: u32 = 80;
/// ドラッグ中、ツリーのフォルダ上ホバーでの自動展開用 `SetTimer` の ID（#590）。
const AUTOEXPAND_TIMER_ID: usize = 3;
/// フォルダ上にドラッグ滞留してから自動展開するまでの遅延（ミリ秒）。
const AUTOEXPAND_DELAY_MS: u32 = 700;

/// ビューの表示モード。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ViewMode {
    /// details 一覧（ヘッダー＋複数列＋チェックボックス）。
    List,
    /// 階層ツリー（ヘッダー無し・名前 1 列・インデント＋展開トグル）。現行の左ペイン TreeView 相当。
    Tree,
}

// ============================================================
// 配色
// ============================================================

/// ダーク/ライトで切り替える描画色一式（`COLORREF` = 0x00BBGGRR）。
#[derive(Clone, Copy)]
struct Palette {
    /// 本体背景。
    bg: COLORREF,
    /// 行テキスト。
    text: COLORREF,
    /// ヘッダー背景。
    header_bg: COLORREF,
    /// ヘッダーテキスト。
    header_text: COLORREF,
    /// 区切り線（ヘッダー下辺・列境界）。
    grid: COLORREF,
    /// 選択行のハイライト背景（フォーカスあり）。Explorer と同じく控えめなグレー面で、
    /// 選択してもテキスト色は [`Palette::text`] のまま変えない。
    sel_bg: COLORREF,
    /// 選択行のハイライト背景（フォーカスなし＝非アクティブペイン）。さらに淡い。
    sel_bg_inactive: COLORREF,
    /// 選択行を縁取る枠線。グレー面だけでは境界が沈むため、Explorer と同様に薄く縁を描く。
    sel_border: COLORREF,
    /// アクセント色。ツリーの選択インジケーターとドロップ先ハイライトに使う。
    accent: COLORREF,
}

impl Palette {
    /// カラートークンからリストビュー配色を導出する。
    fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bg: tokens.layer_fill_default,
            text: tokens.text_primary,
            header_bg: tokens.solid_background_base,
            header_text: tokens.text_primary,
            grid: tokens.divider_stroke_default,
            sel_bg: tokens.selection_fill,
            sel_bg_inactive: tokens.selection_fill_inactive,
            sel_border: tokens.control_stroke_default,
            accent: tokens.accent_fill_default,
        }
    }
}

// ============================================================
// ウィンドウ状態（GWLP_USERDATA に Box で格納）
// ============================================================

/// `ItemListView` の HWND が保持する描画状態。
struct ViewState {
    /// 表示するモデル。ビューが所有するため寿命の心配なく保持でき、全件 materialize せず
    /// `WM_PAINT` で可視範囲だけ `data(index)` を引く（仮想ビュー）。
    model: Option<Box<dyn ItemModel>>,
    /// 幾何計算（件数・ビューポート高・スクロール量を保持）。
    layouter: Layouter,
    /// 選択・フォーカス・チェック状態。
    selection: SelectionManager,
    /// レイアウト定数のスケール後コピー（列定義・行高をビュー側でも参照するため保持）。
    metrics: LayoutMetrics,
    /// 各列のヘッダーラベル（`metrics.columns` と同順・同数）。
    headers: Vec<String>,
    /// 現在のクライアント高（ヘッダー込み, px）。スクロールバーのページ算出に使う。
    viewport_height: i32,
    /// 現在のクライアント幅（px）。ツリーモードで名前列をフル幅に追従させるのに使う。
    client_width: i32,
    /// 現在の DPI。
    dpi: u32,
    /// 配色。
    palette: Palette,
    /// 描画フォント（本ビューが所有・破棄する）。
    font: HFONT,
    /// システムイメージリスト（共有ハンドル。破棄してはいけない）。
    image_list: HIMAGELIST,
    /// カスタムアイコン（クラウドルートの SVG 等）専用の独立イメージリスト。
    /// [`ItemListView::add_custom_icon`] が初回に生成して所有し、描画時は
    /// [`CUSTOM_ICON_BASE`] 以上の iIcon だけをここから引く（それ以外はシステムリスト）。
    /// システムリストの複製（スナップショット）だと、複製後にシェルへ新規登録された
    /// アイコン index が範囲外になり空白描画になるため独立させている（#656 レビュー）。
    /// `WM_DESTROY` で破棄する。
    custom_image_list: Option<HIMAGELIST>,
    /// SVG リソース ID → 登録済みカスタム iIcon のキャッシュ。同じ SVG を再表示のたびに
    /// ラスタライズ・追記してイメージリストが成長しないようにする（#656 レビュー）。
    svg_icon_cache: HashMap<u16, i32>,
    /// 非同期に解決された実アイコン（**安定 ID（source index）** → iIcon, #548）。
    /// 列挙直後はモデルの仮アイコンで描画し、[roles_updater](crate::application::roles_updater)
    /// が解決した値をここへ上書き保持する。差分で表示 index がずれても安定 ID キーなので誤適用
    /// しない。`set_model` でクリアする。
    icon_overrides: HashMap<usize, i32>,
    /// スクロール中か（`ILVN_SCROLL_BEGIN`/`END` の二重送出防止）。
    scrolling: bool,
    /// 表示モード（List / Tree）。
    mode: ViewMode,
    /// ツリーモードで展開され子取得待ちのノードハンドル（[`ItemModel::pending_load`] 由来）。
    /// 親が `ILVN_EXPAND_NEEDED` を受けて [`ItemListView::take_pending_expand`] で取り出す。
    pending_expand: Option<usize>,
    /// ツリーモードで最後に親へ `ILVN_TREE_SELECTION_CHANGED` を送ったときの選択ノードハンドル。
    /// ユーザー操作で選択ノードが変わったときだけ通知するための差分検出に使う。
    /// プログラム的な [`ItemListView::select_node`] でも更新し、直後の重複通知を防ぐ。
    last_selected_node: Option<usize>,
    /// ユーザー操作で展開/折りたたみ状態が変わったことを親へ通知すべきか (#537)。`on_tree_toggle`
    /// で立て、借用解放後に `notify_tree_expansion_changed_if_pending` が `ILVN_TREE_EXPANSION_CHANGED`
    /// を送る。受信側はツリー監視 watcher を展開状態へ再追従（折りたたみで停止）させる。
    pending_expansion_changed: bool,
    /// 内部 D&D（#587）でこのビューがドラッグ元として進行中か。`true` の間はマウスキャプチャを
    /// 保持し、`WM_MOUSEMOVE`/`WM_LBUTTONUP` をドラッグ処理へ回す。
    dragging: bool,
    /// ドラッグ中に最後に `ILVM_DRAG_OVER` を送った対象ビュー（ソース側のみ使用）。対象が変わった
    /// ら旧対象へ `ILVM_DRAG_LEAVE` を送ってハイライトを消すための追跡。
    last_over_view: Option<HWND>,
    /// このビューが受けているドロップ先ハイライト（対象側で設定・描画）。
    drop_highlight: DropHighlight,
    /// ドロップ確定情報（#587）。`WM_LBUTTONUP` で確定し、親が `take_pending_drop` で引き取る。
    pending_drop: Option<PendingDrop>,
    /// 端ホバー自動スクロールの方向（#590）。`-1`＝上 / `+1`＝下 / `0`＝停止。`ILVM_DRAG_OVER`
    /// で更新し、`AUTOSCROLL_TIMER_ID` の発火で 1 行ずつスクロールする。対象側で使う。
    autoscroll_dir: i32,
    /// 自動スクロール発火時にハイライトを再計算するための、最後のドラッグオーバー位置
    /// （クライアント座標）。スクロールで内容が動いてもカーソル直下の行を追従させる。
    drag_over_pt: POINT,
    /// 自動展開タイマーが対象としている折り畳みフォルダの表示インデックス（#590, ツリーのみ）。
    /// `ILVM_DRAG_OVER` で対象が変わるたびタイマーを張り直す。`AUTOEXPAND_TIMER_ID` 発火で展開。
    autoexpand_node: Option<usize>,
    /// 直近のドラッグオーバー位置がドロップ可能だったか（#590）。自動スクロールはドロップ可否に
    /// 依らず動くが、ハイライトは可能なときだけ出すため、スクロール中のハイライト再計算で参照する。
    drag_over_droppable: bool,
    /// 右ボタンドラッグの保留状態（#590）。`WM_RBUTTONDOWN` で `(開始スクリーン座標, 掴んだ行)` を
    /// 立て `SetCapture`、`WM_MOUSEMOVE` で閾値超えなら右ドラッグ開始、`WM_RBUTTONUP` で未移動なら
    /// 通常の右クリック（コンテキストメニュー）へ。`DragDetect` は左ボタン専用のため自前で検出する。
    rdrag: Option<(POINT, usize)>,
    /// 列ヘッダークリックで確定したソート要求（#540 Phase 2）。`(SortRole, descending)`。
    /// `WM_LBUTTONDOWN` がヘッダー上のクリックを検出してトグルを計算し立て、`ILVN_HEADER_CLICK`
    /// 通知後に親が [`ItemListView::take_pending_sort`] で引き取る。
    pending_sort: Option<(SortRole, bool)>,
    /// 最後にユーザーが要求したソート（#540 経路B P2）。背景ソートは完了までモデルの sort 状態を
    /// 更新しないため、トグル判定の基準にモデルでなくこの値を使う（async 完了前の再クリックでも
    /// 昇順/降順を正しく切り替える）。新規一覧（`set_model`）でリセットし、既定（Name 昇順）へ戻す。
    requested_sort: Option<(SortRole, bool)>,
    /// 即時フィルタ（#642）セッション中の選択バックアップ（安定 ID 空間）。フィルタで隠れた選択も
    /// 失わないよう、フィルタ中は「フィルタが無いものとした全選択」を安定 ID で保持し、解除時に
    /// 全件へ復元する。フィルタ無効時は `None`。
    filter_sel_backup: Option<FilterSelBackup>,
}

/// 即時フィルタ中の選択状態を安定 ID で保持するバックアップ（#642）。
#[derive(Default, Clone)]
struct FilterSelBackup {
    selected: Vec<usize>,
    checked: Vec<usize>,
    current: Option<usize>,
    anchor: Option<usize>,
}

impl ViewState {
    /// 行領域の表示可能高（ヘッダーを除いた分, px）。スクロールバーのページサイズ。
    fn rows_viewport_height(&self) -> i32 {
        (self.viewport_height - self.metrics.header_height).max(0)
    }
}

/// 指定 DPI に合わせた details 列定義を作る。
fn build_metrics(dpi: u32) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: scale(HEADER_HEIGHT),
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns: vec![
            ColumnSpec {
                column: Column::Name,
                width: scale(COL_NAME_WIDTH),
                right_aligned: false,
            },
            ColumnSpec {
                column: Column::Size,
                width: scale(COL_SIZE_WIDTH),
                right_aligned: true,
            },
            ColumnSpec {
                column: Column::Type,
                width: scale(COL_TYPE_WIDTH),
                right_aligned: false,
            },
            ColumnSpec {
                column: Column::Modified,
                width: scale(COL_MODIFIED_WIDTH),
                right_aligned: false,
            },
        ],
    }
}

/// ツリーモードの列定義を作る。ヘッダー無し（`header_height = 0`）・名前 1 列のみ。
/// 名前列の幅はクライアント幅へ追従させるため、初期値を入れておき `WM_SIZE` で更新する。
fn build_tree_metrics(dpi: u32) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: 0,
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns: vec![ColumnSpec {
            column: Column::Name,
            width: scale(COL_NAME_WIDTH),
            right_aligned: false,
        }],
    }
}

/// モードに応じた列定義を作る。
fn build_metrics_for(mode: ViewMode, dpi: u32) -> LayoutMetrics {
    match mode {
        ViewMode::List => build_metrics(dpi),
        ViewMode::Tree => build_tree_metrics(dpi),
    }
}

/// ツリーモードのとき、唯一の名前列をクライアント幅へ追従させる（行がフル幅に広がる）。
/// クライアント幅未確定時はスケール後の既定幅を使う。List モードでは何もしない。
fn sync_tree_column_width(state: &mut ViewState) {
    if state.mode != ViewMode::Tree {
        return;
    }
    let width = if state.client_width > 0 {
        state.client_width
    } else {
        COL_NAME_WIDTH * state.dpi as i32 / 96
    };
    if let Some(col) = state.metrics.columns.first_mut() {
        col.width = width;
    }
    state.layouter.set_columns(state.metrics.columns.clone());
}

/// 列のローカライズ済みヘッダーラベル。
fn column_label(column: Column) -> String {
    match column {
        Column::Name => crate::fl!("label-col-name"),
        Column::Size => crate::fl!("label-col-size"),
        Column::Type => crate::fl!("label-col-type"),
        Column::Modified => crate::fl!("label-col-modified"),
    }
}

/// 行データから当該列に表示するテキストを取り出す。
fn cell_text(column: Column, roles: &crate::application::item_model::ItemRoles) -> &str {
    match column {
        Column::Name => &roles.name,
        Column::Size => &roles.size_text,
        Column::Type => &roles.type_text,
        Column::Modified => &roles.modified_text,
    }
}

/// 行 `index` に実際に描くアイコンの iIcon。解決済み override があればそれを、
/// なければモデルの仮アイコン `placeholder` を使う。
fn effective_icon(overrides: &HashMap<usize, i32>, index: usize, placeholder: i32) -> i32 {
    overrides.get(&index).copied().unwrap_or(placeholder)
}

/// ホイール回転量（`GET_WHEEL_DELTA_WPARAM` 相当の符号付き値）から
/// スクロールオフセットの差分（px）を求める。正の delta（奥へ回す）は上方向＝オフセット減。
fn wheel_offset_delta(wheel_delta: i32, row_height: i32) -> i32 {
    // WHEEL_DELTA = 120。1 ノッチで WHEEL_ROWS_PER_NOTCH 行ぶん動かす。
    -(wheel_delta * row_height * WHEEL_ROWS_PER_NOTCH / 120)
}

// ============================================================
// 公開ビュー
// ============================================================

/// `ItemModel` 越しに details 描画する、オーナードロー子ウィンドウ。
pub struct ItemListView {
    handle: HWND,
}

impl ItemListView {
    /// details 一覧モードの子ウィンドウを生成する。`id` は子ウィンドウ ID（`HMENU` 兼用）。
    pub fn new(parent: HWND, id: i32, theme: &Theme) -> Result<Self, windows::core::Error> {
        Self::new_with_mode(parent, id, theme, ViewMode::List)
    }

    /// ツリーモードの子ウィンドウを生成する（ヘッダー無し・名前 1 列・展開トグル）。
    pub fn new_tree(parent: HWND, id: i32, theme: &Theme) -> Result<Self, windows::core::Error> {
        Self::new_with_mode(parent, id, theme, ViewMode::Tree)
    }

    /// 表示モードを指定して子ウィンドウを生成する。
    pub fn new_with_mode(
        parent: HWND,
        id: i32,
        theme: &Theme,
        mode: ViewMode,
    ) -> Result<Self, windows::core::Error> {
        ensure_class_registered();

        let dpi = current_dpi(parent);
        let is_dark = theme.get_current_mode() == ThemeMode::Dark;
        let metrics = build_metrics_for(mode, dpi);
        let headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        let font = create_font(theme, dpi)?;

        let state = Box::new(ViewState {
            model: None,
            layouter: Layouter::new(metrics.clone()),
            selection: SelectionManager::new(),
            metrics,
            headers,
            viewport_height: 0,
            client_width: 0,
            dpi,
            palette: Palette::from_tokens(theme.colors()),
            font,
            image_list: icon_helper::get_system_image_list(true),
            custom_image_list: None,
            svg_icon_cache: HashMap::new(),
            icon_overrides: HashMap::new(),
            scrolling: false,
            mode,
            pending_expand: None,
            last_selected_node: None,
            pending_expansion_changed: false,
            dragging: false,
            last_over_view: None,
            drop_highlight: DropHighlight::None,
            pending_drop: None,
            autoscroll_dir: 0,
            drag_over_pt: POINT { x: 0, y: 0 },
            autoexpand_node: None,
            drag_over_droppable: false,
            rdrag: None,
            pending_sort: None,
            requested_sort: None,
            filter_sel_backup: None,
        });

        // WS_BORDER でリスト外周に枠線を描く（ネイティブ ListView と同じ。2 ペイン時の
        // ペイン境界が背景と同化しないようにするため）。
        let style = WS_CHILD.0 | WS_VISIBLE.0 | WS_VSCROLL.0 | WS_CLIPSIBLINGS.0 | WS_BORDER.0;
        let handle = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(style),
                0,
                0,
                800,
                600,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                Some(Box::into_raw(state) as *const _),
            )?
        };

        // 非クライアントの標準スクロールバーをテーマに追随させる。
        apply_window_dark_mode(handle, is_dark);

        // 外部（Explorer 等）→ Nextfiler ドロップ（#588）を受けるため IDropTarget を登録する。
        // RegisterDragDrop が AddRef で COM オブジェクトを保持するため、ローカルの `target` を
        // drop してよい（WM_DESTROY の RevokeDragDrop で解放される）。OleInitialize 済みの UI
        // スレッドで生成される前提。
        unsafe {
            let target: windows::Win32::System::Ole::IDropTarget =
                super::external_drop_target::ExternalDropTarget::new(handle).into();
            if let Err(e) = windows::Win32::System::Ole::RegisterDragDrop(handle, &target) {
                log::warn!("RegisterDragDrop failed: {:?}", e);
            }
        }

        Ok(Self { handle })
    }

    /// 子ウィンドウハンドル。
    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    /// 表示するモデルを差し替える。ビューがモデルを所有し、描画時に可視行だけ `data()` を引く。
    ///
    /// 新規一覧の表示としてスクロール位置は先頭へ戻す。
    pub fn set_model(&self, model: Box<dyn ItemModel>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let count = model.count();
        state.layouter.set_item_count(count);
        state.layouter.set_scroll_offset(0);
        // 旧一覧で解決した実アイコンは新一覧では無効なので破棄する。
        state.icon_overrides.clear();
        state.last_selected_node = None;
        // 新規一覧はモデルが既定（Name 昇順）。トグル基準もリセットする（#540 経路B P2）。
        state.requested_sort = None;
        // 新規一覧では即時フィルタの選択バックアップも破棄する（#642）。
        state.filter_sel_backup = None;
        state.selection.reset();
        state.selection.set_count(count);
        // List モードは現行 ListView と同じく一覧反映時に先頭行へ選択・フォーカスを作る
        // （pane_controller の set_selected_item(index_to_select) 相当）。
        // Tree モードは既定選択を作らない。ツリーの選択は sync_tree_with_current_path が
        // 「現在パスのノード」を選択して与える。既定で先頭ルート（ユーザーフォルダー等）を選ぶと、
        // クラウド展開等の構造変更時にその無関係なノードへ選択が残って見える (#503 実機指摘 #10)。
        if count > 0 && state.mode != ViewMode::Tree {
            state.selection.select_single(0);
        }
        state.model = Some(model);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ストリーミング列挙のバッチを**到着順のまま末尾へ追記**する (#533)。
    ///
    /// 巨大ディレクトリの逐次表示用。`set_model` と異なりスクロール位置・選択を保持し、
    /// 件数だけ増やして再描画する。ソートは行わない（列挙完了時にモデルを丸ごと作り直す）。
    /// フラットモデルでない場合は何もしない。
    pub fn append_streaming_batch(&self, items: Vec<FileItem>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let count = {
            let Some(flat) = state.model.as_deref_mut().and_then(|m| m.as_flat_mut()) else {
                return;
            };
            flat.append_items(items);
            flat.count()
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 親レイアウトに合わせて位置・サイズを変更する。
    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = MoveWindow(self.handle, x, y, width, height, true);
        }
    }

    /// テーマ（DPI・ダーク/ライト・フォント・言語）を再適用する。
    pub fn apply_theme(&self, theme: &Theme) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let dpi = current_dpi(self.handle);
        let is_dark = theme.get_current_mode() == ThemeMode::Dark;

        // 件数・スクロール量・ビューポート高を保ったまま新しい DPI でレイアウトを作り直す。
        let count = state.model.as_ref().map_or(0, |m| m.count());
        let metrics = build_metrics_for(state.mode, dpi);
        let mut layouter = Layouter::new(metrics.clone());
        layouter.set_item_count(count);
        layouter.set_viewport_height(state.viewport_height);
        layouter.set_scroll_offset(state.layouter.scroll_offset());

        state.headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        state.metrics = metrics;
        state.layouter = layouter;
        state.dpi = dpi;
        state.palette = Palette::from_tokens(theme.colors());
        // ツリーモードは名前列をクライアント幅へ追従させる（DPI 変更で列幅が変わるため）。
        sync_tree_column_width(state);

        if let Ok(font) = create_font(theme, dpi) {
            let old = std::mem::replace(&mut state.font, font);
            unsafe {
                let _ = DeleteObject(old.into());
            }
        }

        apply_window_dark_mode(self.handle, is_dark);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 表示/非表示を切り替える。
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// 再描画を要求する。
    pub fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// 現在スクロールで可視となっている表示順インデックスの半開区間。
    ///
    /// ネイティブ ListView の `LVM_GETTOPINDEX` + `LVM_GETCOUNTPERPAGE` に相当する、
    /// オーナードロービュー用の可視範囲取得。親はスクロール/リサイズ通知を受けたとき
    /// これを読んで [roles_updater](crate::application::roles_updater) の `update_viewport`
    /// に渡す。
    pub fn viewport_range(&self) -> ViewportRange {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return ViewportRange::default();
        };
        let (start, end) = state.layouter.visible_range();
        ViewportRange { start, end }
    }

    /// ツリーモードで展開され子取得待ちのノードハンドルを取り出す（取り出すとクリアする）。
    ///
    /// 親は `ILVN_EXPAND_NEEDED` 通知を受けてこれを呼び、[`Self::node_load_path`] で取得元パスを
    /// 得て子を列挙し、[`Self::set_children`] で戻す（遅延 populate）。
    pub fn take_pending_expand(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_expand.take()
    }

    /// ノードハンドル `node` の子取得に使うパス。[`Self::take_pending_expand`] が返した値を渡す。
    pub fn node_load_path(&self, node: usize) -> Option<PathBuf> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.node_load_path(node))
    }

    /// 遅延取得した子 `children` をノード `node` に取り付けてツリーを更新する。
    ///
    /// 取り付けた子ノードのハンドル列（表示順）を返す。駆動側（`tree_controller`）は返した
    /// ハンドルで node→VirtualPath 対応を登録し、ロール解決ジョブを投入する。
    /// 件数変化に合わせてレイアウタ・選択・スクロールバーを更新し、再描画する。
    pub fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_impl(node, children, false)
    }

    /// [`Self::set_children`] の固定順版（#656）。子を与えた順序のまま取り付け、
    /// 以後もこのノードの子を並べ替えない（クラウドセクション配下の固定配置用）。
    pub fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_impl(node, children, true)
    }

    fn set_children_impl(&self, node: usize, children: Vec<FileItem>, ordered: bool) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        // 子挿入で表示 index がズレても選択を同じノードへ維持する。
        let prev_selected = current_selected_node(state);
        let (handles, count) = {
            let Some(model) = state.model.as_deref_mut() else {
                return Vec::new();
            };
            // ツリーモデルならハンドルを受け取り、フラットモデルなら no-op。
            let handles = match model.as_tree_mut() {
                Some(tree) if ordered => tree.set_node_children_ordered(node, children),
                Some(tree) => tree.set_node_children(node, children),
                None => {
                    model.set_children(node, children);
                    Vec::new()
                }
            };
            (handles, model.count())
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        handles
    }

    // ========================================================
    // ツリーモードの node ハンドル公開 API（#480 Phase G-3 実アプリ配線用）
    //
    // 駆動側（tree_controller）は HTREEITEM の代わりに安定なノードハンドル（アリーナ index）で
    // ツリーを操作する。いずれもツリーモデル以外（List）では空/no-op に縮退する。
    // ========================================================

    /// ルートノードのハンドル列（表示順）。`set_model` 直後に呼び root→VirtualPath を登録する。
    pub fn root_nodes(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.root_nodes())
            .unwrap_or_default()
    }

    /// ノード `node` の直下の子ハンドル列（表示順）。
    pub fn node_children(&self, node: usize) -> Vec<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .map(|t| t.node_children(node))
            .unwrap_or_default()
    }

    /// ノード `node` の表示テキスト（`gdrive://{id}` 等パスと乖離する表示名も保持）。
    pub fn node_text(&self, node: usize) -> Option<String> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_text(node))
    }

    /// ノード `node` が子取得済みか。未ロードのコンテナ展開時に遅延ロードが要る判定に使う
    /// （ネイティブ TreeView の「ダミー子あり」判定の置き換え）。
    pub fn is_node_loaded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_loaded(node))
    }

    /// ノード `node` が現在展開されているか（ツリー監視 #537 の対象収集に使う）。
    pub fn is_node_expanded(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.is_node_expanded(node))
    }

    /// ノード `node` が可視ツリー上に存在するか（全祖先が展開済み。ビューポート可視とは別 #537）。
    pub fn is_node_visible(&self, node: usize) -> bool {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.model.as_deref())
            .and_then(|m| m.as_tree())
            .is_some_and(|t| t.visible_index_of(node).is_some())
    }

    /// 現在ユーザー選択（フォーカス）されているノードハンドル。ネイティブ TreeView の
    /// `get_selected_item` 相当。
    pub fn selected_node(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        let index = state.selection.current()?;
        state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())?
            .node_at_visible(index)
    }

    /// ノード `node` の解決済み実アイコンを反映する（ロール解決完了時に親から呼ぶ）。
    /// 表示順 index ではなく安定なノードハンドルで **モデルへ** 保持するため、展開/折り畳みで
    /// 行が動いても正しいノードへ反映できる。可視なら部分再描画する。
    ///
    /// **View 側の index キー override（`icon_overrides`）は使わない**。ツリーは展開/折り畳みで
    /// 表示順 index が動き、index キーだと別ノードへ誤適用されるため。描画時は `data()` が
    /// モデルの node キー override を畳んで返す。
    pub fn apply_resolved_icon_for_node(&self, node: usize, icon: i32) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let visible_index = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_icon(node, icon);
            tree.visible_index_of(node)
        };
        // 可視行のみ部分再描画。不可視ならアイコンはモデルに保持され、可視化時に描画される。
        if let Some(index) = visible_index {
            invalidate_row(self.handle, state, index);
        }
    }

    /// ノード `node` を展開する（プログラム的展開。`sync_tree_with_current_path` 等から呼ぶ）。
    /// 子取得（populate）は駆動側が別途行うため、ここでは可視状態のみ更新する。
    pub fn expand_node(&self, node: usize) {
        self.set_node_expanded(node, true);
    }

    /// ノード `node` を折り畳む。
    pub fn collapse_node(&self, node: usize) {
        self.set_node_expanded(node, false);
    }

    fn set_node_expanded(&self, node: usize, expanded: bool) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 展開/折り畳みで子の表示 index がズレても選択を同じノードへ維持する。
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.set_node_expanded(node, expanded);
            tree.count()
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ノード `node` を単独選択・フォーカスし、可視へスクロールする（プログラム的選択）。
    /// `ILVN_TREE_SELECTION_CHANGED` は**送出しない**（ナビのループ防止）。`last_selected_node`
    /// を更新し、直後のユーザー操作が同一ノードなら重複通知しないようにする。
    pub fn select_node(&self, node: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(index) = state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())
            .and_then(|t| t.visible_index_of(node))
        else {
            return;
        };
        state.selection.select_single(index);
        state.last_selected_node = Some(node);
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state);
        } else {
            self.invalidate();
        }
    }

    /// 展開済みノード `parent` へ子 `item` を 1 件追加し、そのハンドルを返す（既存子は保持）。
    /// ネイティブ TreeView の単発 `insert_item` 相当（SharePoint サイト/ライブラリの動的追加用）。
    pub fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        let state = (unsafe { state_mut(self.handle) })?;
        let prev_selected = current_selected_node(state);
        let (handle, count) = {
            let tree = state.model.as_deref_mut().and_then(|m| m.as_tree_mut())?;
            let handle = tree.append_child(parent, item)?;
            (handle, tree.count())
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(handle)
    }

    /// ノード `node` を「未展開・未ロード・子なし」へ戻す（クラウドルートの refresh 用）。
    /// ネイティブ TreeView の `delete_children` + ダミー再挿入の置き換え。
    pub fn reset_node_children(&self, node: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.reset_node_children(node);
            tree.count()
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ノード `parent` の子 `child` を取り除く（ツリー差分更新の REMOVED 用 #549）。除去できたら
    /// `true`。子削除で表示 index がズレても選択を同じノードへ維持する。
    pub fn remove_child(&self, parent: usize, child: usize) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let prev_selected = current_selected_node(state);
        let (removed, count) = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return false;
            };
            let removed = tree.remove_child(parent, child);
            (removed, tree.count())
        };
        if !removed {
            return false;
        }
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        true
    }

    /// ノード `parent` の子 `child` の表示元データを `item` へ差し替え、表示位置を再ソートする
    /// （ツリー差分更新の RENAMED 用 #549）。並び替えで表示 index がズレても選択を同じノードへ維持する。
    pub fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let prev_selected = current_selected_node(state);
        let count = {
            let Some(tree) = state.model.as_deref_mut().and_then(|m| m.as_tree_mut()) else {
                return;
            };
            tree.update_child(parent, child, item);
            tree.count()
        };
        state.layouter.set_item_count(count);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// カスタムアイコン（クラウドルートの SVG 等）を専用イメージリストへ追加し、
    /// [`CUSTOM_ICON_BASE`] を加算した iIcon を返す（失敗時は -1）。
    ///
    /// システムイメージリストの複製（スナップショット）は使わない。複製後にシェルへ
    /// 新規登録されたファイル種別アイコンの index が複製の範囲外になり、以後その種別の
    /// 行アイコンが空白描画になるため、カスタム分だけを独立リストに保持し、描画時に
    /// iIcon のオフセットでどちらのリストか判別する（#656 レビュー）。
    pub fn add_custom_icon(&self, icon: HICON) -> i32 {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return -1;
        };
        let list = match state.custom_image_list {
            Some(list) => list,
            None => {
                let created =
                    unsafe { ImageList_Create(ICON_SIZE, ICON_SIZE, ILC_COLOR32 | ILC_MASK, 8, 8) };
                if created.0 == 0 {
                    return -1;
                }
                state.custom_image_list = Some(created);
                created
            }
        };
        let idx = unsafe { ImageList_ReplaceIcon(list, -1, icon) };
        if idx < 0 { -1 } else { CUSTOM_ICON_BASE + idx }
    }

    /// SVG リソースをカスタムアイコンとして登録し、その iIcon を返す（#656）。
    /// 同じリソースはビューごとに 1 回だけラスタライズ・登録し、以後はキャッシュを返す
    /// （cloud:// の再表示やツリー再構築でイメージリストが際限なく成長しないように）。
    /// 失敗時は -1。
    pub fn custom_icon_from_svg(&self, res_id: u16) -> i32 {
        if let Some(state) = (unsafe { state_mut(self.handle) })
            && let Some(&idx) = state.svg_icon_cache.get(&res_id)
        {
            return idx;
        }
        let idx =
            match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(res_id, 16, 16)
            {
                Ok(h_icon) => {
                    let idx = self.add_custom_icon(h_icon);
                    unsafe {
                        let _ = DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            };
        // 成功(iIcon)・失敗(-1)ともキャッシュする。SVG はビルド埋め込みで結果が変わらない
        // ため、失敗リソースを毎回再ラスタライズしないよう -1 も記憶する。
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.svg_icon_cache.insert(res_id, idx);
        }
        idx
    }

    /// 現在可視（スクロール範囲内）なノードハンドル列。ロール解決の対象収集に使う
    /// （ネイティブ TreeView の `viewport::get_visible_handles` 相当）。
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        let Some(tree) = state.model.as_deref().and_then(|m| m.as_tree()) else {
            return Vec::new();
        };
        let (start, end) = state.layouter.visible_range();
        (start..end)
            .filter_map(|i| tree.node_at_visible(i))
            .collect()
    }

    /// 非同期に解決された実アイコンを 1 行へ反映する（解決完了時に親から呼ぶ）。
    ///
    /// ネイティブ ListView の `set_list_view_icon`（`LVM_SETITEMW`）相当。`source_id` は
    /// モデルの安定 ID（[`ItemModel::stable_id`]）で、差分で表示 index がずれても正しい行へ
    /// 反映できる (#548)。override へ保存し、可視範囲のみ走査して該当行を部分再描画する。
    pub fn apply_resolved_icon(&self, source_id: usize, icon: i32) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.icon_overrides.insert(source_id, icon);
        // 可視範囲だけ走査して source_id の現在行を invalidate（O(viewport)）。
        // 不可視ならアイコンは override に保持され、スクロールで可視化時に描画される。
        let (start, end) = state.layouter.visible_range();
        let model = state.model.as_deref();
        for i in start..end {
            if model.and_then(|m| m.stable_id(i)) == Some(source_id) {
                invalidate_row(self.handle, state, i);
                break;
            }
        }
    }

    /// 1 件のファイルシステム差分をモデル・選択・スクロール・解決済みアイコンへ反映する (#548)。
    ///
    /// 全 `set_model` 置換ではなく該当アイテムだけを更新し、スクロール offset と選択（安定 ID
    /// 基準）を保持する。フラットモデル以外（ツリー）や対象不在時は `None` を返す。受信側は戻り値の
    /// 表示位置で `roles_updater` を増分更新する。
    pub fn apply_diff(&self, diff: ListDiff) -> Option<ListDiffApplied> {
        let state = unsafe { state_mut(self.handle) }?;

        // 変更前のハイライト選択・チェック集合・フォーカス・アンカーを **安定 ID** で退避する。
        // 差分で全 index がずれても「同じアイテム」へ追従させる。特にチェック集合（ファイル操作
        // 対象）を index のまま残すと、先頭挿入等でユーザー未選択のファイルへ操作が向くため必須。
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let model_ref = state.model.as_deref();
        let sel_sids = to_sids(state.selection.selected_indices(), model_ref);
        let chk_sids = to_sids(state.selection.checked_indices(), model_ref);
        let cur_sid = state
            .selection
            .current()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let anc_sid = state
            .selection
            .anchor()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));

        // モデルを変更し、`(結果, 解決アイコン override を破棄すべきか)` を得る。model 借用は
        // このブロック内で完結させ、後段の icon_overrides / selection 借用と衝突させない。
        // `old_pos`/`new_pos` は **表示（フィルタ後）インデックス**で返す。`PaneController` がこれを
        // `roles_updater` の表示リスト位置として使うため、フィルタで非表示の項目が前にあっても
        // ずれないよう `visible_index_of`（変更前後）で解決する（非該当は `None`）。フィルタ無効時は
        // 表示 index == order 位置なので従来と同値（#642 レビュー指摘）。
        let (applied, drop_override): (ListDiffApplied, bool) = {
            let flat = state.model.as_deref_mut()?.as_flat_mut()?;
            match diff {
                ListDiff::Insert(item) => {
                    let name = item.name.clone();
                    // 既に同名があれば重複挿入を避け内容更新として扱う（ADDED の重複/競合救済）。
                    if let Some(source_id) = flat.source_id_of(&name) {
                        let old_disp = flat.visible_index_of(source_id);
                        flat.update_item(&name, item)?;
                        let new_disp = flat.visible_index_of(source_id);
                        (
                            ListDiffApplied {
                                old_pos: old_disp,
                                new_pos: new_disp,
                                source_id,
                            },
                            false,
                        )
                    } else {
                        let pos = flat.insert_item(item);
                        // `pos` は `order` 上の位置。フィルタ有効時は表示順 index と食い違うため、
                        // 表示順依存の stable_id ではなく order 直参照で安定 ID を得る（#642）。
                        let source_id = flat.source_id_at_order(pos)?;
                        let new_disp = flat.visible_index_of(source_id);
                        (
                            ListDiffApplied {
                                old_pos: None,
                                new_pos: new_disp,
                                source_id,
                            },
                            false,
                        )
                    }
                }
                ListDiff::Remove(name) => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item(&name)?;
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true, // 削除アイテムの解決済みアイコンを破棄。
                    )
                }
                ListDiff::Update { name, item } => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.update_item(&name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // 内容更新（サイズ/日時）ではアイコンは不変なので override は維持。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        false,
                    )
                }
                ListDiff::Rename { old_name, item } => {
                    let source_id = flat.source_id_of(&old_name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.rename_item(&old_name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // 拡張子が変わるとアイコンが変わり得るため override を破棄し再解決させる。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        true,
                    )
                }
            }
        };

        if drop_override {
            state.icon_overrides.remove(&applied.source_id);
        }

        // 件数を更新。set_item_count は clamp_scroll のみでスクロール offset（px）を保持する。
        let count = state.model.as_deref().map_or(0, |m| m.count());
        state.layouter.set_item_count(count);

        // 退避した安定 ID を新しい表示 index へ再マップし、選択・チェック・フォーカス・アンカーを
        // 「同じアイテム」へ追従させる（削除されたアイテムは visible_index_of=None で自然に脱落）。
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let mut selected = to_idx(&sel_sids);
        let checked = to_idx(&chk_sids);
        let mut current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let mut anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        // 削除でフォーカス中アイテムが消えた場合、選択を失わず隣（削除位置に繰り上がった
        // アイテム、末尾削除なら直前）へ移す (#546)。Remove は old_pos=Some / new_pos=None で
        // 識別する。フル再列挙経路（refresh_pane の SelectionStrategy::Restore）が削除後も
        // 選択を残すのに揃え、差分適用でも同じ操作感にする。複数選択で生存項目が残る場合は
        // それらを維持し、フォーカスだけ隣へ寄せる。
        if let Some(old_pos) = applied.old_pos
            && applied.new_pos.is_none()
            && cur_sid == Some(applied.source_id)
            && let Some(neighbor) = removal_focus_neighbor(old_pos, count)
        {
            current = Some(neighbor);
            if selected.is_empty() {
                selected = vec![neighbor];
            }
            if anchor.is_none() {
                anchor = Some(neighbor);
            }
            // 新しい選択が画面外なら可視範囲へスクロールする（ensure_visible 相当をインライン
            // 展開。state を既に可変借用中のため自己メソッドは呼べない）。
            let offset = state.layouter.offset_to_reveal(neighbor);
            if offset != state.layouter.scroll_offset() {
                state.layouter.set_scroll_offset(offset);
            }
        }

        state
            .selection
            .remap(count, selected, checked, current, anchor);

        update_scrollbar(self.handle, state);
        self.invalidate();
        Some(applied)
    }

    // ========================================================
    // 選択 / フォーカス / チェックの公開 API（#480 Phase G-1）
    //
    // 実アプリ（pane_controller / command_handler / keyboard）が現行ネイティブ ListView の
    // `ListViewOperation` 相当を呼べるよう、`SelectionManager` への操作を公開する。配線は
    // 後続フェーズ（G-2/G-3）で行い、ここでは API のみを足す。意味論は `SelectionManager` の
    // 二系統語彙に従う（selected = ハイライト選択 / checked = チェック集合）。
    // ========================================================

    /// ハイライト選択されている表示順インデックス（昇順）。
    pub fn selected_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.selected_indices())
    }

    /// フォーカス行（現在行）。未確定なら `None`。
    pub fn focused_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.selection.current())
    }

    /// ハイライト選択されている先頭インデックス。ネイティブ ListView の
    /// `get_selected_item_index`（最初の `LVNI_SELECTED`）相当。
    pub fn selected_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.selection.selected_indices().first().copied())
    }

    /// `index` がハイライト選択されているか。
    pub fn is_selected(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_selected(index))
    }

    /// `index` がチェックされているか。ネイティブ ListView の `is_selected`（実体はチェック判定）
    /// 相当。ファイル操作の対象収集（`Pane::get_selected_items`）が使う。
    pub fn is_checked(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_checked(index))
    }

    /// アイテム総数。
    pub fn item_count(&self) -> usize {
        unsafe { state_mut(self.handle) }.map_or(0, |s| s.selection.count())
    }

    /// チェックが 1 つでもあるか。
    pub fn has_any_checked(&self) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.has_any_checked())
    }

    /// チェックされている表示順インデックス（昇順）。
    pub fn checked_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.checked_indices())
    }

    /// `index` 単独をハイライト選択し、フォーカスを置く（他の選択は解除）。
    pub fn set_selected(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.select_single(index);
        self.invalidate();
    }

    /// 全チェック / 全チェック解除（トグルではない）。`..` は常にチェックしない。
    pub fn select_all(&self, select: bool) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_select_all(&mut state.selection, model, select);
        self.invalidate();
    }

    /// `index` のチェックを反転する（選択は伴わない）。`..` は反転しない。
    pub fn toggle_selection(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_toggle_check(&mut state.selection, model, index);
        self.invalidate();
    }

    /// ハイライト選択とフォーカスをすべて解除する（チェックは保持）。
    pub fn clear_selection_and_focus(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.clear_selection();
        self.invalidate();
    }

    /// `index` 単独をハイライト選択・フォーカスから外す（チェックは保持）。
    pub fn remove_selection_and_focus(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.deselect(index);
        self.invalidate();
    }

    /// `index` 行全体が見えるようにスクロールする。
    pub fn ensure_visible(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state); // スクロールバー反映＋再描画
        }
    }

    /// 列定義（モードと現在の DPI に応じた列・幅・ラベル）を作り直して反映する。
    ///
    /// ネイティブ ListView の `set_columns(theme)` 相当。DPI は `state.dpi` を、ラベルは
    /// `column_label`（`fl!`）を使うため引数は不要。ツリーモードは名前列をクライアント幅へ追従させる。
    pub fn set_columns(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let metrics = build_metrics_for(state.mode, state.dpi);
        state.headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        state.layouter.set_columns(metrics.columns.clone());
        state.metrics = metrics;
        sync_tree_column_width(state);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 列ヘッダーのラベルだけを現在のロケールで作り直して再描画する。
    ///
    /// ネイティブ ListView の `update_column_headers(theme)` 相当（ロケール切替時）。列幅・列構成は
    /// 変えない。引数 `theme` はネイティブでも未使用のため取らない。
    pub fn update_column_headers(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.headers = state
            .metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        self.invalidate();
    }

    /// このビューへキーボードフォーカスを移す。
    pub fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    /// 内部 D&D（#587）。クライアント座標 `(x, y)` の行がドロップ可能なフォルダ行なら表示
    /// インデックスを返す（`..` は除外）。ファイル行・余白は `None`（＝現在ディレクトリへのドロップ）。
    pub fn folder_index_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        list_folder_index_at(state, x, y)
    }

    /// 内部 D&D（#587）。クライアント座標 `(x, y)` のツリーノードハンドルを返す（tree モードのみ）。
    pub fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        tree_node_at(state, x, y)
    }

    /// 内部 D&D（#587）。確定したドロップ情報を取り出す（取り出すとクリアする）。
    pub fn take_pending_drop(&self) -> Option<PendingDrop> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_drop.take()
    }

    /// 列ヘッダークリックで確定したソート要求 `(SortRole, descending)` を取り出す（#540 Phase 2）。
    /// 取り出すとクリアする。親（`listview_notify_handler`）が `ILVN_HEADER_CLICK` 受信時に呼ぶ。
    pub fn take_pending_sort(&self) -> Option<(SortRole, bool)> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_sort.take()
    }

    /// 表示順 `index` の安定 ID（フラットモデルは source index）を返す（#540 Phase 2）。
    /// ソート後に `roles_updater` を新しい表示順で再登録する際、各 `RoleItem.index` を
    /// 解決済みアイコン（`icon_overrides`）と同じ安定キーへ揃えるために使う。
    pub fn stable_id(&self, index: usize) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.stable_id(index))
    }

    /// 表示順 `index` のアイテムを複製して返す（#625 単一ソース化）。モデルは HWND userdata の
    /// 背後にあり借用を外へ持ち出せないため、複製を返す。範囲外・モデル未設定なら `None`。
    pub fn item_at(&self, index: usize) -> Option<FileItem> {
        let state = unsafe { state_mut(self.handle) }?;
        state
            .model
            .as_deref()
            .and_then(|m| m.item_at(index))
            .cloned()
    }

    /// 全アイテムを表示順に走査し、各 `(表示 index, 安定 ID, &FileItem)` を `f` へ渡す
    /// （#625 単一ソース化）。全件複製を避けて反復消費（roles 登録・名前解決・件数集計）する
    /// ための入口。`f` 内で再度ビューを触ると `state_mut` の二重借用になるため、roles 登録に
    /// 要る安定 ID（フラットモデルは source index）を引数で渡す。
    pub fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        for i in 0..model.count() {
            if let Some(item) = model.item_at(i) {
                let stable = model.stable_id(i).unwrap_or(i);
                f(i, stable, item);
            }
        }
    }

    /// 表示順を変える共通処理（#540 Phase 2）。スクロール offset を保ち、選択・チェック・フォーカス・
    /// アンカーを **安定 ID** で再マップして「同じアイテム」へ追従させる（[`apply_diff`](Self::apply_diff)
    /// と同じ作法）。`mutate` がモデルの表示順を変える。`mutate` が `false` を返した場合
    /// （フラットモデル以外＝ツリー）は何もしない。
    fn reorder_with_selection<F>(&self, mutate: F)
    where
        F: FnOnce(&mut dyn ItemModel) -> bool,
    {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 変更前の選択状態を安定 ID で退避（並べ替えで全 index がずれるため）。
        let model_ref = state.model.as_deref();
        let to_sids = |idxs: Vec<usize>, m: Option<&dyn ItemModel>| -> Vec<usize> {
            idxs.into_iter()
                .filter_map(|i| m.and_then(|m| m.stable_id(i)))
                .collect()
        };
        let sel_sids = to_sids(state.selection.selected_indices(), model_ref);
        let chk_sids = to_sids(state.selection.checked_indices(), model_ref);
        let cur_sid = state
            .selection
            .current()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));
        let anc_sid = state
            .selection
            .anchor()
            .and_then(|i| model_ref.and_then(|m| m.stable_id(i)));

        // 並べ替えを適用。`mutate` が false（フラットモデル以外）なら何もしない。
        {
            let Some(model) = state.model.as_deref_mut() else {
                return;
            };
            if !mutate(model) {
                return;
            }
        }

        // 退避した安定 ID を新しい表示 index へ再マップする。
        let count = state.model.as_deref().map_or(0, |m| m.count());
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let selected = to_idx(&sel_sids);
        let checked = to_idx(&chk_sids);
        let current = cur_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let anchor = anc_sid.and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        state
            .selection
            .remap(count, selected, checked, current, anchor);

        // 件数は不変だが offset を保ったままスクロールバー・描画を更新する。
        state.layouter.set_item_count(count);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// ソートロールと昇順/降順を **同期で** 適用して表示順を再構築する（#540 Phase 2a）。
    /// 小さい一覧や背景ソートの同期フォールバックで使う。フラットモデル以外では何もしない。
    pub fn set_sort(&self, role: SortRole, descending: bool) {
        self.reorder_with_selection(|model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.set_sort(role, descending);
            true
        });
    }

    /// 背景ソート（#540 Phase 2b 経路B）用に、現在のキーと表示順のスナップショットを取り出す。
    /// フラットモデルのみ `Some`（ツリーは同期ソート）。
    pub fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.sort_snapshot())
    }

    /// 背景ソートが算出した新しい表示順 `order` を適用する（#540 Phase 2b 経路B）。
    /// 選択・スクロールは [`set_sort`](Self::set_sort) と同じく安定 ID で保持する。
    pub fn apply_sorted_order(&self, role: SortRole, descending: bool, order: Vec<usize>) {
        self.reorder_with_selection(move |model| {
            if model.as_flat_mut().is_none() {
                return false;
            }
            model.apply_sorted_order(role, descending, order);
            true
        });
    }

    /// 即時フィルタ（#642）の照合語を適用する。非該当行を隠す。`query` が空 / `None` のとき解除。
    /// フラットモデル以外では何もしない。
    ///
    /// 選択・チェック・フォーカスは**安定 ID 空間のバックアップ**で保持する。`reorder_with_selection`
    /// と違い、フィルタは項目を「隠す」ため `visible_index_of=None` の選択が出る。これを毎回
    /// 落とすと解除時に復元できない（隠した選択が失われる）。そこでフィルタ中は「フィルタが無い
    /// ものとした全選択」を `filter_sel_backup` に安定 ID で保ち、解除時に全件へ復元する。
    pub fn set_filter(&self, query: Option<&str>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // フラットモデルのみ対応（ツリーは何もしない）。
        if state.model.as_deref().and_then(|m| m.as_tree()).is_some() || state.model.is_none() {
            return;
        }

        let entering = query.map(|q| !q.trim().is_empty()).unwrap_or(false);

        // 適用前モデル基準で現在の可視選択を安定 ID 化する。
        let cur = {
            let model = state.model.as_deref();
            let to_sids = |idxs: Vec<usize>| -> Vec<usize> {
                idxs.into_iter()
                    .filter_map(|i| model.and_then(|m| m.stable_id(i)))
                    .collect()
            };
            FilterSelBackup {
                selected: to_sids(state.selection.selected_indices()),
                checked: to_sids(state.selection.checked_indices()),
                current: state
                    .selection
                    .current()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
                anchor: state
                    .selection
                    .anchor()
                    .and_then(|i| model.and_then(|m| m.stable_id(i))),
            }
        };

        // backup = フィルタが無いものとした全選択（安定 ID）。
        // 「前 backup のうち現在不可視のもの（隠れた選択）」＋「現在の可視選択」の和を取る。
        // これで (a) 隠れた選択の保持、(b) フィルタ中の新規選択の保持、(c) 可視項目の選択解除の反映、
        // のすべてを満たす。解除時（entering=false）も同じマージを行い、フィルタ中に新規選択した
        // 項目を取りこぼさない。
        let backup: FilterSelBackup = {
            let prev = state.filter_sel_backup.take().unwrap_or_default();
            let m = state.model.as_deref();
            let merge = |cur_visible: Vec<usize>, prev_all: Vec<usize>| -> Vec<usize> {
                let mut out: Vec<usize> = prev_all
                    .into_iter()
                    .filter(|s| m.and_then(|mm| mm.visible_index_of(*s)).is_none())
                    .collect();
                for s in cur_visible {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                out
            };
            FilterSelBackup {
                selected: merge(cur.selected, prev.selected),
                checked: merge(cur.checked, prev.checked),
                current: cur.current.or(prev.current),
                anchor: cur.anchor.or(prev.anchor),
            }
        };
        // フィルタ継続中のみ backup を保持。解除時は破棄（選択は全件へ復元済みになる）。
        state.filter_sel_backup = entering.then(|| backup.clone());

        // フィルタをモデルへ適用。
        if let Some(flat) = state.model.as_deref_mut().and_then(|m| m.as_flat_mut()) {
            flat.set_filter(query);
        }

        // backup の安定 ID を新しい表示 index へ再マップ（不可視は None で脱落）。解除時は全件が
        // 可視になるため、隠していた選択もここで復元される。
        let count = state.model.as_deref().map_or(0, |m| m.count());
        let m2 = state.model.as_deref();
        let to_idx = |sids: &[usize]| -> Vec<usize> {
            sids.iter()
                .filter_map(|&s| m2.and_then(|m| m.visible_index_of(s)))
                .collect()
        };
        let selected = to_idx(&backup.selected);
        let checked = to_idx(&backup.checked);
        let current = backup
            .current
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));
        let anchor = backup
            .anchor
            .and_then(|s| m2.and_then(|m| m.visible_index_of(s)));

        state
            .selection
            .remap(count, selected, checked, current, anchor);
        state.layouter.set_item_count(count);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 即時フィルタが有効か（#642）。
    pub fn filter_active(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        state.model.as_deref().is_some_and(|m| m.is_filtered())
    }

    /// フィルタを無視した `..` を除く全件数（状態バー「N / M」表示の分母 M, #642）。
    pub fn total_item_count(&self) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        state.model.as_deref().map_or(0, |m| m.total_count())
    }
}

/// アプリ層が依存するプレゼンテーション層ポート [`ListViewOperation`] の本番実装。
///
/// 既存の i32 インデックス語彙とビューの `usize` を境界で変換する。意味論は二系統:
/// `is_selected` は **チェック判定**（ファイル操作の対象集合）へ、
/// `set_selected_item` 等は **ハイライト選択／フォーカス**へ写像する。
impl crate::presentation::components::specs::ListViewOperation for ItemListView {
    fn get_handle(&self) -> HWND {
        self.get_handle()
    }
    fn set_focus(&self) {
        self.set_focus();
    }
    fn invalidate(&self) {
        self.invalidate();
    }
    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        self.resize(x, y, width, height);
    }
    fn set_visible(&self, visible: bool) {
        self.set_visible(visible);
    }
    fn set_columns(&self, _theme: &Theme) {
        // 列定義・ラベルはビューが現在の DPI・ロケールから作るため theme は使わない。
        self.set_columns();
    }
    fn update_column_headers(&self, _theme: &Theme) {
        self.update_column_headers();
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        self.set_model(model);
    }
    fn append_streaming_batch(&self, items: Vec<FileItem>) {
        self.append_streaming_batch(items);
    }
    fn apply_resolved_icon(&self, source_id: usize, icon: i32) {
        self.apply_resolved_icon(source_id, icon);
    }
    fn custom_icon_from_svg(&self, res_id: u16) -> i32 {
        self.custom_icon_from_svg(res_id)
    }
    fn apply_diff(&self, diff: ListDiff) -> Option<ListDiffApplied> {
        self.apply_diff(diff)
    }
    fn viewport_range(&self) -> ViewportRange {
        self.viewport_range()
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        self.selected_index().map(|i| i as i32)
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.selected_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect()
    }
    fn get_focused_item_index(&self) -> Option<i32> {
        self.focused_index().map(|i| i as i32)
    }
    fn ensure_visible(&self, index: i32) {
        if index >= 0 {
            self.ensure_visible(index as usize);
        }
    }
    fn set_selected_item(&self, index: i32) {
        if index >= 0 {
            self.set_selected(index as usize);
        }
    }
    fn get_item_count(&self) -> i32 {
        self.item_count() as i32
    }
    fn is_selected(&self, index: i32) -> bool {
        // ネイティブ LV と同じく、`is_selected` はチェック状態を表す。
        index >= 0 && self.is_checked(index as usize)
    }
    fn toggle_selection(&self, index: i32) {
        if index >= 0 {
            self.toggle_selection(index as usize);
        }
    }
    fn select_all(&self, select: bool) {
        self.select_all(select);
    }
    fn remove_selection_and_focus(&self, index: i32) {
        if index >= 0 {
            self.remove_selection_and_focus(index as usize);
        }
    }
    fn has_any_checked(&self) -> bool {
        self.has_any_checked()
    }
    fn clear_all_selection_and_focus(&self) {
        self.clear_selection_and_focus();
    }
    fn apply_theme(&self, theme: &Theme, _font: HFONT) {
        // フォントはビューが theme から自前生成・破棄するため引数は使わない。
        self.apply_theme(theme);
    }
    fn folder_index_at(&self, x: i32, y: i32) -> Option<usize> {
        self.folder_index_at(x, y)
    }
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        self.take_pending_drop()
    }
    fn take_pending_sort(&self) -> Option<(SortRole, bool)> {
        self.take_pending_sort()
    }
    fn set_sort(&self, role: SortRole, descending: bool) {
        self.set_sort(role, descending);
    }
    fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        self.sort_snapshot()
    }
    fn apply_sorted_order(&self, role: SortRole, descending: bool, order: Vec<usize>) {
        self.apply_sorted_order(role, descending, order);
    }
    fn stable_id(&self, index: usize) -> Option<usize> {
        self.stable_id(index)
    }
    fn item_at(&self, index: usize) -> Option<FileItem> {
        self.item_at(index)
    }
    fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        self.for_each_item(f);
    }
    fn set_filter(&self, query: Option<&str>) {
        self.set_filter(query);
    }
    fn filter_active(&self) -> bool {
        self.filter_active()
    }
    fn total_item_count(&self) -> usize {
        self.total_item_count()
    }
}

/// アプリ層が依存するプレゼンテーション層ポート [`TreeViewOperation`] の本番実装（tree モード）。
///
/// ネイティブ TreeView の HTREEITEM 語彙に代わり、安定なノードハンドル（`TreeItemModel` の
/// アリーナ index）でツリーを駆動する。各メソッドは同名の inherent メソッドへ委譲する。
impl crate::presentation::components::specs::TreeViewOperation for ItemListView {
    fn get_handle(&self) -> HWND {
        self.get_handle()
    }
    fn set_focus(&self) {
        self.set_focus();
    }
    fn invalidate(&self) {
        self.invalidate();
    }
    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        self.resize(x, y, width, height);
    }
    fn set_visible(&self, visible: bool) {
        self.set_visible(visible);
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        self.set_model(model);
    }
    fn root_nodes(&self) -> Vec<usize> {
        self.root_nodes()
    }
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children(node, children)
    }
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_ordered(node, children)
    }
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        self.append_child(parent, item)
    }
    fn remove_child(&self, parent: usize, child: usize) -> bool {
        self.remove_child(parent, child)
    }
    fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        self.update_child(parent, child, item);
    }
    fn node_children(&self, node: usize) -> Vec<usize> {
        self.node_children(node)
    }
    fn node_text(&self, node: usize) -> Option<String> {
        self.node_text(node)
    }
    fn is_node_loaded(&self, node: usize) -> bool {
        self.is_node_loaded(node)
    }
    fn is_node_expanded(&self, node: usize) -> bool {
        self.is_node_expanded(node)
    }
    fn is_node_visible(&self, node: usize) -> bool {
        self.is_node_visible(node)
    }
    fn reset_node_children(&self, node: usize) {
        self.reset_node_children(node);
    }
    fn expand_node(&self, node: usize) {
        self.expand_node(node);
    }
    fn collapse_node(&self, node: usize) {
        self.collapse_node(node);
    }
    fn select_node(&self, node: usize) {
        self.select_node(node);
    }
    fn selected_node(&self) -> Option<usize> {
        self.selected_node()
    }
    fn apply_resolved_icon_for_node(&self, node: usize, icon: i32) {
        self.apply_resolved_icon_for_node(node, icon);
    }
    fn add_custom_icon(&self, icon: HICON) -> i32 {
        self.add_custom_icon(icon)
    }
    fn custom_icon_from_svg(&self, res_id: u16) -> i32 {
        self.custom_icon_from_svg(res_id)
    }
    fn take_pending_expand(&self) -> Option<usize> {
        self.take_pending_expand()
    }
    fn visible_nodes(&self) -> Vec<usize> {
        self.visible_nodes()
    }
    fn viewport_range(&self) -> ViewportRange {
        self.viewport_range()
    }
    fn apply_theme(&self, theme: &Theme, _font: HFONT) {
        self.apply_theme(theme);
    }
    fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        self.node_at(x, y)
    }
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        self.take_pending_drop()
    }
}

impl Drop for ItemListView {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

// ============================================================
// ウィンドウクラス / メッセージ処理
// ============================================================

fn ensure_class_registered() {
    CLASS_ONCE.call_once(|| unsafe {
        let instance =
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
        let wc = windows::Win32::UI::WindowsAndMessaging::WNDCLASSW {
            // ツリーノードのダブルクリック展開を受けるため `CS_DBLCLKS` を付ける。
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            // ウィンドウ端のリサイズカーソルがビュー内へ残らないよう矢印カーソルを設定する。
            hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                None,
                windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            )
            .unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

/// GWLP_USERDATA に格納した `ViewState` への可変参照を取り出す。
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut ViewState> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewState).as_mut() }
}

fn current_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi > 0 { dpi } else { 96 }
}

/// 非クライアント領域（標準スクロールバー）をテーマに追随させる。
/// アイテム行・ヘッダーの配色は `Palette` で自前描画するため、ここはスクロールバー向け。
fn apply_window_dark_mode(hwnd: HWND, is_dark: bool) {
    crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, is_dark);
    let sub_class = if is_dark {
        w!("DarkMode_Explorer")
    } else {
        w!("Explorer")
    };
    unsafe {
        let _ = SetWindowTheme(hwnd, sub_class, PCWSTR::null());
    }
}

/// テーマのフォント設定を指定 DPI でスケールして生成する。
fn create_font(theme: &Theme, dpi: u32) -> Result<HFONT, windows::core::Error> {
    use windows::Win32::Graphics::Gdi::{
        CreateFontW, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY,
        FW_NORMAL,
    };

    let family = theme.font_family.as_deref().unwrap_or("Segoe UI");
    let wide_family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let size = theme.font_size.unwrap_or(11);
    let height = -((size * dpi as i32) / 72);

    unsafe {
        Ok(CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(1), // DEFAULT_QUALITY
            0,
            PCWSTR(wide_family.as_ptr()),
        ))
    }
}

/// 件数 × 行高に基づき縦スクロールバーの範囲・ページ・位置を設定する。
fn update_scrollbar(hwnd: HWND, state: &ViewState) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: state.layouter.content_height(),
        nPage: state.rows_viewport_height() as u32,
        nPos: state.layouter.scroll_offset(),
        nTrackPos: 0,
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
}

unsafe extern "system" fn wnd_proc(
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
            WM_ERASEBKGND => LRESULT(1), // 全面を WM_PAINT で塗るのでちらつき防止に何もしない
            WM_PAINT => {
                if let Some(state) = state_mut(hwnd) {
                    paint(hwnd, state);
                } else {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(state) = state_mut(hwnd) {
                    let width = (lparam.0 & 0xFFFF) as i32;
                    let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    state.viewport_height = height;
                    state.client_width = width;
                    state.layouter.set_viewport_height(height);
                    // ツリーモードは名前列をクライアント幅へ追従させる。
                    sync_tree_column_width(state);
                    update_scrollbar(hwnd, state);
                }
                // リサイズで可視範囲が変わる。スクロールではないので scrolling は触らない。
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_VSCROLL => {
                if let Some(state) = state_mut(hwnd) {
                    handle_vscroll(hwnd, state, (wparam.0 & 0xFFFF) as u32);
                }
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if let Some(state) = state_mut(hwnd) {
                    let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    let row_h = state.metrics.row_height;
                    let new_offset =
                        state.layouter.scroll_offset() + wheel_offset_delta(wheel_delta, row_h);
                    state.layouter.set_scroll_offset(new_offset);
                    sync_scroll_pos(hwnd, state);
                }
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SCROLL_END_TIMER_ID => {
                on_scroll_end(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == AUTOSCROLL_TIMER_ID => {
                on_autoscroll_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == AUTOEXPAND_TIMER_ID => {
                on_autoexpand_tick(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                // 内部 D&D（#587）進行中のみドラッグ追従。それ以外は既定処理。
                if state_mut(hwnd).is_some_and(|s| s.dragging) {
                    on_drag_move(hwnd, wparam.0);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.rdrag.is_some()) {
                    // 右ボタンドラッグ（#590）: 閾値超えの移動で右ドラッグを開始する。
                    maybe_begin_right_drag(hwnd);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_LBUTTONUP => {
                if state_mut(hwnd).is_some_and(|s| s.dragging) {
                    finish_drag(hwnd, wparam.0);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_SETCURSOR => {
                // 内部 D&D 中は、ソース／対象どちらのビューが受けても（クラスカーソルへ戻されないよう）
                // グローバルなドラッグカーソルを再設定する。それ以外は既定処理に委ねる。
                if is_drag_in_progress()
                    && let Some(cursor) = global_drag_cursor()
                {
                    SetCursor(Some(cursor));
                    LRESULT(1)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_CAPTURECHANGED => {
                // キャプチャを失ったらドラッグを安全に中断する（ハイライト消去・カーソル復帰）。
                // 右ボタンドラッグの保留中なら破棄する（#590）。
                if let Some(state) = state_mut(hwnd) {
                    state.rdrag = None;
                }
                cancel_drag(hwnd);
                LRESULT(0)
            }
            m if m == ILVM_DRAG_OVER => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // wparam ＝ ドロップ可否（1 で可）。可否に依らず自動スクロールは動かす。
                on_drag_over_target(hwnd, x, y, wparam.0 != 0);
                LRESULT(0)
            }
            m if m == ILVM_DRAG_LEAVE => {
                // 自動スクロール・自動展開タイマーを止め、ハイライトを消す（対象から離脱・ドロップ確定）。
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOEXPAND_TIMER_ID);
                if let Some(state) = state_mut(hwnd) {
                    state.autoscroll_dir = 0;
                    state.autoexpand_node = None;
                    if state.drop_highlight != DropHighlight::None {
                        state.drop_highlight = DropHighlight::None;
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // ホイールスクロール・キー入力を受けられるようフォーカスを得る。
                let _ = SetFocus(Some(hwnd));
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // 列ヘッダー上のクリックはソート要求（#540 Phase 2）。トグルを計算して保留に立て、
                // 借用を手放してから親へ通知する。行のクリック処理（選択変更・D&D）には進めない。
                if header_click_to_pending_sort(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // 内部 D&D（#587）: 行上で押されたら DragDetect で閾値超えの移動を待つ。閾値を
                // 超えたら通常クリック（選択変更）を行わずにドラッグを開始し、複数選択を保持する。
                let grabbed = state_mut(hwnd).and_then(|s| drag_candidate_index(s, x, y));
                if let Some(grabbed) = grabbed {
                    let mut pt = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut pt);
                    if DragDetect(hwnd, pt).as_bool() {
                        // ペイロードを確定（未チェックなら掴んだ行を単独選択）してから分岐する。
                        if let Some(state) = state_mut(hwnd)
                            && !state.selection.has_any_checked()
                        {
                            state.selection.select_single(grabbed);
                        }
                        // 転送ソースにできない項目はドラッグを開始しない（#656）:
                        // - 実体（バイトストリーム）を持たない合成コンテナ（クラウドセクションの
                        //   サービスルート・SharePoint サイトノード・OneDrive プレースホルダー）
                        // - ドライブルート（C:\ 等。Explorer 同様コピー/移動不可）
                        // 実フォルダー・ファイルは従来どおり掴める。
                        let is_undraggable = state_mut(hwnd).is_some_and(|s| {
                            s.model
                                .as_deref()
                                .and_then(|m| m.item_at(grabbed))
                                .is_some_and(|it| {
                                    crate::presentation::utils::is_synthetic_container_path(
                                        &it.path.to_string_lossy(),
                                    ) || (it.path.is_absolute() && it.path.parent().is_none())
                                })
                        });
                        if is_undraggable {
                            // select_single で選択が変わっているため、行ハイライトを再描画してから
                            // 抜ける（この分岐は begin_drag/handle_click と違い再描画を経ない）。
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                            return LRESULT(0);
                        }
                        // ローカルは CF_HDROP、非ローカル（クラウド/アーカイブ）は遅延レンダリングの
                        // 独自 IDataObject で OLE ドラッグ（外部/内部とも OS が振り分け, #597）。いずれも
                        // 作れない場合のみ手動内部 D&D へフォールバックする。
                        if !try_begin_external_drag(hwnd, false) {
                            begin_drag(hwnd, grabbed);
                        }
                        return LRESULT(0);
                    }
                }
                if let Some(state) = state_mut(hwnd) {
                    let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                    let shift = wparam.0 & MK_SHIFT_BIT != 0;
                    handle_click(hwnd, state, x, y, ctrl, shift);
                }
                // 借用を手放してからツリー展開要求（遅延 populate）を親へ通知する。
                notify_expand_if_pending(hwnd);
                // 展開/折りたたみ状態が変わったらツリー監視の再追従を親へ通知する (#537)。
                notify_tree_expansion_changed_if_pending(hwnd);
                // ツリーモードで選択ノードが変わったら親へ通知（ナビゲーション駆動）。
                notify_tree_select_if_changed(hwnd);
                // クリック（Shift 範囲選択等）でフォーカス追従スクロールが起き得るため通知。
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                // ネイティブ ListView の NM_SETFOCUS 相当。親がアクティブペイン切替に使う。
                // 即時フィルタ中（#642）で可視のフォーカス行が無ければ先頭可視行を選ぶ
                // （フィルタ前のフォーカス行が隠れているケースの起点作り）。
                if let Some(state) = state_mut(hwnd) {
                    ensure_filter_focus(state);
                }
                // 選択ハイライトをアクティブ色へ描き直す。
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                notify_focus_gained(hwnd);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                // フォーカスを失ったら選択ハイライトを非アクティブ色（淡色）へ描き直す。
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // 右ボタンドラッグ（#590）: ドラッグ候補行で押されたら保留状態にして移動を待つ
                // （DragDetect は左ボタン専用のため自前で閾値検出する）。閾値未満のまま離されたら
                // 通常の右クリック（コンテキストメニュー）へ落とす（WM_RBUTTONUP で処理）。
                let grabbed = state_mut(hwnd).and_then(|s| drag_candidate_index(s, x, y));
                if let Some(grabbed) = grabbed {
                    let mut start = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut start);
                    if let Some(state) = state_mut(hwnd) {
                        state.rdrag = Some((start, grabbed));
                    }
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                // ドラッグ候補でない（余白/チェックボックス/展開glyph/..）: 従来どおり選択＋
                // DefWindowProc で WM_CONTEXTMENU を親へ発生させる。
                if let Some(state) = state_mut(hwnd)
                    && let Some(index) = state.layouter.hit_test(x, y)
                {
                    state.selection.select_single(index);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_RBUTTONUP => {
                // 右ボタンドラッグの保留が閾値未満のまま離された＝通常の右クリック。キャプチャを解放し、
                // カーソル下を単独選択してコンテキストメニュー（WM_CONTEXTMENU）を手動発火する
                // （保留中はキャプチャで WM_RBUTTONUP を受けており、DefWindowProc では出ないため）。
                let pending = state_mut(hwnd).and_then(|s| s.rdrag.take());
                if let Some((_start, grabbed)) = pending {
                    let _ = ReleaseCapture();
                    if let Some(state) = state_mut(hwnd) {
                        state.selection.select_single(grabbed);
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                    notify_tree_select_if_changed(hwnd);
                    let mut screen = POINT::default();
                    let _ = GetCursorPos(&mut screen);
                    SendMessageW(
                        hwnd,
                        WM_CONTEXTMENU,
                        Some(WPARAM(hwnd.0 as usize)),
                        Some(LPARAM(pack_point(screen.x, screen.y))),
                    );
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDBLCLK => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // 列ヘッダー上のダブルクリック（同一列の素早い再クリック）は活性化（ファイルを開く）
                // ではなくソートトグルとして扱う。これで高速/低速の再クリックが同じ挙動になる（#540 P2）。
                if header_click_to_pending_sort(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                let is_list = state_mut(hwnd).is_some_and(|s| s.mode == ViewMode::List);
                if let Some(state) = state_mut(hwnd) {
                    handle_dblclick(hwnd, state, x, y);
                }
                notify_expand_if_pending(hwnd);
                notify_tree_expansion_changed_if_pending(hwnd);
                notify_tree_select_if_changed(hwnd);
                notify_viewport_changed(hwnd);
                // List モードのダブルクリックは行の活性化（フォルダ進入・実行）を親へ通知する。
                if is_list {
                    notify_activated(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                // 内部 D&D（#587）中の Esc はドラッグを中断する。
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| s.dragging) {
                    let _ = ReleaseCapture();
                    cancel_drag(hwnd);
                    return LRESULT(0);
                }
                // Enter / Backspace は選択状態を変えず、親へ活性化 / 上移動として通知する
                // （ネイティブ LV の NM_RETURN / LVN_KEYDOWN(VK_BACK) 相当）。
                if vk == VK_RETURN.0 {
                    notify_activated(hwnd);
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 {
                    notify_backspace(hwnd);
                    return LRESULT(0);
                }
                if let Some(state) = state_mut(hwnd) {
                    handle_keydown(hwnd, state, vk);
                }
                // 借用を手放してからツリー展開要求（遅延 populate）を親へ通知する。
                notify_expand_if_pending(hwnd);
                // 展開/折りたたみ状態が変わったらツリー監視の再追従を親へ通知する (#537)。
                notify_tree_expansion_changed_if_pending(hwnd);
                // 矢印キーでの選択ノード移動を親へ通知（ナビゲーション駆動）。
                notify_tree_select_if_changed(hwnd);
                // 矢印・PageUp/Down 等でスクロールし可視範囲が変わり得るため通知。
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), SCROLL_END_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOEXPAND_TIMER_ID);
                // 外部ドロップ（#588）の IDropTarget 登録を解除する（new_with_mode と対称）。
                let _ = windows::Win32::System::Ole::RevokeDragDrop(hwnd);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let state = Box::from_raw(ptr);
                    let _ = DeleteObject(state.font.into());
                    // image_list（システム共有）は破棄しない。自前生成の custom_image_list のみ破棄する。
                    if let Some(list) = state.custom_image_list {
                        let _ = ImageList_Destroy(Some(list));
                    }
                    drop(state);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// WM_VSCROLL のコマンドを処理してスクロール位置を更新する。
fn handle_vscroll(hwnd: HWND, state: &mut ViewState, command: u32) {
    let mut si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        ..Default::default()
    };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetScrollInfo(hwnd, SB_VERT, &mut si);
    }
    let row_h = state.metrics.row_height;
    let page = state.rows_viewport_height();
    let pos = si.nPos;
    let cmd = command as i32;
    let new_pos = if cmd == SB_TOP.0 {
        0
    } else if cmd == SB_BOTTOM.0 {
        state.layouter.max_scroll_offset()
    } else if cmd == SB_LINEUP.0 {
        pos - row_h
    } else if cmd == SB_LINEDOWN.0 {
        pos + row_h
    } else if cmd == SB_PAGEUP.0 {
        pos - page
    } else if cmd == SB_PAGEDOWN.0 {
        pos + page
    } else if cmd == SB_THUMBTRACK.0 || cmd == SB_THUMBPOSITION.0 {
        si.nTrackPos
    } else {
        pos
    };
    state.layouter.set_scroll_offset(new_pos);
    sync_scroll_pos(hwnd, state);
}

/// 即時フィルタ中（#642）にフォーカスが入った際、可視のフォーカス行が無ければ起点を作る。
///
/// フィルタ前のフォーカス行が隠れると `current` が `None` になり、リストへフォーカスを移しても
/// 強調表示・矢印移動の起点が無くなる。可視の既存選択があればそこへフォーカスを寄せ、無ければ
/// 先頭の可視行（`..` は避ける）を単独選択してフォーカスする。フィルタ無効時・既にフォーカス行が
/// あるとき・空一覧では何もしない（通常操作には干渉しない）。
fn ensure_filter_focus(state: &mut ViewState) {
    // model 借用を閉じたブロック内で対象行を決め、所有値だけ取り出す（後段で selection を可変借用）。
    let target: Option<(usize, bool)> = {
        let Some(model) = state.model.as_deref() else {
            return;
        };
        if !model.is_filtered() || state.selection.current().is_some() {
            return;
        }
        let count = model.count();
        if count == 0 {
            return;
        }
        if let Some(first_sel) = state.selection.selected_indices().first().copied() {
            // 可視の既存選択へフォーカスのみ寄せる（選択は変えない）。
            Some((first_sel, false))
        } else {
            // 可視選択が無い: 先頭の可視行（`..` 以外を優先）を単独選択＋フォーカス。
            let idx = (0..count)
                .find(|&i| {
                    model
                        .item_at(i)
                        .map(|it| it.file_type != crate::domain::file_system::FileType::ParentDir)
                        .unwrap_or(false)
                })
                .unwrap_or(0);
            Some((idx, true))
        }
    };
    if let Some((idx, single)) = target {
        if single {
            state.selection.select_single(idx);
        } else {
            state.selection.set_focus(idx);
        }
        let offset = state.layouter.offset_to_reveal(idx);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
        }
    }
}

/// 現在ハイライト選択中のノードハンドル（ツリーモードのみ。フラット/未選択は `None`）。
fn current_selected_node(state: &ViewState) -> Option<usize> {
    let idx = state.selection.current()?;
    state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.node_at_visible(idx))
}

/// 構造変更（子追加・展開・折り畳み）後に、変更前の選択ノードを新しい表示 index へ追従させる。
/// ツリーは index で選択を保持するため、子の挿入で index がズレると別ノードを選択してしまうのを
/// 防ぐ（ネイティブ TreeView の HTREEITEM 安定選択の代替）。変更後に不可視なら据え置く。
fn restore_selection_to_node(state: &mut ViewState, node: Option<usize>) {
    let Some(node) = node else {
        return;
    };
    if let Some(idx) = state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.visible_index_of(node))
    {
        state.selection.select_single(idx);
    }
}

/// 行 `index` の領域だけを `InvalidateRect` して部分再描画する（不可視なら Win32 がクリップ）。
/// アイコン解決反映（List の index キー / Tree の node キー）から共用する。
fn invalidate_row(hwnd: HWND, state: &ViewState, index: usize) {
    let Some(rect) = state.layouter.row_rect(index) else {
        return;
    };
    let header_h = state.metrics.header_height;
    let top = rect.y.max(header_h);
    let bottom = rect.y + rect.height;
    if bottom <= top {
        return;
    }
    let invalid = RECT {
        left: 0,
        top,
        right: rect.width,
        bottom,
    };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), Some(&invalid), false);
    }
}

/// レイアウタの現在位置をスクロールバーへ反映し、再描画する。
fn sync_scroll_pos(hwnd: HWND, state: &ViewState) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        nPos: state.layouter.scroll_offset(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

// ============================================================
// 親への可視範囲通知（ロール解決の pause/resume/update_viewport 起動点）
// ============================================================
//
// いずれの関数も親への `SendMessage` の前に `ViewState` の借用を必ず手放す。親ハンドラが
// `viewport_range()` / `apply_resolved_icon()` を呼んで子の `ViewState` を再借用しても、
// 二重 `&mut` にならないようにするため。

/// 親ウィンドウへ `WM_NOTIFY` でカスタム通知コードを送る。`ViewState` は触らない。
/// クライアント座標 `(x, y)` が列ヘッダー上なら、クリック列からソート要求を計算して
/// `state.pending_sort` に立て `true` を返す（#540 Phase 2）。同一列の再クリックは昇順/降順を
/// トグルし、別列は昇順から始める。List モード（ヘッダー有り）以外・ヘッダー外なら `false`。
fn header_click_to_pending_sort(hwnd: HWND, x: i32, y: i32) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    let header_h = state.metrics.header_height;
    // ヘッダーが無い（ツリーモード）か、ヘッダー帯の外なら対象外。
    if header_h <= 0 || y < 0 || y >= header_h {
        return false;
    }
    let Some(col_index) = state.layouter.hit_test_column(x) else {
        return false;
    };
    let Some(spec) = state.metrics.columns.get(col_index) else {
        return false;
    };
    let role = spec.column.sort_role();
    // トグル判定の基準は「最後にユーザーが要求したソート」。背景ソート（#540 経路B）は完了まで
    // モデルの sort 状態を更新しないため、モデルだけを見ると未完了の async 要求中に再クリックしても
    // 方向が切り替わらない（P2）。`requested_sort` を優先し、無ければモデルの現在値を使う。
    let (cur_role, cur_desc) = state.requested_sort.unwrap_or_else(|| {
        state
            .model
            .as_deref()
            .map(|m| (m.sort_role(), m.descending()))
            .unwrap_or((SortRole::default(), false))
    });
    let descending = role == cur_role && !cur_desc;
    state.pending_sort = Some((role, descending));
    // 次回のトグル基準として要求済みソートを記録する（async 完了前でも正しくトグルさせる）。
    state.requested_sort = Some((role, descending));
    true
}

fn notify_parent(hwnd: HWND, ctrl_id: i32, code: u32) {
    let parent = match unsafe { GetParent(hwnd) } {
        Ok(p) => p,
        Err(_) => return,
    };
    let mut nmhdr = NMHDR {
        hwndFrom: hwnd,
        idFrom: ctrl_id as usize,
        code,
    };
    unsafe {
        SendMessageW(
            parent,
            WM_NOTIFY,
            Some(WPARAM(ctrl_id as usize)),
            Some(LPARAM(&mut nmhdr as *mut _ as isize)),
        );
    }
}

/// 子ウィンドウ ID（親への `WM_NOTIFY` の `idFrom`）。ネイティブコントロールの `GetDlgCtrlID`
/// と同じく、`close_tab` のペイン再採番（`SetWindowLongPtrW(GWLP_ID)`）にも追従するよう毎回読む。
fn ctrl_id_of(hwnd: HWND) -> i32 {
    unsafe { GetDlgCtrlID(hwnd) }
}

/// スクロール操作時に呼ぶ。初回は `ILVN_SCROLL_BEGIN`、毎回タイマー再設定＋`ILVN_VIEWPORT_CHANGED`。
fn on_scroll_activity(hwnd: HWND) {
    let begin = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let begin = !state.scrolling;
        state.scrolling = true;
        begin
    };
    // 借用を手放してから副作用（タイマー設定・親通知）を行う。
    unsafe {
        SetTimer(Some(hwnd), SCROLL_END_TIMER_ID, SCROLL_END_DELAY_MS, None);
    }
    let ctrl_id = ctrl_id_of(hwnd);
    if begin {
        notify_parent(hwnd, ctrl_id, ILVN_SCROLL_BEGIN);
    }
    notify_parent(hwnd, ctrl_id, ILVN_VIEWPORT_CHANGED);
}

/// スクロール停止タイマー発火時に呼ぶ。`ILVN_SCROLL_END` を送る。
fn on_scroll_end(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), SCROLL_END_TIMER_ID) };
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.scrolling {
            return;
        }
        state.scrolling = false;
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_SCROLL_END);
}

/// 可視範囲が変わったこと（リサイズ等のスクロール外要因）を親へ通知する。
fn notify_viewport_changed(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_VIEWPORT_CHANGED);
}

/// フォーカス獲得（`WM_SETFOCUS`）を親へ通知する。
fn notify_focus_gained(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GOT_FOCUS);
}

/// フォーカス行の活性化（List のダブルクリック / Enter）を親へ通知する。
fn notify_activated(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_ITEM_ACTIVATED);
}

/// Backspace 押下を親へ通知する。
fn notify_backspace(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_BACKSPACE);
}

// ============================================================
// 入力処理（クリック・キーボード → 選択状態）
// ============================================================

/// 左クリックを選択操作へ変換する。チェックボックス領域・行・余白を判別する。
fn handle_click(hwnd: HWND, state: &mut ViewState, x: i32, y: i32, ctrl: bool, shift: bool) {
    // ツリーモード: 展開トグル領域なら展開/折り畳み、それ以外は単独選択（複数選択しない）。
    if state.mode == ViewMode::Tree {
        match state.layouter.hit_test(x, y) {
            Some(index) => {
                if click_in_expander(state, index, x, y) {
                    // 展開トグル glyph のクリックは選択（ナビ）を変えずに展開のみ行う。
                    on_tree_toggle(hwnd, state, index, false);
                } else if let Some(model) = state.model.as_deref() {
                    let outcome = ItemListController::on_row_click(
                        &mut state.selection,
                        model,
                        index,
                        false,
                        false,
                    );
                    apply_outcome(hwnd, state, outcome);
                }
            }
            None => {
                let outcome = ItemListController::on_empty_click(&mut state.selection);
                apply_outcome(hwnd, state, outcome);
            }
        }
        return;
    }

    let outcome = match state.layouter.hit_test(x, y) {
        Some(index) => {
            let Some(model) = state.model.as_deref() else {
                return;
            };
            if click_in_checkbox(state, index, x, y) {
                ItemListController::on_checkbox_click(&mut state.selection, model, index)
            } else {
                ItemListController::on_row_click(&mut state.selection, model, index, ctrl, shift)
            }
        }
        None => ItemListController::on_empty_click(&mut state.selection),
    };
    apply_outcome(hwnd, state, outcome);
}

/// クリック座標が行 `index` のチェックボックス glyph 内かを返す。
fn click_in_checkbox(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(row_rect) = state.layouter.row_rect(index) else {
        return false;
    };
    let level = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .map_or(0, |r| r.level);
    let indent = state.layouter.indent_x(level);
    let cb = checkbox_rect(state, 0, row_rect.y, row_rect.height, indent);
    x >= cb.left && x < cb.right && y >= cb.top && y < cb.bottom
}

/// ツリーモードで、クリック座標が行 `index` の展開トグル glyph 内かを返す。
/// 展開不可（ファイル）ノードでは常に `false`。
fn click_in_expander(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(row_rect) = state.layouter.row_rect(index) else {
        return false;
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    if !roles.expandable {
        return false;
    }
    let indent = state.layouter.indent_x(roles.level);
    let g = checkbox_rect(state, 0, row_rect.y, row_rect.height, indent);
    x >= g.left && x < g.right && y >= g.top && y < g.bottom
}

/// ツリーモードのダブルクリック。展開可能ノードのラベル/アイコン領域なら展開/折り畳みをトグルする。
///
/// トグル glyph 上のダブルクリックは除外する。glyph 上は先行する `WM_LBUTTONDOWN`
/// （[`handle_click`]→[`on_tree_toggle`]）が既に 1 回トグルしており、ここで再トグルすると
/// 「開いてすぐ閉じる」になってしまうため。
fn handle_dblclick(hwnd: HWND, state: &mut ViewState, x: i32, y: i32) {
    if state.mode != ViewMode::Tree {
        return;
    }
    let Some(index) = state.layouter.hit_test(x, y) else {
        return;
    };
    if click_in_expander(state, index, x, y) {
        return;
    }
    let expandable = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .is_some_and(|r| r.expandable);
    if expandable {
        // ラベルのダブルクリック: 直前の単一クリックで当該行は選択済み。
        on_tree_toggle(hwnd, state, index, true);
    }
}

/// ツリーモードでノード `index` の展開状態をトグルする。件数変化に伴いレイアウタ・選択件数・
/// スクロールバーを更新する。展開で子が未ロードなら `pending_expand` を立てる（親への
/// `ILVN_EXPAND_NEEDED` 通知は借用を手放した後に [`notify_expand_if_pending`] が行う）。
///
/// `select` が true のときだけトグル行を単独選択する。展開トグル glyph のクリックは
/// `select = false` とし、ネイティブ TreeView と同じく選択（＝ナビゲーション）を変えない。
/// ←/→ キーやラベルのダブルクリックは既に当該ノードが選択済みのため `select = true`。
fn on_tree_toggle(hwnd: HWND, state: &mut ViewState, index: usize, select: bool) {
    // 構造変更で表示 index がズレても選択を同じノードへ維持するため、変更前の選択ノードを保存する。
    // 選択は index で保持しているため、選択中ノードより上を展開すると挿入された子に同じ index が
    // 移り、直後の `notify_tree_select_if_changed` が別ノード選択として誤通知してしまう（glyph
    // クリックで意図しないナビが起きる）。`select == false` のときはこの保存ノードへ戻す。
    let prev_selected = current_selected_node(state);
    let (count, pending) = {
        let Some(model) = state.model.as_deref_mut() else {
            return;
        };
        let was = model.is_expanded(index);
        model.set_expanded(index, !was);
        // 展開（折り畳みではない）かつ子未ロードのときだけロード要求を立てる。
        let pending = if was { None } else { model.pending_load(index) };
        (model.count(), pending)
    };
    state.layouter.set_item_count(count);
    state.selection.set_count(count);
    if select {
        state.selection.select_single(index);
    } else {
        // glyph クリック: 選択（ナビ）を変えない。index ズレを補正して元のノードへ戻す。
        restore_selection_to_node(state, prev_selected);
    }
    state.pending_expand = pending;
    // 展開状態が変わったので、借用解放後にツリー監視の再追従（折りたたみ停止含む）を親へ通知する。
    state.pending_expansion_changed = true;
    update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// ツリーモードで選択ノードがユーザー操作により変わったとき、親へ `ILVN_TREE_SELECTION_CHANGED`
/// を送る。`last_selected_node` との差分検出で重複通知を避ける。`ViewState` の借用を必ず手放して
/// から `notify_parent` する（親ハンドラが `selected_node` 等で再借用するため）。
fn notify_tree_select_if_changed(hwnd: HWND) {
    let changed = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.mode != ViewMode::Tree {
            return;
        }
        let current_node = state.selection.current().and_then(|i| {
            state
                .model
                .as_deref()
                .and_then(|m| m.as_tree())
                .and_then(|t| t.node_at_visible(i))
        });
        if current_node.is_some() && current_node != state.last_selected_node {
            state.last_selected_node = current_node;
            true
        } else {
            false
        }
    };
    if changed {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_SELECTION_CHANGED);
    }
}

/// `pending_expand` が立っていれば親へ `ILVN_EXPAND_NEEDED` を送る。`ViewState` の借用を
/// 必ず手放してから呼ぶこと（親ハンドラが `take_pending_expand` / `set_children` で再借用するため）。
fn notify_expand_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.pending_expand.is_none() {
            return;
        }
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_EXPAND_NEEDED);
}

/// `pending_expansion_changed` が立っていれば親へ `ILVN_TREE_EXPANSION_CHANGED` を送る (#537)。
/// `ViewState` の借用を必ず手放してから呼ぶこと（親ハンドラが reconcile で再借用するため）。
fn notify_tree_expansion_changed_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.pending_expansion_changed {
            return;
        }
        state.pending_expansion_changed = false;
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_EXPANSION_CHANGED);
}

/// 仮想キーコードをキーボード操作へ変換し選択状態へ反映する。
///
/// **本ビュー内でのキー処理は Phase D のデモ検証用の足場**で、割り当ては現行アプリの
/// [keyboard](crate::presentation::keyboard) 層に合わせてある（`Home` = 全チェックトグル、
/// `Ctrl+A` はインクリメンタルサーチ用に予約＝ここでは扱わない）。実アプリへの統合（#494
/// Phase G）では、ビューがキーを直接掴むのではなく keyboard 層がプリミティブを呼ぶ形にする。
fn handle_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    if state.mode == ViewMode::Tree {
        handle_tree_keydown(hwnd, state, vk);
        return;
    }

    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let row_h = state.metrics.row_height;
    let page = if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    };

    let outcome = if vk == VK_HOME.0 {
        // 現行 handle_home_key と同じく、Home は全チェックのトグル。
        match state.model.as_deref() {
            Some(model) => ItemListController::on_toggle_check_all(&mut state.selection, model),
            None => return,
        }
    } else if vk == VK_SPACE.0 {
        match state.model.as_deref() {
            Some(model) => ItemListController::on_space(&mut state.selection, model),
            None => return,
        }
    } else if let Some(nav) = nav_from_vk(vk) {
        ItemListController::on_nav(&mut state.selection, nav, shift, page)
    } else {
        return;
    };
    apply_outcome(hwnd, state, outcome);
}

/// ツリーモードのキー操作。←/→で折畳/展開・親子移動、Home/End/矢印/PageUp/Down でフォーカス移動。
fn handle_tree_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    let row_h = state.metrics.row_height;
    let page = if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    };

    if vk == VK_LEFT.0 {
        tree_collapse_or_parent(hwnd, state);
    } else if vk == VK_RIGHT.0 {
        tree_expand_or_child(hwnd, state);
    } else if vk == VK_HOME.0 {
        // ツリーでは Home は先頭ノードへ（List の全チェックトグルとは異なる）。
        let outcome = ItemListController::on_nav(&mut state.selection, NavKey::Home, false, page);
        apply_outcome(hwnd, state, outcome);
    } else if let Some(nav) = nav_from_vk(vk) {
        // ツリーは単独選択のため Shift 拡張は使わない。
        let outcome = ItemListController::on_nav(&mut state.selection, nav, false, page);
        apply_outcome(hwnd, state, outcome);
    }
}

/// ← キー: 展開中なら折り畳み、折り畳み中（または末端）なら親ノードへフォーカス移動。
fn tree_collapse_or_parent(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let expanded = state.model.as_deref().is_some_and(|m| m.is_expanded(index));
    if expanded {
        // 当該ノードは既に選択中（current）なので select=true で維持する。
        on_tree_toggle(hwnd, state, index, true);
    } else if let (Some(parent), Some(model)) =
        (tree_parent_index(state, index), state.model.as_deref())
    {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, parent, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// → キー: 折り畳み中の展開可能ノードなら展開、展開中なら先頭の子へフォーカス移動。
fn tree_expand_or_child(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return;
    };
    if !roles.expandable {
        return;
    }
    if !roles.expanded {
        // 当該ノードは既に選択中（current）なので select=true で維持する。
        on_tree_toggle(hwnd, state, index, true);
        return;
    }
    // 展開済み: 直後の行が子（level が大きい）ならそこへ移動する。
    let next = index + 1;
    let has_child = state
        .model
        .as_deref()
        .and_then(|m| m.data(next))
        .is_some_and(|r| r.level > roles.level);
    if let Some(model) = state.model.as_deref().filter(|_| has_child) {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, next, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// 可視リスト上で `index` の親ノード（直前にある level の小さい行）の表示順 index を返す。
fn tree_parent_index(state: &ViewState, index: usize) -> Option<usize> {
    let model = state.model.as_deref()?;
    let level = model.data(index)?.level;
    if level == 0 {
        return None;
    }
    let mut i = index;
    while i > 0 {
        i -= 1;
        if let Some(r) = model.data(i)
            && r.level < level
        {
            return Some(i);
        }
    }
    None
}

/// 矢印・End・PageUp/Down の仮想キーを [`NavKey`] へ。それ以外は `None`。
///
/// `Home` は全チェックトグルへ割り当てるため（[`handle_keydown`]）ここには含めない。
fn nav_from_vk(vk: u16) -> Option<NavKey> {
    match vk {
        v if v == VK_UP.0 => Some(NavKey::Up),
        v if v == VK_DOWN.0 => Some(NavKey::Down),
        v if v == VK_END.0 => Some(NavKey::End),
        v if v == VK_PRIOR.0 => Some(NavKey::PageUp),
        v if v == VK_NEXT.0 => Some(NavKey::PageDown),
        _ => None,
    }
}

/// 入力処理結果に従いスクロール追従・再描画を行う。
fn apply_outcome(hwnd: HWND, state: &mut ViewState, outcome: InputOutcome) {
    if let Some(index) = outcome.ensure_visible {
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(hwnd, state); // スクロールバー反映＋再描画
            return;
        }
    }
    if outcome.repaint {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
}

// ============================================================
// 描画
// ============================================================

// ============================================================
// 内部 D&D（#587）
// ============================================================

/// `(x, y)` がドラッグ開始候補の行か判定し、対象の表示インデックスを返す。チェックボックス /
/// 展開トグル glyph 上、`..`、行外は対象外（`None`）。
fn drag_candidate_index(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    let index = state.layouter.hit_test(x, y)?;
    if state.mode == ViewMode::Tree {
        if click_in_expander(state, index, x, y) {
            return None;
        }
    } else if click_in_checkbox(state, index, x, y) {
        return None;
    }
    let is_parent = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .is_some_and(|r| r.name == "..");
    if is_parent { None } else { Some(index) }
}

/// 親（メインウィンドウ）の `WindowState` を `GWLP_USERDATA` 経由で取り出し、親 HWND と共に
/// クロージャへ渡す。`drop_effect_for` と同じアクセス経路。
fn with_window_state<R>(view: HWND, f: impl FnOnce(HWND, &mut WindowState) -> R) -> Option<R> {
    unsafe {
        let parent = GetParent(view).ok()?;
        let state = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut()?;
        Some(f(parent, state))
    }
}

/// Nextfiler → 外部ドラッグ（#589 / #597）を試みる。ローカルソースは `CF_HDROP` でシェル製
/// `IDataObject`、非ローカル（クラウド/アーカイブ）は遅延レンダリングの独自 `IDataObject` で
/// `DoDragDrop`（モーダル）を起動し、外部・内部いずれへのドロップも OS／登録済み `IDropTarget` に
/// 振り分けさせる。外部 move 確定なら元を削除する（ローカル＝完全削除 / クラウド＝delete ジョブ）。
/// OLE ドラッグを行ったなら `true`、何もできなければ `false`（呼び出し側は手動内部 D&D へ
/// フォールバック）。
fn try_begin_external_drag(hwnd: HWND, right: bool) -> bool {
    // ローカルソース: `CF_HDROP`（物理パス）でシェル製 IDataObject を起動（#589）。
    if let Some(Some(paths)) = with_window_state(hwnd, |_p, state| {
        FileOperationController::drag_source_local_paths(state)
    }) {
        let needs_delete =
            crate::presentation::itemviews::drag_source::run_file_drag(hwnd, &paths, right);
        if needs_delete {
            FileOperationController::remove_moved_out_sources(&paths);
        }
        return true;
    }

    // 非ローカルソース（クラウド／アーカイブ・ファイルのみ）: 遅延レンダリングの独自 IDataObject を
    // 起動（#597）。内部ペインへのドロップは ExternalDropTarget が自インスタンス由来と認識して
    // クロス FS 転送へ合流する。
    if let Some((main_hwnd, Some((fs, entries, items)))) =
        with_window_state(hwnd, |parent, state| {
            (
                parent,
                FileOperationController::drag_source_virtual_entries(state),
            )
        })
    {
        // move_sources（top-level）は外部 move 完了時の元削除対象。非同期転送なら EndOperation が
        // WM_APP_VIRTUAL_MOVE_DELETE を投函し、同期フォールバックなら戻り値 true でここで投入する。
        let fallback_fs = fs.clone();
        let fallback_items = items.clone();
        let moved_out = crate::presentation::itemviews::virtual_data_object::run_virtual_file_drag(
            main_hwnd, fs, entries, items, right,
        );
        if moved_out {
            with_window_state(hwnd, |parent, state| {
                FileOperationController::submit_virtual_move_delete(
                    state,
                    parent,
                    fallback_fs,
                    fallback_items,
                );
            });
        }
        return true;
    }

    false
}

/// 右ボタンドラッグの保留中（`WM_RBUTTONDOWN` で立てた状態）に呼ばれ、閾値を超えていれば右ドラッグを
/// 開始する（#590）。`SHDoDragDrop` は右ボタン解放で確定し、ドロップ先がコピー/移動/ショートカットの
/// メニューを出す。非ローカルソースは右ドラッグ非対応のため何もしない（ドラッグ操作として無視）。
fn maybe_begin_right_drag(hwnd: HWND) {
    let Some((start, grabbed)) = (unsafe { state_mut(hwnd) }).and_then(|s| s.rdrag) else {
        return;
    };
    let mut cur = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cur);
    }
    if !exceeds_drag_threshold(start, cur) {
        return;
    }
    // 閾値超え: 保留解除・ペイロード確定・キャプチャ解放してから右ドラッグ開始（モーダル）。
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.rdrag = None;
        if !state.selection.has_any_checked() {
            state.selection.select_single(grabbed);
        }
    }
    unsafe {
        let _ = ReleaseCapture();
    }
    let _ = try_begin_external_drag(hwnd, true);
}

/// スクリーン座標 `start`→`cur` の移動がシステムのドラッグ開始閾値（`SM_CXDRAG`/`SM_CYDRAG`）を
/// 超えたか。
fn exceeds_drag_threshold(start: POINT, cur: POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
    let cx = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(1);
    let cy = unsafe { GetSystemMetrics(SM_CYDRAG) }.max(1);
    (cur.x - start.x).abs() >= cx || (cur.y - start.y).abs() >= cy
}

/// 内部 D&D を開始する。チェック集合が空なら掴んだ行 `grabbed` を単独選択してペイロードを固定
/// （A 案: 既存の「チェック集合＝操作対象」語彙に沿いつつ未チェック行の単独ドラッグを成立させる）。
/// マウスをキャプチャしドラッグ状態へ入る。
fn begin_drag(hwnd: HWND, grabbed: usize) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.selection.has_any_checked() {
            state.selection.select_single(grabbed);
        }
        state.dragging = true;
        state.last_over_view = None;
        state.drop_highlight = DropHighlight::None;
    }
    set_drag_in_progress(true);
    unsafe {
        SetCapture(hwnd);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    // ドキュメント推奨どおり、ドラッグ開始時点でカーソルを設定する（キャプチャ中は
    // WM_SETCURSOR が来ないため、以後は WM_MOUSEMOVE で更新する）。開始直後は移動カーソルを
    // 仮表示し、最初の WM_MOUSEMOVE で可否連動の正しいカーソルへ更新する。
    apply_drag_cursor(hwnd, Some(DropEffectKind::Move));
}

/// ドラッグ中のマウス移動。カーソル直下のビューを判定し、ハイライト更新メッセージとカーソルを
/// 更新する。`mk` は `WM_MOUSEMOVE` の wparam（修飾キービット）。
fn on_drag_move(hwnd: HWND, mk: usize) {
    let ctrl = mk & MK_CONTROL_BIT != 0;
    let shift = mk & MK_SHIFT_BIT != 0;
    let mut screen = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen);
    }
    // カーソル直下のビュー（ドロップ可否に依らない）と、そこでの実ドロップ効果（可否連動）を求める。
    // 効果が無効（None）のときはハイライトを出さず禁止カーソルにする。
    let target = drop_view_at(screen);
    let (effect, client): (Option<DropEffectKind>, Option<POINT>) = match target {
        Some(t) => {
            let mut c = screen;
            unsafe {
                let _ = ScreenToClient(t, &mut c);
            }
            (drop_effect_for(hwnd, t, c.x, c.y, ctrl, shift), Some(c))
        }
        None => (None, None),
    };

    // 対象ビュー（可否に依らずカーソル直下のビュー）が変わったら、旧対象のハイライト・自動スクロール／
    // 展開タイマーを消す。
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.last_over_view);
    if prev != target {
        if let Some(p) = prev {
            unsafe {
                SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
            }
        }
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.last_over_view = target;
        }
    }
    // カーソルがビュー上にある限り、可否フラグ付き（wparam）で毎回ドラッグ位置を通知する。端の自動
    // スクロールを可否に依らず継続させ、ハイライト・自動展開だけ可否で出し分ける（#590）。
    if let (Some(t), Some(c)) = (target, client) {
        let droppable = effect.is_some();
        unsafe {
            SendMessageW(
                t,
                ILVM_DRAG_OVER,
                Some(WPARAM(droppable as usize)),
                Some(LPARAM(pack_point(c.x, c.y))),
            );
        }
    }

    apply_drag_cursor(hwnd, effect);
}

/// ソースビューの親（メインウィンドウ）から `WindowState` を取り出し、対象ビュー上の座標での
/// 実ドロップ効果を判定する（#587 可否連動カーソル）。`Some(Copy/Move)`＝投入可、`None`＝不可。
/// `key_event_filter` と同じく `GWLP_USERDATA` 経由で `WindowState` を参照する。
fn drop_effect_for(
    source: HWND,
    target: HWND,
    x: i32,
    y: i32,
    ctrl: bool,
    shift: bool,
) -> Option<DropEffectKind> {
    let parent = unsafe { GetParent(source) }.ok()?;
    let state = unsafe { (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut() }?;
    FileOperationController::drop_effect_at(state, target, x, y, ctrl, shift)
}

/// ドロップ確定。確定情報を保存してドラッグ状態を畳み、ハイライト消去・カーソル復帰の後に
/// 親へ `ILVN_DROP` を通知する。`mk` は `WM_LBUTTONUP` の wparam（修飾キービット）。
fn finish_drag(hwnd: HWND, mk: usize) {
    let mut screen = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen);
    }
    let target = drop_view_at(screen);
    let effect = drag_effect_from_modifiers(mk);
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.last_over_view);

    // ReleaseCapture は `WM_CAPTURECHANGED`→`cancel_drag` を誘発するため、先に状態を畳む
    // （`cancel_drag` は `dragging=false` で no-op になる）。
    let mut notify = false;
    if let Some(state) = unsafe { state_mut(hwnd) } {
        if let Some(t) = target {
            let mut c = screen;
            unsafe {
                let _ = ScreenToClient(t, &mut c);
            }
            state.pending_drop = Some(PendingDrop {
                target: t,
                x: c.x,
                y: c.y,
                effect,
            });
            notify = true;
        }
        state.dragging = false;
        state.last_over_view = None;
        state.drop_highlight = DropHighlight::None;
    }
    set_drag_in_progress(false);
    set_global_drag_cursor(None);
    if let Some(p) = prev {
        unsafe {
            SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
        }
    }
    set_default_cursor();
    unsafe {
        let _ = ReleaseCapture();
    }
    if notify {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_DROP);
    }
}

/// ドラッグを中断する（キャプチャ喪失・Esc）。状態を畳み、ハイライト/カーソルを元へ戻す。
/// `dragging` でなければ何もしない（`ReleaseCapture` 由来の再入で二重実行されても安全）。
fn cancel_drag(hwnd: HWND) {
    let prev = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.dragging {
            return;
        }
        let prev = state.last_over_view;
        state.dragging = false;
        state.last_over_view = None;
        state.drop_highlight = DropHighlight::None;
        prev
    };
    set_drag_in_progress(false);
    set_global_drag_cursor(None);
    if let Some(p) = prev {
        unsafe {
            SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
        }
    }
    set_default_cursor();
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// スクリーン座標直下のウィンドウが NextFiler のアイテムビューならその HWND を返す。
fn drop_view_at(screen: POINT) -> Option<HWND> {
    let hwnd = unsafe { WindowFromPoint(screen) };
    if hwnd.0.is_null() || !is_item_list_view(hwnd) {
        None
    } else {
        Some(hwnd)
    }
}

/// `hwnd` が本ビューのウィンドウクラス（`NextFilerItemListView`）か。
fn is_item_list_view(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    String::from_utf16_lossy(&buf[..len as usize]) == "NextFilerItemListView"
}

/// 修飾キービット（`MK_CONTROL`/`MK_SHIFT`）から D&D の操作種別を決める。`drop_effect_at` の
/// カーソル可否判定と同じ優先順位（Ctrl+Shift＝ショートカット作成を最優先）にして、確定時と
/// ドラッグ中表示の食い違いを防ぐ（#590）。
fn drag_effect_from_modifiers(mk: usize) -> DropEffectKind {
    let ctrl = mk & MK_CONTROL_BIT != 0;
    let shift = mk & MK_SHIFT_BIT != 0;
    if ctrl && shift {
        DropEffectKind::Link
    } else if ctrl {
        DropEffectKind::Copy
    } else if shift {
        DropEffectKind::Move
    } else {
        DropEffectKind::Default
    }
}

/// クライアント座標を `LPARAM`（`MAKELPARAM`）へ詰める。
fn pack_point(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

/// 座標からこのビューのドロップ先ハイライトを決める。List はフォルダ行→`Row`、ファイル/余白→
/// `View`（現在ディレクトリ）。Tree はノード行→`Row`、ノード外→`None`。
fn compute_drop_highlight(state: &ViewState, x: i32, y: i32) -> DropHighlight {
    match state.mode {
        ViewMode::List => match list_folder_index_at(state, x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::View,
        },
        ViewMode::Tree => match state.layouter.hit_test(x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::None,
        },
    }
}

/// List のクライアント座標 `(x, y)` がフォルダ行なら表示インデックス（`..` 除外）。
fn list_folder_index_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if state.mode != ViewMode::List {
        return None;
    }
    let index = state.layouter.hit_test(x, y)?;
    let roles = state.model.as_deref()?.data(index)?;
    if roles.is_dir && roles.name != ".." {
        Some(index)
    } else {
        None
    }
}

/// Tree のクライアント座標 `(x, y)` のノードハンドル。
fn tree_node_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if state.mode != ViewMode::Tree {
        return None;
    }
    let index = state.layouter.hit_test(x, y)?;
    state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.node_at_visible(index))
}

// ============================================================
// ドラッグ中の自動スクロール・自動展開（#590）
// ============================================================

/// 対象ビューが `ILVM_DRAG_OVER` を受けたときの処理。ビュー端ホバーでの自動スクロールはドロップ
/// 可否に依らず駆動し（`droppable=false` の余白でも端で止まらずスクロールできるようにする, #590）、
/// ハイライトとツリーのフォルダ自動展開は `droppable` のときだけ行う。タイマー API は `ViewState`
/// の借用を手放してから呼ぶ。
fn on_drag_over_target(hwnd: HWND, x: i32, y: i32, droppable: bool) {
    let (start_scroll, stop_scroll, expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let hl = if droppable {
            compute_drop_highlight(state, x, y)
        } else {
            DropHighlight::None
        };
        if state.drop_highlight != hl {
            state.drop_highlight = hl;
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
        state.drag_over_pt = POINT { x, y };
        state.drag_over_droppable = droppable;

        // 端ホバーの自動スクロール方向。向きが変わった瞬間だけタイマーを張り直す（滞留中は
        // 張り直さず連続発火させる）。可否に依らず評価する。
        let prev_dir = state.autoscroll_dir;
        let dir = edge_scroll_dir(state, y);
        state.autoscroll_dir = dir;
        let start_scroll = dir != 0 && dir != prev_dir;
        let stop_scroll = dir == 0 && prev_dir != 0;

        // ツリーのフォルダ自動展開候補（ドロップ可能なときだけ）。候補が変わったらタイマーをリセット。
        let candidate = if droppable {
            autoexpand_candidate(state, x, y)
        } else {
            None
        };
        let changed = candidate != state.autoexpand_node;
        state.autoexpand_node = candidate;
        (start_scroll, stop_scroll, changed, candidate.is_some())
    };

    unsafe {
        if start_scroll {
            SetTimer(
                Some(hwnd),
                AUTOSCROLL_TIMER_ID,
                AUTOSCROLL_INTERVAL_MS,
                None,
            );
        } else if stop_scroll {
            let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
        }
        if has_candidate {
            if expand_changed {
                SetTimer(Some(hwnd), AUTOEXPAND_TIMER_ID, AUTOEXPAND_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), AUTOEXPAND_TIMER_ID);
        }
    }
}

/// クライアント Y 座標がビューの上端／下端の帯にあれば自動スクロール方向（`-1`＝上 / `+1`＝下）を
/// 返す。スクロール不要（内容が収まる）か帯の外なら `0`。帯幅は 1 行分。
fn edge_scroll_dir(state: &ViewState, y: i32) -> i32 {
    if state.layouter.max_scroll_offset() <= 0 {
        return 0;
    }
    let header = state.metrics.header_height;
    let edge = state.metrics.row_height.max(16);
    let bottom = state.viewport_height;
    if y >= header && y < header + edge {
        -1
    } else if y > bottom - edge && y <= bottom {
        1
    } else {
        0
    }
}

/// ツリーのクライアント座標 `(x, y)` が「折り畳み中で展開可能なフォルダ」行なら、その表示
/// インデックスを返す（自動展開の対象）。List や展開済み／葉ノードは `None`。
fn autoexpand_candidate(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if state.mode != ViewMode::Tree {
        return None;
    }
    let index = state.layouter.hit_test(x, y)?;
    let roles = state.model.as_deref()?.data(index)?;
    if roles.expandable && !roles.expanded {
        Some(index)
    } else {
        None
    }
}

/// 自動スクロールタイマー発火。方向に応じて 1 行スクロールし、カーソル直下へハイライトと自動展開
/// 対象を追従させる。
fn on_autoscroll_tick(hwnd: HWND) {
    let (expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.autoscroll_dir == 0 {
            return;
        }
        let cmd = if state.autoscroll_dir < 0 {
            SB_LINEUP.0 as u32
        } else {
            SB_LINEDOWN.0 as u32
        };
        handle_vscroll(hwnd, state, cmd);
        // 内容が動いたので、固定のカーソル位置直下の行へハイライトと自動展開対象を更新する（ドロップ
        // 可能なときだけ。不可の余白でスクロール中にハイライト・展開が起きるのを防ぐ）。スクロール中は
        // カーソル直下の行が毎ティック変わるため、対象が変わったら自動展開タイマーを張り直して、
        // カーソルから外れた古い行を展開してしまうのを防ぐ。
        let pt = state.drag_over_pt;
        let candidate = if state.drag_over_droppable {
            state.drop_highlight = compute_drop_highlight(state, pt.x, pt.y);
            autoexpand_candidate(state, pt.x, pt.y)
        } else {
            None
        };
        let changed = candidate != state.autoexpand_node;
        state.autoexpand_node = candidate;
        (changed, candidate.is_some())
    };
    unsafe {
        if has_candidate {
            if expand_changed {
                SetTimer(Some(hwnd), AUTOEXPAND_TIMER_ID, AUTOEXPAND_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), AUTOEXPAND_TIMER_ID);
        }
    }
    // 自動スクロールも通常スクロールと同じ scroll activity として扱い、ロール解決の pause/resume
    // （`ILVN_SCROLL_BEGIN`/`END`）に乗せる。80ms ごとに投入/キャンセルが走るのを防ぎ、停止後に
    // `SCROLL_END_TIMER` 経由で再開させる（借用解放後）。
    on_scroll_activity(hwnd);
}

/// 自動展開タイマー発火（一度きり）。対象がまだ折り畳みフォルダなら展開し、子の遅延ロード要求と
/// ツリー監視の再追従を親へ通知する。
fn on_autoexpand_tick(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), AUTOEXPAND_TIMER_ID) };
    let expanded = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let Some(index) = state.autoexpand_node.take() else {
            return;
        };
        let still = state
            .model
            .as_deref()
            .and_then(|m| m.data(index))
            .is_some_and(|r| r.expandable && !r.expanded);
        if !still {
            return;
        }
        on_tree_toggle(hwnd, state, index, false);
        true
    };
    if expanded {
        notify_expand_if_pending(hwnd);
        notify_tree_expansion_changed_if_pending(hwnd);
    }
}

/// ドロップ効果に対応するドラッグカーソルを適用し、ビューへ保持する。`effect` が `None` は
/// ドロップ不可。`SetCursor(None)` はカーソルを消すため、必ず矢印へフォールバックする。
fn apply_drag_cursor(hwnd: HWND, effect: Option<DropEffectKind>) {
    let size = drag_cursor_size(hwnd);
    let cursor =
        drag_cursor_for(effect, size).or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok());
    let Some(cursor) = cursor else {
        return;
    };
    unsafe {
        SetCursor(Some(cursor));
    }
    set_global_drag_cursor(Some(cursor));
}

/// 既定の矢印カーソルへ戻す。
fn set_default_cursor() {
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.ok();
    unsafe {
        SetCursor(arrow);
    }
}

// Windows 標準のドラッグカーソル（`ole32.dll` リソース）。Explorer と同一の見た目。
// 2=Drag(移動: 矢印＋点線枠) / 3=Drag Copy(コピー: 矢印＋枠＋「＋」)。不可はストック IDC_NO を使う。
const OLE_CURSOR_MOVE: u16 = 2;
const OLE_CURSOR_COPY: u16 = 3;

/// ドロップ効果に対応する D&D カーソル。Windows 標準（`ole32.dll`）の本物のドラッグカーソルを
/// 使い、Explorer と同じ見た目にする。読み込めない場合のみ自作合成カーソル／ストックへフォールバック。
///
/// 移動のフォールバックに `IDC_ARROW` を使わないのは、ストックの矢印がドラッグ中に表示されない
/// （通常ポインタと区別できず「消えた」ように見える）ため（#587）。
fn drag_cursor_for(effect: Option<DropEffectKind>, size: i32) -> Option<HCURSOR> {
    match effect {
        // 不可: ole32 版は高 DPI でぼやける（高解像度リソースが無い）ため、DPI 対応で鮮明な
        // ストック IDC_NO（見た目は同じ円スラッシュ）を使う。
        None => unsafe { LoadCursorW(None, IDC_NO) }.ok(),
        Some(DropEffectKind::Copy) => load_ole_cursor(OLE_CURSOR_COPY, size)
            .or_else(|| badge_cursor(true))
            .or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok()),
        Some(_) => load_ole_cursor(OLE_CURSOR_MOVE, size)
            .or_else(|| badge_cursor(false))
            .or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.ok()),
    }
}

/// ウィンドウの DPI に対応するカーソルの一辺（px）。標準カーソルと同じ大きさにする。
fn drag_cursor_size(hwnd: HWND) -> i32 {
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::SM_CXCURSOR;
    let s = unsafe { GetSystemMetricsForDpi(SM_CXCURSOR, current_dpi(hwnd)) };
    if s > 0 { s } else { 32 }
}

/// `ole32.dll` のドラッグカーソルリソースを `size` px で読み込む（OLE 初期化済みなら常駐）。失敗時 `None`。
///
/// `LoadImageW` に DPI 対応の明示サイズ（標準カーソルと同寸）を渡し、その解像度の最適リソースを
/// 選ばせる。`LoadCursorW` や `LR_DEFAULTSIZE` は基準/別サイズになり高 DPI でぼやけたり大きすぎる
/// ため使わない（#587）。`LR_SHARED` で共有ハンドル化（毎回呼んでもリーク無し）。
fn load_ole_cursor(id: u16, size: i32) -> Option<HCURSOR> {
    use windows::Win32::UI::WindowsAndMessaging::{IMAGE_CURSOR, LR_SHARED, LoadImageW};
    unsafe {
        let module =
            windows::Win32::System::LibraryLoader::GetModuleHandleW(w!("ole32.dll")).ok()?;
        let h = LoadImageW(
            Some(HINSTANCE(module.0)),
            PCWSTR(id as usize as *const u16),
            IMAGE_CURSOR,
            size,
            size,
            LR_SHARED,
        )
        .ok()?;
        Some(HCURSOR(h.0))
    }
}

/// バッジ付きドラッグカーソルを取得する。`with_plus=true` はコピー（矢印＋枠＋「＋」）、`false` は
/// 移動（矢印＋枠）。初回に合成してスレッドローカルにキャッシュする。失敗時は `None`。
fn badge_cursor(with_plus: bool) -> Option<HCURSOR> {
    let cache = if with_plus {
        &COPY_CURSOR
    } else {
        &MOVE_CURSOR
    };
    cache.with(|cell| {
        let cached = cell.get();
        if cached != 0 {
            return Some(HCURSOR(cached as *mut std::ffi::c_void));
        }
        let built = unsafe { build_badge_cursor(with_plus) };
        if let Some(c) = built {
            cell.set(c.0 as isize);
        }
        built
    })
}

/// 標準矢印カーソルへ右下にバッジ（白地・黒枠、`with_plus` なら黒「＋」）を合成したドラッグ
/// カーソルを生成する。コピー＝`with_plus=true`、移動＝`false`。
///
/// 現代の矢印カーソルは 32bit アルファ付き。`GetDIBits` はアルファを落として透明カーソルになる
/// ため使わず、矢印のカラービットマップを `BitBlt` で 32bit DIB セクションへ**生コピー**して
/// アルファを保持する。その DIB のメモリへバッジを直接書き込み、`CreateIconIndirect` でアルファ
/// 付きカーソルを作る。ホットスポットは元矢印を継承。
unsafe fn build_badge_cursor(with_plus: bool) -> Option<HCURSOR> {
    use windows::Win32::Graphics::Gdi::{
        BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        GdiFlush, GetDC, GetObjectW, ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, GetIconInfo, ICONINFO};

    unsafe {
        let arrow = LoadCursorW(None, IDC_ARROW).ok()?;
        let mut ii = ICONINFO::default();
        GetIconInfo(HICON(arrow.0), &mut ii).ok()?;
        let cleanup = |ii: &ICONINFO| {
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
        };
        if ii.hbmColor.is_invalid() {
            cleanup(&ii);
            return None;
        }

        let mut bm = BITMAP::default();
        if GetObjectW(
            ii.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
        {
            cleanup(&ii);
            return None;
        }
        let cx = bm.bmWidth;
        let cy = bm.bmHeight;

        let screen = GetDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cx,
                biHeight: -cy, // トップダウン（row 0 = 最上段）
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(h) if !bits.is_null() => h,
            _ => {
                ReleaseDC(None, screen);
                cleanup(&ii);
                return None;
            }
        };

        // 矢印カラービットマップを DIB へ生コピー（BitBlt は 32bit のアルファバイトも保持する）。
        let src_dc = CreateCompatibleDC(Some(screen));
        let dst_dc = CreateCompatibleDC(Some(screen));
        let os = SelectObject(src_dc, ii.hbmColor.into());
        let od = SelectObject(dst_dc, dib.into());
        let _ = BitBlt(dst_dc, 0, 0, cx, cy, Some(src_dc), 0, 0, SRCCOPY);
        let _ = GdiFlush(); // DIB メモリへの反映を確定させてから直接書き込む。
        SelectObject(src_dc, os);
        SelectObject(dst_dc, od);
        let _ = DeleteDC(src_dc);
        let _ = DeleteDC(dst_dc);

        // バッジを ARGB（プリマルチプライ済み・不透明）でメモリへ直接書く。
        // メモリ並びは BGRA。u32(LE) では 0xAARRGGBB。白=0xFFFFFFFF, 黒=0xFF000000。
        let px = bits as *mut u32;
        let idx = |x: i32, y: i32| (y * cx + x) as isize;
        let bw = (cx * 5) / 8;
        let bh = (cy * 5) / 8;
        let bx0 = cx - bw;
        let by0 = cy - bh;
        let white: u32 = 0xFFFF_FFFF;
        let black: u32 = 0xFF00_0000;
        for y in by0..cy {
            for x in bx0..cx {
                let on_border = x == bx0 || x == cx - 1 || y == by0 || y == cy - 1;
                *px.offset(idx(x, y)) = if on_border { black } else { white };
            }
        }
        // コピーのみ黒い「＋」を描く。移動は枠のみ（記号なし）。
        if with_plus {
            let cxb = (bx0 + cx) / 2;
            let cyb = (by0 + cy) / 2;
            let arm = (bw / 4).max(2);
            let th = (bw / 10).max(1);
            for y in (cyb - arm)..(cyb + arm) {
                for x in (cxb - th)..(cxb + th) {
                    if x >= 0 && x < cx && y >= 0 && y < cy {
                        *px.offset(idx(x, y)) = black;
                    }
                }
            }
            for y in (cyb - th)..(cyb + th) {
                for x in (cxb - arm)..(cxb + arm) {
                    if x >= 0 && x < cx && y >= 0 && y < cy {
                        *px.offset(idx(x, y)) = black;
                    }
                }
            }
        }

        let mask = CreateBitmap(cx, cy, 1, 1, None);
        let info = ICONINFO {
            fIcon: false.into(),
            xHotspot: ii.xHotspot,
            yHotspot: ii.yHotspot,
            hbmMask: mask,
            hbmColor: dib,
        };
        let cursor = CreateIconIndirect(&info).ok();

        let _ = DeleteObject(dib.into());
        if !mask.is_invalid() {
            let _ = DeleteObject(mask.into());
        }
        ReleaseDC(None, screen);
        cleanup(&ii);
        cursor.map(|c| HCURSOR(c.0))
    }
}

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
fn paint(hwnd: HWND, state: &ViewState) {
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
        // フォーカスなし（非アクティブペイン）は淡色で選択を描き、アクティブと区別する。
        let sel_bg = if has_focus {
            state.palette.sel_bg
        } else {
            state.palette.sel_bg_inactive
        };
        let sel_brush = CreateSolidBrush(sel_bg);
        let sel_border_brush = CreateSolidBrush(state.palette.sel_border);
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

            // 選択ハイライト背景（フルロー）。Explorer と同じく控えめなグレー面 + 薄い枠線で、
            // ツリー（ナビゲーション相当）ではさらに左端へアクセントのインジケーターを描く。
            if selected {
                let bg = RECT {
                    left: 0,
                    top: row_y,
                    right: total_width,
                    bottom: row_y + row_h,
                };
                FillRect(hdc, &bg, sel_brush);
                let _ = FrameRect(hdc, &bg, sel_border_brush);
                if state.mode == ViewMode::Tree {
                    draw_selection_indicator(hdc, row_y, row_h, state.dpi, state.palette.accent);
                }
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

            // フォーカス枠（点線）を行全体に。XOR 描画なので背景の上から重ねる。
            // ネイティブ LV と同じく、ビューがフォーカスを持つときだけ描く。
            if has_focus && state.selection.current() == Some(index) {
                let focus = RECT {
                    left: 0,
                    top: row_y,
                    right: total_width,
                    bottom: row_y + row_h,
                };
                let _ = DrawFocusRect(hdc, &focus);
            }
        }
        let _ = DeleteObject(sel_brush.into());
        let _ = DeleteObject(sel_border_brush.into());
    }
}

/// 名前列内のチェックボックス glyph の矩形。`col_x` は名前列の左端 x。
fn checkbox_rect(state: &ViewState, col_x: i32, row_y: i32, row_h: i32, indent: i32) -> RECT {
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

/// 削除でフォーカス行が消えたとき、選択を移す隣接表示 index を返す (#546)。`old_pos` は
/// 削除された行の表示位置、`count` は削除後の件数。削除位置に繰り上がった行（同じ index）を
/// 選び、末尾削除では直前の行へ寄せる。空リストなら `None`。
fn removal_focus_neighbor(old_pos: usize, count: usize) -> Option<usize> {
    (count > 0).then(|| old_pos.min(count - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_focus_neighbor_picks_promoted_row() {
        // 中間の行を削除 → 同じ index に繰り上がった次の行へ。
        assert_eq!(removal_focus_neighbor(2, 5), Some(2));
        // 末尾の行を削除 → 直前の行（新しい末尾）へ。
        assert_eq!(removal_focus_neighbor(5, 5), Some(4));
        assert_eq!(removal_focus_neighbor(3, 3), Some(2));
        // 最後の 1 件を削除して空 → None。
        assert_eq!(removal_focus_neighbor(0, 0), None);
    }

    #[test]
    fn metrics_scale_with_dpi() {
        let m96 = build_metrics(96);
        assert_eq!(m96.row_height, ROW_HEIGHT);
        assert_eq!(m96.header_height, HEADER_HEIGHT);
        assert_eq!(m96.columns.len(), 4);
        assert_eq!(m96.columns[0].width, COL_NAME_WIDTH);

        let m144 = build_metrics(144); // 150%
        assert_eq!(m144.row_height, ROW_HEIGHT * 144 / 96);
        assert_eq!(m144.columns[0].width, COL_NAME_WIDTH * 144 / 96);
    }

    #[test]
    fn size_column_is_right_aligned() {
        let m = build_metrics(96);
        assert_eq!(m.columns[0].column, Column::Name);
        assert!(!m.columns[0].right_aligned);
        assert_eq!(m.columns[1].column, Column::Size);
        assert!(m.columns[1].right_aligned);
    }

    #[test]
    fn tree_metrics_have_no_header_and_single_name_column() {
        let m = build_tree_metrics(96);
        assert_eq!(m.header_height, 0);
        assert_eq!(m.row_height, ROW_HEIGHT);
        assert_eq!(m.indent_per_level, INDENT_PER_LEVEL);
        assert_eq!(m.columns.len(), 1);
        assert_eq!(m.columns[0].column, Column::Name);
        assert!(!m.columns[0].right_aligned);
    }

    #[test]
    fn build_metrics_for_selects_mode() {
        assert_eq!(build_metrics_for(ViewMode::List, 96).columns.len(), 4);
        assert_eq!(build_metrics_for(ViewMode::Tree, 96).header_height, 0);
    }

    #[test]
    fn cell_text_maps_each_column() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            type_text: "TXT".into(),
            modified_text: "2026/05/30 12:00".into(),
            icon_index: 0,
            is_dir: false,
            level: 0,
            expandable: false,
            expanded: false,
        };
        assert_eq!(cell_text(Column::Name, &roles), "a.txt");
        assert_eq!(cell_text(Column::Size, &roles), "1,234");
        assert_eq!(cell_text(Column::Type, &roles), "TXT");
        assert_eq!(cell_text(Column::Modified, &roles), "2026/05/30 12:00");
    }

    #[test]
    fn effective_icon_prefers_override() {
        let mut overrides = HashMap::new();
        // 未解決はモデルの仮アイコンを使う。
        assert_eq!(effective_icon(&overrides, 3, 7), 7);
        // 解決済みは override を使う。
        overrides.insert(3, 42);
        assert_eq!(effective_icon(&overrides, 3, 7), 42);
        // 別 index には影響しない。
        assert_eq!(effective_icon(&overrides, 4, 7), 7);
    }

    #[test]
    fn wheel_scrolls_up_on_positive_delta() {
        // 奥へ 1 ノッチ（+120）→ 上方向＝オフセット減。
        assert_eq!(wheel_offset_delta(120, 20), -(20 * WHEEL_ROWS_PER_NOTCH));
        // 手前へ 1 ノッチ（-120）→ 下方向＝オフセット増。
        assert_eq!(wheel_offset_delta(-120, 20), 20 * WHEEL_ROWS_PER_NOTCH);
    }
}
