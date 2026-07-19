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
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::icon_helper;
use crate::presentation::itemviews::controller::{InputOutcome, ItemListController, NavKey};
use crate::presentation::itemviews::layouter::{
    Column, ColumnSpec, GridMetrics, LayoutMetrics, LayoutMode, Layouter, Rect,
};
use crate::presentation::itemviews::selection_manager::SelectionManager;
use crate::presentation::theme::{ColorTokens, Theme, ThemeMode};
use crate::presentation::windows::window_state::{FileOperationController, WindowState};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::AlphaBlend;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BACKGROUND_MODE, BITMAP, BLENDFUNCTION, BeginPaint, BitBlt,
    ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn,
    CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn,
    FrameRect, GetObjectW, HBITMAP, HFONT, HGDIOBJ, HPEN, IntersectClipRect, PAINTSTRUCT, PS_SOLID,
    Polygon, Polyline, SRCCOPY, STRETCH_HALFTONE, ScreenToClient, SelectClipRgn, SelectObject,
    SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ILC_MASK, ILD_TRANSPARENT, ImageList_Create, ImageList_Destroy,
    ImageList_GetIcon, ImageList_ReplaceIcon, NMHDR, SetScrollInfo, SetWindowTheme, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    DragDetect, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DrawIconEx, GWLP_USERDATA, GetClassNameW, GetClientRect, GetCursorPos,
    GetDlgCtrlID, GetParent, GetWindowLongPtrW, HCURSOR, HICON, HMENU, IDC_ARROW, IDC_NO,
    IDC_SIZEWE, KillTimer, LoadCursorW, MoveWindow, RegisterClassW, SB_BOTTOM, SB_LINEDOWN,
    SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT,
    SCROLLINFO, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE, SW_HIDE, SW_SHOW, SendMessageW, SetCursor,
    SetTimer, SetWindowLongPtrW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED,
    WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NOTIFY, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_USER,
    WM_VSCROLL, WS_BORDER, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE, WS_VSCROLL, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

mod dnd;
mod input;
mod renderer;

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
/// 選択・hover のバックプレートの角丸半径（96 DPI 基準, #675）。
///
/// Fluent の `ControlCornerRadius` は 4 だが、あれは行高 40px の WinUI ListView 向けで、
/// 行高 20px の本ビューへ持ち込むと丸みが強すぎる（実機で確認）。Explorer の実測は 1px
/// （ほぼ直角）でこちらは丸みがほぼ消える。両者の中間を採り、Fluent らしい丸みを残しつつ
/// 低い行高でも主張しすぎない 2 とする。
const BACKPLATE_RADIUS: i32 = 2;
/// バックプレートを行の左右から内側へ詰める量（96 DPI 基準, #675）。角丸が行端で
/// 切れず「行の内側に浮かぶ」ようにする。Explorer のナビペイン実測（左 2px）に合わせた。
const BACKPLATE_INSET: i32 = 2;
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
const COL_MODIFIED_WIDTH: i32 = 152;
/// 検索結果の「場所」列（#653）の幅（96 DPI 基準）。相対パスは名前より長くなりがちなため広め。
const COL_LOCATION_WIDTH: i32 = 260;

/// details モードでユーザーがトグルできる基本列の**正準順**（#836）。列の表示/非表示を
/// 切り替えても列位置がこの順で安定する（Explorer と同じ挙動）。Name は先頭・必須。
/// 検索結果の「場所」列（#653）はこの集合とは別軸（自動増減）のため含めない。
const BASE_COLUMNS: [Column; 4] = [Column::Name, Column::Size, Column::Type, Column::Modified];

/// 列ヘッダー境界のドラッグ判定グリップ幅（片側・96 DPI 基準, #834）。列右端からこの距離以内に
/// カーソルがあれば「境界を掴んだ」とみなしてリサイズを開始する（Explorer 相当の当たり判定）。
const COL_RESIZE_GRIP: i32 = 5;
/// 列をドラッグで縮められる下限幅（96 DPI 基準, #834）。0/負幅で列が消えるのを防ぐ。
const COL_MIN_WIDTH: i32 = 40;

// ---- グリッド（大アイコン）表示のセル寸法（96 DPI 基準, #535）----
/// グリッド 1 セルのサムネイル/大アイコン枠の一辺。#534 の生成要求サイズ
/// （[`DEFAULT_THUMBNAIL_SIZE`](crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE) = 96）
/// に合わせ、100% DPI で等倍描画になるようにする。
const GRID_THUMB_SIZE: i32 = 96;
/// グリッド 1 セルの幅。サムネイル枠の左右へ余白を取る。
const GRID_CELL_WIDTH: i32 = 120;
/// グリッド 1 セルの高さ（上余白＋サムネイル枠＋ラベル領域）。
const GRID_CELL_HEIGHT: i32 = 148;
/// サムネイル枠の上端の余白。
const GRID_CELL_TOP_PADDING: i32 = 8;
/// サムネイル枠とファイル名ラベルの間隔。
const GRID_THUMB_LABEL_GAP: i32 = 4;
/// ファイル名ラベル領域の高さ（2 行相当・末尾省略）。
const GRID_LABEL_HEIGHT: i32 = 34;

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

/// コマンドの操作対象が変わった（#677）。親はコマンドバーのボタン可否を更新する。
///
/// 「選択が変わるたび」ではなく「`Pane::get_selected_items` が拾う対象の**有無**が変わった
/// とき」だけ送る。判定材料は毎メッセージ後に [`ViewState`] から導出して前回と比べるため、
/// 選択を変える経路が増えても通知漏れは起きない（送出側で覚える状態を持たない）。
pub const ILVN_COMMAND_TARGET_CHANGED: u32 = 0x1B0B;

/// 内部 D&D（#587）。ソースビューでドロップが確定した。親は通知元（`idFrom`）のビューから
/// [`ItemListView::take_pending_drop`] で確定情報（宛先ビュー/座標/操作種別）を引き取り、
/// 選択アイテム群を解決して転送（`submit_transfer`）へ合流する。
pub const ILVN_DROP: u32 = 0x1B09;

/// 列ヘッダーのクリックでソート要求が発生したことを親へ通知する（#540 Phase 2）。
/// 親は [`ItemListView::take_pending_sort`] で確定した `(SortRole, descending)` を引き取り、
/// ソート（PR-1 は同期、PR-2 は背景ジョブ）を駆動する。
pub const ILVN_HEADER_CLICK: u32 = 0x1B0A;

/// 列幅がヘッダードラッグで変更・確定された（#834）。親は通知元ビューから
/// [`ItemListView::take_pending_column_widths`] で確定した列幅マップを引き取り、アクティブ
/// フォルダーの `ViewProperties.column_widths`（#478 経路）へ保存する。
pub const ILVN_COLUMN_RESIZED: u32 = 0x1B0C;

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
            Some(LPARAM(dnd::pack_point(x, y))),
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
    /// グリッド（大アイコン/サムネイル）。ヘッダー無し・多列・セル下にファイル名（#535）。
    /// `List` と同じコンテンツ（ディレクトリ内容）を別幾何で表示するコンテンツペイン用モード。
    Grid,
}

impl ViewMode {
    /// コンテンツペインの表示モードを config へ永続化する安定文字列（#535・#478 の
    /// `ViewProperties.view_mode`）。enum 名変更に永続化フォーマットを引きずられないための明示写像
    /// （#478 の `SortRole::as_config_str` と同方針）。`Tree` は左ペイン専用でフォルダー設定の
    /// 対象外のため写像を持たない（`None`）。
    pub fn as_config_str(self) -> Option<&'static str> {
        match self {
            ViewMode::List => Some("details"),
            ViewMode::Grid => Some("grid"),
            ViewMode::Tree => None,
        }
    }

    /// config 文字列（"details" / "grid"）をコンテンツペインの表示モードへ写す（#535）。
    /// 未知の値は `None`（呼び出し側でハードコード既定＝詳細表示へフォールバック）。
    pub fn from_config_str(s: &str) -> Option<ViewMode> {
        match s {
            "details" => Some(ViewMode::List),
            "grid" => Some(ViewMode::Grid),
            _ => None,
        }
    }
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
    /// リスト選択行のハイライト背景（フォーカスあり）。Explorer 実測のアクセント淡色（ライト）/
    /// 無彩色グレー（ダーク）で、選択してもテキスト色は [`Palette::text`] のまま変えない（#731）。
    sel_bg: COLORREF,
    /// リスト選択行のハイライト背景（フォーカスなし＝非アクティブペイン）。無彩色グレー。
    sel_bg_inactive: COLORREF,
    /// 非アクティブペインの選択行に hover したときの背景（#675）。
    sel_hover_bg_inactive: COLORREF,
    /// リスト選択行（フォーカスあり）を縁取る 1px 枠線。Explorer 実測のアクセント由来色。
    sel_stroke: COLORREF,
    /// リスト hover 行の背景（#731）。
    hover_bg: COLORREF,
    /// リスト選択行に hover したときの背景（#675）。選択より一段濃い。
    sel_hover_bg: COLORREF,
    /// ツリー選択・hover 行の背景（フォーカスあり）。WinUI NavigationView 準拠の subtle グレー。
    tree_sel_bg: COLORREF,
    /// ツリー選択行に hover したときの背景（#675）。
    tree_sel_hover_bg: COLORREF,
    /// ツリー選択行の背景（フォーカスなし）。さらに淡い。
    tree_sel_bg_inactive: COLORREF,
    /// 非アクティブペインのツリー選択行に hover したときの背景（#675）。
    tree_sel_hover_bg_inactive: COLORREF,
    /// キーボードフォーカス行（カレント行）の 1px 実線枠（#731）。
    focus_stroke: COLORREF,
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
            sel_hover_bg_inactive: tokens.selection_hover_fill_inactive,
            sel_stroke: tokens.selection_stroke,
            hover_bg: tokens.list_hover_fill,
            sel_hover_bg: tokens.selection_hover_fill,
            tree_sel_bg: tokens.tree_selection_fill,
            tree_sel_hover_bg: tokens.tree_selection_hover_fill,
            tree_sel_bg_inactive: tokens.tree_selection_fill_inactive,
            tree_sel_hover_bg_inactive: tokens.tree_selection_hover_fill_inactive,
            focus_stroke: tokens.focus_stroke,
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
    /// 非同期に生成されたサムネイル（**安定 ID** → 所有 `HBITMAP`）のビュー側 LRU キャッシュ
    /// （#534 Phase 3）。`icon_overrides` と対をなす。容量超過・`set_model`・破棄時に退避し、
    /// `Box<dyn ThumbBitmap>` の drop で `DeleteObject` される。実描画は #535。
    thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache,
    /// スクロール中か（`ILVN_SCROLL_BEGIN`/`END` の二重送出防止）。
    scrolling: bool,
    /// 表示モード（List / Tree）。
    mode: ViewMode,
    /// 検索結果の「場所」列（#653）を表示中か。List モードでのみ意味を持つ。`set_model` が
    /// `ItemModel::has_location()` を見て切り替え、`apply_theme`（DPI/テーマ再適用）でも保持する。
    show_location: bool,
    /// ユーザーが選んだ「表示する列（可視カラム）」の基本集合（#836）。`None` は既定＝基本 4 列
    /// （Name/Size/Type/Modified）を全表示。`Some` は表示する列の集合で、Name は必須のため常に
    /// 含む。検索結果の「場所」列（[`show_location`](Self::show_location)）はこの集合とは独立の
    /// 別軸（検索時に自動増減）で、ここには含めない。列順は常に正準順（Name→Size→Type→Modified）で
    /// 安定させるため、[`build_metrics`] が正準順で走査して取捨する。
    visible_columns: Option<Vec<Column>>,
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
    /// hover 中（カーソル直下）の行（#731）。`WM_MOUSEMOVE` で更新し、`WM_MOUSELEAVE` で消す。
    /// 非選択行にだけ hover 背景を描く。
    hot_index: Option<usize>,
    /// `TrackMouseEvent(TME_LEAVE)` を購読済みか。`WM_MOUSELEAVE` 受信で解除される（#731）。
    mouse_tracking: bool,
    /// 最後に親へ通知したコマンド対象の要約（#677）。[`command_target_summary`] の戻り値。
    last_command_target: CommandTargetSummary,
    /// 列幅のユーザー上書き（#834）。列 → **96dpi 基準の論理 px**。空なら全列ハードコード既定。
    /// 列を作り直す全経路（`build_metrics_for` の後）で `apply_width_overrides` が DPI 換算して
    /// 適用するため、mode 切替や DPI 変更をまたいで維持される。ヘッダードラッグ確定・保存済み値の
    /// 適用（`apply_saved_column_widths`）で更新する。
    column_widths: HashMap<Column, i32>,
    /// ヘッダー境界ドラッグによる列リサイズの進行状態（#834）。`WM_LBUTTONDOWN` が列右端の
    /// グリップで開始し（`SetCapture`）、`WM_MOUSEMOVE` で幅を追従、`WM_LBUTTONUP` で確定して
    /// `ILVN_COLUMN_RESIZED` を親へ通知する。`WM_CAPTURECHANGED` で中断（クリア）。
    col_resize: Option<ColResize>,
    /// 列リサイズ確定時に親へ渡す、List 列の論理幅マップ（#834）。`WM_LBUTTONUP` で立て、親
    /// （`listview_notify_handler`）が `ILVN_COLUMN_RESIZED` 受信時に `take_pending_column_widths`
    /// で引き取り config へ保存する。
    pending_column_widths: Option<std::collections::BTreeMap<String, i32>>,
}

/// ヘッダー境界ドラッグ中の列リサイズ状態（#834）。すべて device px。
#[derive(Copy, Clone)]
struct ColResize {
    /// リサイズ対象の列インデックス（右端をドラッグしている列）。
    col_index: usize,
    /// ドラッグ開始時のクライアント x 座標（device px）。
    start_x: i32,
    /// ドラッグ開始時の対象列の幅（device px）。
    orig_width: i32,
}

/// コマンドバーのボタン可否に効く、選択状態の要約（#677）。
///
/// 選択集合そのものではなく「対象があるか」「一覧が空か」だけを持つ。これが変わったときに
/// 限って `ILVN_COMMAND_TARGET_CHANGED` を送るため、10 万件の選択でも比較は O(1) で済む。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CommandTargetSummary {
    /// チェック済みが 1 件以上ある。
    has_checked: bool,
    /// フォーカス行がある。
    has_focus: bool,
    /// 一覧に項目がある。
    has_items: bool,
    /// フォーカス行（現在の選択カーソル）そのもの。フォーカスが A→B と移っても要約が変わり
    /// `ILVN_COMMAND_TARGET_CHANGED` が発火するようにするための識別値（#795）。これによりプレビュー
    /// が選択追随できる。コマンド可否には影響しない（可否は上の 3 bool のみで判定）。
    focus: Option<usize>,
    /// ハイライト選択の件数（#796）。フォーカスも `has_checked` も変わらずに選択集合だけが
    /// 増減するケース（例: A,B を Ctrl 選択後、current の B を Ctrl クリックで解除 → `{A,B}`→`{A}`）
    /// でも要約を変えて `ILVN_COMMAND_TARGET_CHANGED` を発火させ、プレビューの複数選択ダイジェスト
    /// ↔ 単一プレビューの追随を漏らさないためのカウント。`BTreeSet::len` で O(1)。
    selected_count: usize,
}

/// 現在の選択状態からコマンド対象の要約を導出する。
fn command_target_summary(state: &ViewState) -> CommandTargetSummary {
    CommandTargetSummary {
        has_checked: state.selection.has_any_checked(),
        has_focus: state.selection.current().is_some(),
        has_items: state.selection.count() > 0,
        focus: state.selection.current(),
        selected_count: state.selection.selected_count(),
    }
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

/// 基本列（Name/Size/Type/Modified）1 列の `ColumnSpec`（スケール後幅）を作る（#836）。
/// `Location` はここでは扱わない（呼び出し側が別途 append する）。
fn base_column_spec(column: Column, dpi: u32) -> ColumnSpec {
    let scale = |v: i32| v * dpi as i32 / 96;
    let (width, right_aligned) = match column {
        Column::Name => (COL_NAME_WIDTH, false),
        Column::Size => (COL_SIZE_WIDTH, true),
        Column::Type => (COL_TYPE_WIDTH, false),
        Column::Modified => (COL_MODIFIED_WIDTH, false),
        // 場所列は基本列ではないが、フォールバックとして扱えるようにしておく。
        Column::Location => (COL_LOCATION_WIDTH, false),
    };
    ColumnSpec {
        column,
        width: scale(width),
        right_aligned,
    }
}

/// 可視カラム集合を正準順・重複排除・Name 必須で正規化する（#836）。`None`（既定＝全列）は
/// [`BASE_COLUMNS`] をそのまま返す。`Location` はユーザー可視カラム集合の対象外のため除外する。
/// 結果は必ず先頭が `Name` で、正準順（Name→Size→Type→Modified）に並ぶ。
fn normalize_visible_columns(visible: Option<&[Column]>) -> Vec<Column> {
    let Some(set) = visible else {
        return BASE_COLUMNS.to_vec();
    };
    // 正準順で走査し、集合に含まれる基本列だけを拾う（順序を安定させる）。Name は必須。
    BASE_COLUMNS
        .into_iter()
        .filter(|c| *c == Column::Name || set.contains(c))
        .collect()
}

/// 指定 DPI に合わせた details 列定義を作る。`visible` はユーザーが選んだ基本列の可視集合
/// （#836・`None` は全基本列）。`show_location` が真のとき、末尾に検索結果用の「場所」列
/// （#653）を加える（可視集合とは独立の別軸）。
fn build_metrics(dpi: u32, show_location: bool, visible: Option<&[Column]>) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    let mut columns: Vec<ColumnSpec> = normalize_visible_columns(visible)
        .into_iter()
        .map(|c| base_column_spec(c, dpi))
        .collect();
    if show_location {
        columns.push(ColumnSpec {
            column: Column::Location,
            width: scale(COL_LOCATION_WIDTH),
            right_aligned: false,
        });
    }
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: scale(HEADER_HEIGHT),
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns,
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

/// グリッドモードの `LayoutMetrics`（#535）。ヘッダー無し・列無し。行高はセル高に一致させ、
/// スクロール量算出（ホイール等）で行ベースのフォールバックが使われても破綻しないようにする。
/// 実際のセル幾何は [`Layouter`] の [`GridMetrics`] が担う。
fn build_grid_metrics(dpi: u32) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    LayoutMetrics {
        row_height: scale(GRID_CELL_HEIGHT),
        header_height: 0,
        indent_per_level: 0,
        columns: Vec::new(),
    }
}

/// グリッドモードのセル寸法（#535）。スケール後のピクセル値。
fn grid_metrics(dpi: u32) -> GridMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    GridMetrics {
        cell_width: scale(GRID_CELL_WIDTH),
        cell_height: scale(GRID_CELL_HEIGHT),
    }
}

/// モードに応じた列定義を作る。`show_location` は List モードで検索結果の「場所」列（#653）を
/// 出すかどうか。`visible` は List モードでユーザーが選んだ基本列の可視集合（#836・`None` は全列）。
/// Tree/Grid モードでは列を持たないため両者とも無視する（ヘッダー無し）。
fn build_metrics_for(
    mode: ViewMode,
    dpi: u32,
    show_location: bool,
    visible: Option<&[Column]>,
) -> LayoutMetrics {
    match mode {
        ViewMode::List => build_metrics(dpi, show_location, visible),
        ViewMode::Tree => build_tree_metrics(dpi),
        ViewMode::Grid => build_grid_metrics(dpi),
    }
}

/// 列幅のユーザー上書き（#834）を、新しく作った列定義へ適用する。`overrides` は 96dpi 基準の
/// 論理 px で、ここで現在の DPI へ換算する。上書きの無い列は既定幅のまま。列を作り直す全経路
/// （`build_metrics_for` 直後）で呼び、mode 切替・DPI 変更をまたいで幅が維持されるようにする。
fn apply_width_overrides(columns: &mut [ColumnSpec], overrides: &HashMap<Column, i32>, dpi: u32) {
    if overrides.is_empty() {
        return;
    }
    for spec in columns.iter_mut() {
        if let Some(&logical) = overrides.get(&spec.column) {
            spec.width = (logical.max(COL_MIN_WIDTH)) * dpi as i32 / 96;
        }
    }
}

/// グリッドモードのとき、[`Layouter`] にグリッド幾何（モード・セル寸法・ビューポート幅）を反映する
/// （#535）。List/Tree モードでは Detail 幾何に戻す。`WM_SIZE`・DPI 再適用・モード切替で呼ぶ。
fn sync_grid_layout(state: &mut ViewState) {
    if state.mode == ViewMode::Grid {
        state.layouter.set_mode(LayoutMode::Grid);
        state.layouter.set_grid_metrics(grid_metrics(state.dpi));
        state.layouter.set_viewport_width(state.client_width);
    } else {
        state.layouter.set_mode(LayoutMode::Detail);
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
        Column::Location => crate::fl!("label-col-location"),
    }
}

/// 行データから当該列に表示するテキストを取り出す。
fn cell_text(column: Column, roles: &crate::application::item_model::ItemRoles) -> &str {
    match column {
        Column::Name => &roles.name,
        Column::Size => &roles.size_text,
        Column::Type => &roles.type_text,
        Column::Modified => &roles.modified_text,
        Column::Location => &roles.location_text,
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
        // 生成時は通常一覧（場所列なし・可視カラム既定＝全列）。検索結果表示は set_model が
        // has_location で切り替え、可視カラムは seed_roles_updater_for_pane が復元する（#836）。
        let metrics = build_metrics_for(mode, dpi, false, None);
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
            thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache::default(),
            scrolling: false,
            mode,
            show_location: false,
            visible_columns: None,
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
            hot_index: None,
            mouse_tracking: false,
            last_command_target: CommandTargetSummary::default(),
            column_widths: HashMap::new(),
            col_resize: None,
            pending_column_widths: None,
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
        // 検索結果の「場所」列（#653）はモデルが単一ソース。List モードでモデルの has_location と
        // 現在の列構成が食い違えば列定義を作り直す（scroll/件数は set_columns では保たれる）。
        let want_location = state.mode == ViewMode::List && model.has_location();
        if want_location != state.show_location {
            state.show_location = want_location;
            let mut metrics = build_metrics_for(
                state.mode,
                state.dpi,
                want_location,
                state.visible_columns.as_deref(),
            );
            apply_width_overrides(&mut metrics.columns, &state.column_widths, state.dpi);
            state.headers = metrics
                .columns
                .iter()
                .map(|c| column_label(c.column))
                .collect();
            state.layouter.set_columns(metrics.columns.clone());
            state.metrics = metrics;
        }
        let count = model.count();
        state.layouter.set_item_count(count);
        state.layouter.set_scroll_offset(0);
        // 旧一覧で解決した実アイコンは新一覧では無効なので破棄する。
        state.icon_overrides.clear();
        // 旧一覧のサムネイルも無効。退避で HBITMAP を解放する（#534）。
        state.thumbnails.clear();
        state.last_selected_node = None;
        // 新規一覧はモデルが既定（Name 昇順）。トグル基準もリセットする（#540 経路B P2）。
        state.requested_sort = None;
        // 新規一覧では即時フィルタの選択バックアップも破棄する（#642）。
        state.filter_sel_backup = None;
        // 旧一覧の hover 行は無効（次の WM_MOUSEMOVE で追従し直す）。
        state.hot_index = None;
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
        // 検索結果の「場所」列（#653）の有無は現在の表示状態を維持する。
        let count = state.model.as_ref().map_or(0, |m| m.count());
        let mut metrics = build_metrics_for(
            state.mode,
            dpi,
            state.show_location,
            state.visible_columns.as_deref(),
        );
        // 列幅の上書き（#834）は 96dpi 論理 px。新 DPI で換算し直して維持する。
        apply_width_overrides(&mut metrics.columns, &state.column_widths, dpi);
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
        // グリッドモードはセル寸法・列数を新 DPI/幅で作り直す（#535）。
        sync_grid_layout(state);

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

    /// 現在の表示モード（#535）。ビュー未初期化なら `None`。
    pub fn view_mode(&self) -> Option<ViewMode> {
        unsafe { state_mut(self.handle) }.map(|s| s.mode)
    }

    /// コンテンツペインの表示モードを List ⇄ Grid で切り替える（#535）。
    ///
    /// Tree モード（左ペイン）は別種のビューのため対象外（呼ばれても無視）。件数・ビューポート高・
    /// 選択・チェック・解決済みアイコン/サムネイルは保持し、スクロールは先頭へ戻す（幾何単位が
    /// モード間で異なり px 位置の保存が無意味なため）。列定義・セル寸法を作り直し再描画する。
    /// 生成ゲート（`thumbnails_enabled`）の ON/OFF と再投入は呼び出し側（PaneController）が行う。
    pub fn set_view_mode(&self, mode: ViewMode) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // Tree は content ペインの List/Grid 切替の対象外。
        if state.mode == ViewMode::Tree || mode == ViewMode::Tree || state.mode == mode {
            return;
        }
        state.mode = mode;
        // 「場所」列（#653）は List のみ。Grid では出さない。
        let want_location =
            mode == ViewMode::List && state.model.as_deref().is_some_and(|m| m.has_location());
        state.show_location = want_location;

        let count = state.model.as_deref().map_or(0, |m| m.count());
        let mut metrics = build_metrics_for(
            mode,
            state.dpi,
            want_location,
            state.visible_columns.as_deref(),
        );
        // List へ戻したとき保存済みの列幅（#834）を維持する（Grid は列無しで no-op）。
        apply_width_overrides(&mut metrics.columns, &state.column_widths, state.dpi);
        let mut layouter = Layouter::new(metrics.clone());
        layouter.set_item_count(count);
        layouter.set_viewport_height(state.viewport_height);

        state.headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        state.metrics = metrics;
        state.layouter = layouter;
        // グリッドなら幾何（モード・セル寸法・列数）を反映、List なら Detail へ戻す。
        sync_grid_layout(state);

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

    /// 非同期に生成されたサムネイル（所有 `HBITMAP`）を安定 ID キーでビュー側 LRU キャッシュへ
    /// 格納する（#534 Phase 3）。実描画（グリッド/大アイコン）は #535 のため、ここでは格納のみ
    /// で invalidate はしない（詳細表示にサムネイルは出さない）。ビュー未初期化時は `_thumb` を
    /// drop して `HBITMAP` を解放する。
    ///
    /// 戻り値は容量超過で退避された安定 ID の一覧。呼び出し側はこれを解決層の `resolved` から外し、
    /// 再可視化時に再投入できるようにする（キャッシュ miss で二度と復元できない事態を防ぐ, #534）。
    pub fn apply_resolved_thumbnail(
        &self,
        source_id: usize,
        thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            // ビュー破棄後など: thumb はここで drop され HBITMAP が解放される。
            return Vec::new();
        };
        state.thumbnails.insert(source_id, thumb)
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
        // `drop_override` はアイコン（拡張子依存）、`drop_thumbnail` はサムネイル（内容/パス依存）の
        // 無効化フラグ。内容更新（サイズ/日時変化）はアイコン不変でもサムネイルは変わり得るため
        // 独立させる（#534）。
        let (applied, drop_override, drop_thumbnail): (ListDiffApplied, bool, bool) = {
            let flat = state.model.as_deref_mut()?.as_flat_mut()?;
            match diff {
                ListDiff::Insert(item) => {
                    let name = item.name.clone();
                    // 既に同名があれば重複挿入を避け内容更新として扱う（ADDED の重複/競合救済）。
                    if let Some(source_id) = flat.source_id_of(&name) {
                        let old_disp = flat.visible_index_of(source_id);
                        flat.update_item(&name, item)?;
                        let new_disp = flat.visible_index_of(source_id);
                        // 内容更新扱い: アイコンは維持、サムネイルは無効化。
                        (
                            ListDiffApplied {
                                old_pos: old_disp,
                                new_pos: new_disp,
                                source_id,
                            },
                            false,
                            true,
                        )
                    } else {
                        let pos = flat.insert_item(item);
                        // `pos` は `order` 上の位置。フィルタ有効時は表示順 index と食い違うため、
                        // 表示順依存の stable_id ではなく order 直参照で安定 ID を得る（#642）。
                        let source_id = flat.source_id_at_order(pos)?;
                        let new_disp = flat.visible_index_of(source_id);
                        // 新規追加: 旧アイコン・旧サムネイルは存在しないので無効化不要。
                        (
                            ListDiffApplied {
                                old_pos: None,
                                new_pos: new_disp,
                                source_id,
                            },
                            false,
                            false,
                        )
                    }
                }
                ListDiff::Remove(name) => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.remove_item(&name)?;
                    // 削除アイテムの解決済みアイコン・サムネイルを破棄。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: None,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
                ListDiff::Update { name, item } => {
                    let source_id = flat.source_id_of(&name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.update_item(&name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // 内容更新（サイズ/日時）ではアイコンは不変なので override は維持。ただし内容依存の
                    // サムネイルは変わり得るため無効化する（#534）。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        false,
                        true,
                    )
                }
                ListDiff::Rename { old_name, item } => {
                    let source_id = flat.source_id_of(&old_name)?;
                    let old_disp = flat.visible_index_of(source_id);
                    flat.rename_item(&old_name, item)?;
                    let new_disp = flat.visible_index_of(source_id);
                    // 拡張子が変わるとアイコンが変わり得るため override を破棄し再解決させる。
                    // パス変化でサムネイルも無効化する。
                    (
                        ListDiffApplied {
                            old_pos: old_disp,
                            new_pos: new_disp,
                            source_id,
                        },
                        true,
                        true,
                    )
                }
            }
        };

        if drop_override {
            state.icon_overrides.remove(&applied.source_id);
        }
        if drop_thumbnail {
            // サムネイルは拡張子でなく内容/パスに依存する。削除・内容更新・改名で確実に無効化し、
            // 旧 HBITMAP を解放する。再解決は呼び出し側の remove_role_item→再投入で行われ、Icon
            // フォールバックで戻っても旧サムネイルが残らない（#534 PR レビュー指摘）。
            state.thumbnails.remove(applied.source_id);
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
        // 検索結果の「場所」列（#653）の有無・可視カラム（#836）は現在の表示状態を維持する。
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
        );
        apply_width_overrides(&mut metrics.columns, &state.column_widths, state.dpi);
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

    /// ユーザーが選んだ「表示する列（可視カラム）」を適用する（#836）。`columns` は基本列
    /// （Name/Size/Type/Modified）の集合で、`None` は既定＝全列表示へ戻す。Name は必須のため
    /// 内部で必ず含められ、列順は正準順（Name→Size→Type→Modified）に正規化される。検索結果の
    /// 「場所」列（#653）は別軸のため本設定では制御しない（現在の表示状態を維持して末尾に付く）。
    ///
    /// 列構成のみ変え、件数・スクロール量・選択・モデルは保持する（再列挙は不要。既存の
    /// `ItemRoles` から各セルテキストを引くだけ）。List モード以外では可視集合を記憶するのみで
    /// 現在の列（ツリー=名前1列 / グリッド=列無し）は変えない。
    pub fn set_visible_columns(&self, columns: Option<Vec<Column>>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // 記憶は正準順・Name 必須で正規化する。既定（全列）は `None` として保持し、TOML/メニューの
        // 表現とも一致させる。
        state.visible_columns = columns.map(|cols| normalize_visible_columns(Some(&cols)));
        // 列を持つのは List モードのみ。Tree/Grid は列構成を変えず記憶だけ更新する。
        if state.mode != ViewMode::List {
            return;
        }
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
        );
        // 可視カラムの切替で列を作り直しても、ユーザーが変更した列幅（#834）を維持する。
        apply_width_overrides(&mut metrics.columns, &state.column_widths, state.dpi);
        state.headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();
        state.layouter.set_columns(metrics.columns.clone());
        state.metrics = metrics;
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 現在の実効的な可視カラム（基本列の集合）を正準順で返す（#836）。既定（未設定）は全基本列
    /// （Name/Size/Type/Modified）。検索結果の「場所」列（#653）は別軸のため含めない。列選択メニューの
    /// チェック状態や、トグルの基準集合として親（`PaneController`）が使う。
    pub fn visible_columns(&self) -> Vec<Column> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return BASE_COLUMNS.to_vec();
        };
        normalize_visible_columns(state.visible_columns.as_deref())
    }

    /// スクリーン座標 `(screen_x, screen_y)` が List モードの列ヘッダー帯の内側かを返す（#836）。
    /// 列選択メニュー（ヘッダー右クリック）を出すべきかの判定に親（`WM_CONTEXTMENU`）が使う。
    /// Tree/Grid モード（ヘッダー無し）や範囲外は `false`。
    pub fn point_in_header(&self, screen_x: i32, screen_y: i32) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        if state.mode != ViewMode::List {
            return false;
        }
        let header_h = state.metrics.header_height;
        if header_h <= 0 {
            return false;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // スクリーン→クライアント変換。失敗（ウィンドウ無効等）は帯外扱い。
        if unsafe { ScreenToClient(self.handle, &mut pt) }.0 == 0 {
            return false;
        }
        pt.y >= 0 && pt.y < header_h && pt.x >= 0 && pt.x < state.layouter.total_columns_width()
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
        dnd::list_folder_index_at(state, x, y)
    }

    /// 内部 D&D（#587）。クライアント座標 `(x, y)` のツリーノードハンドルを返す（tree モードのみ）。
    pub fn node_at(&self, x: i32, y: i32) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::tree_node_at(state, x, y)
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

    /// 保存済みの列幅（#834・`ViewProperties.column_widths` 由来）をこのビューへ適用する。
    /// `widths` は列 config キー（"name" 等）→ **96dpi 論理 px**。未知キー・場所列キーは無視する。
    /// 上書きを ViewState に保持し、以後の列再構築（mode 切替・DPI 変更）でも維持する。ナビゲーション
    /// 完了時に親（`PaneController`）が解決済みの値で呼ぶ。空マップならクリア（全列ハードコード既定）。
    pub fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let mut overrides = HashMap::new();
        for (key, &w) in widths {
            // 場所列（#653）は検索専用の別軸で幅を永続化しないため、キーがあっても無視する。
            if let Some(col) = Column::from_config_str(key).filter(|c| *c != Column::Location) {
                overrides.insert(col, w.max(COL_MIN_WIDTH));
            }
        }
        // 変化が無ければ再構築を避ける（毎ナビの無駄な invalidate 抑止）。
        if state.column_widths == overrides {
            return;
        }
        state.column_widths = overrides;
        // 現在の列定義へ即反映する（List のみ効果あり。Tree/Grid は列が無く実質 no-op）。可視カラム
        // （#836）のフィルタも尊重したうえで幅を上書きする。
        let mut metrics = build_metrics_for(
            state.mode,
            state.dpi,
            state.show_location,
            state.visible_columns.as_deref(),
        );
        apply_width_overrides(&mut metrics.columns, &state.column_widths, state.dpi);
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

    /// 列リサイズ確定時に親へ渡す列幅マップ（#834）を取り出す（取り出すとクリア）。親
    /// （`listview_notify_handler`）が `ILVN_COLUMN_RESIZED` 受信時に呼び、config へ保存する。
    /// 値は保存対象列（`Column::as_config_str` が `Some` の列）の **96dpi 論理 px**。
    pub fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_column_widths.take()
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
    fn apply_resolved_thumbnail(
        &self,
        source_id: usize,
        thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        self.apply_resolved_thumbnail(source_id, thumb)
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
    fn view_mode(&self) -> Option<ViewMode> {
        self.view_mode()
    }
    fn set_view_mode(&self, mode: ViewMode) {
        self.set_view_mode(mode)
    }
    fn set_visible_columns(&self, columns: Option<Vec<Column>>) {
        self.set_visible_columns(columns)
    }
    fn visible_columns(&self) -> Vec<Column> {
        self.visible_columns()
    }
    fn point_in_header(&self, screen_x: i32, screen_y: i32) -> bool {
        self.point_in_header(screen_x, screen_y)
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
    fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        self.apply_saved_column_widths(widths);
    }
    fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        self.take_pending_column_widths()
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
    use crate::presentation::theme::TextStyle;

    // リストビュー本文はタイプランプの Body（Segoe UI Variable Text 14px）。
    // dpi は本ビュー固有の解決値のため theme.dpi ではなく引数を用いる。
    let font = crate::presentation::theme::typography::create_font(
        TextStyle::Body,
        dpi,
        theme.font_family.as_deref(),
        theme.font_size,
    );
    if font.is_invalid() {
        Err(windows::core::Error::from_thread())
    } else {
        Ok(font)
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

/// ウィンドウプロシージャ本体。
///
/// メッセージ処理そのものは [`dispatch`] が行い、ここでは処理後にコマンド対象の変化を
/// 見て親へ通知する（#677）。選択を変えうるメッセージは クリック・キー・全選択など多岐に
/// わたるため、個々のハンドラへ通知を書き足すのではなく、出口 1 箇所で差分を見る。
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = unsafe { dispatch(hwnd, msg, wparam, lparam) };
    unsafe { notify_command_target_if_changed(hwnd) };
    result
}

/// コマンド対象の要約が前回通知時から変わっていれば `ILVN_COMMAND_TARGET_CHANGED` を送る。
///
/// `notify_parent` は親へ同期送信し、親はその中でこのビューを読み返す（可否の再計算）。
/// `ViewState` の借用を先に閉じてから通知するのはそのため。
unsafe fn notify_command_target_if_changed(hwnd: HWND) {
    let summary = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let summary = command_target_summary(state);
        if state.last_command_target == summary {
            return;
        }
        state.last_command_target = summary;
        summary
    };
    let _ = summary;
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COMMAND_TARGET_CHANGED);
}

unsafe extern "system" fn dispatch(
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
                    renderer::paint(hwnd, state);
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
                    // グリッドモードは幅が変わると列数が変わるため反映する（#535）。
                    sync_grid_layout(state);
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
                    // グリッドはセル高が大きく、そのまま notch あたり 3 セルだと速すぎるため、
                    // 詳細表示の 1 行相当（スケール後 ROW_HEIGHT）を 1 ステップにする（#535）。
                    let row_h = if state.mode == ViewMode::Grid {
                        (ROW_HEIGHT * state.dpi as i32 / 96).max(1)
                    } else {
                        state.metrics.row_height
                    };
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
                dnd::on_autoscroll_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == AUTOEXPAND_TIMER_ID => {
                dnd::on_autoexpand_tick(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                // 列リサイズ（#834）進行中はヘッダー境界ドラッグに追従する（最優先）。
                if state_mut(hwnd).is_some_and(|s| s.col_resize.is_some()) {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    update_column_resize(hwnd, x);
                    LRESULT(0)
                }
                // 内部 D&D（#587）進行中のみドラッグ追従。それ以外は既定処理。
                else if state_mut(hwnd).is_some_and(|s| s.dragging) {
                    dnd::on_drag_move(hwnd, wparam.0);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.rdrag.is_some()) {
                    // 右ボタンドラッグ（#590）: 閾値超えの移動で右ドラッグを開始する。
                    dnd::maybe_begin_right_drag(hwnd);
                    LRESULT(0)
                } else {
                    // hover 行の追跡（#731）。
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    on_hover_move(hwnd, x, y);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_MOUSELEAVE => {
                // カーソルがビューを離れたら hover を消す（#731）。
                if let Some(state) = state_mut(hwnd) {
                    state.mouse_tracking = false;
                    if let Some(old) = state.hot_index.take() {
                        invalidate_row(hwnd, state, old);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // 列リサイズ（#834）を確定し、親へ列幅保存を通知する。
                if state_mut(hwnd).is_some_and(|s| s.col_resize.is_some()) {
                    if finish_column_resize(hwnd) {
                        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COLUMN_RESIZED);
                    }
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.dragging) {
                    dnd::finish_drag(hwnd, wparam.0);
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
                } else if column_resize_cursor_wanted(hwnd) {
                    // 列境界グリップ上／列リサイズ中は左右リサイズカーソル（#834）。
                    let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                    SetCursor(Some(cursor));
                    LRESULT(1)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_CAPTURECHANGED => {
                // キャプチャを失ったらドラッグを安全に中断する（ハイライト消去・カーソル復帰）。
                // 右ボタンドラッグの保留中なら破棄する（#590）。列リサイズ（#834）も中断する
                // （確定は WM_LBUTTONUP 側で col_resize を take 済みのため、ここに残るのは横取り等の
                // 異常系だけ。幅は最後に反映済みの状態で確定させず捨てる）。
                if let Some(state) = state_mut(hwnd) {
                    state.rdrag = None;
                    state.col_resize = None;
                }
                dnd::cancel_drag(hwnd);
                LRESULT(0)
            }
            m if m == ILVM_DRAG_OVER => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // wparam ＝ ドロップ可否（1 で可）。可否に依らず自動スクロールは動かす。
                dnd::on_drag_over_target(hwnd, x, y, wparam.0 != 0);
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
                // 列ヘッダー境界のグリップを掴んだら列リサイズを開始する（#834）。ソート判定より
                // 先に見て、境界上ではソートせずリサイズを優先する。
                if let Some(col) = state_mut(hwnd).and_then(|s| resize_target_at(s, x, y)) {
                    begin_column_resize(hwnd, col, x);
                    return LRESULT(0);
                }
                // 列ヘッダー上のクリックはソート要求（#540 Phase 2）。トグルを計算して保留に立て、
                // 借用を手放してから親へ通知する。行のクリック処理（選択変更・D&D）には進めない。
                if header_click_to_pending_sort(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // 内部 D&D（#587）: 行上で押されたら DragDetect で閾値超えの移動を待つ。閾値を
                // 超えたら通常クリック（選択変更）を行わずにドラッグを開始し、複数選択を保持する。
                let grabbed = state_mut(hwnd).and_then(|s| dnd::drag_candidate_index(s, x, y));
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
                        if !dnd::try_begin_external_drag(hwnd, false) {
                            dnd::begin_drag(hwnd, grabbed);
                        }
                        return LRESULT(0);
                    }
                }
                if let Some(state) = state_mut(hwnd) {
                    let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                    let shift = wparam.0 & MK_SHIFT_BIT != 0;
                    input::handle_click(hwnd, state, x, y, ctrl, shift);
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
                let grabbed = state_mut(hwnd).and_then(|s| dnd::drag_candidate_index(s, x, y));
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
                        Some(LPARAM(dnd::pack_point(screen.x, screen.y))),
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
                // コンテンツペイン（List/Grid, #535）のダブルクリックは活性化を親へ通知する。
                let is_content = state_mut(hwnd)
                    .is_some_and(|s| matches!(s.mode, ViewMode::List | ViewMode::Grid));
                if let Some(state) = state_mut(hwnd) {
                    input::handle_dblclick(hwnd, state, x, y);
                }
                notify_expand_if_pending(hwnd);
                notify_tree_expansion_changed_if_pending(hwnd);
                notify_tree_select_if_changed(hwnd);
                notify_viewport_changed(hwnd);
                // List/Grid モードのダブルクリックは項目の活性化（フォルダ進入・実行）を親へ通知する。
                if is_content {
                    notify_activated(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                // 内部 D&D（#587）中の Esc はドラッグを中断する。
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| s.dragging) {
                    let _ = ReleaseCapture();
                    dnd::cancel_drag(hwnd);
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
                    input::handle_keydown(hwnd, state, vk);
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

/// カーソルがビューを離れたら `WM_MOUSELEAVE` を受け取れるよう `TrackMouseEvent` を購読する
/// （未購読時のみ）。hover を確実に消すための前提（#731）。
fn ensure_mouse_leave_tracked(hwnd: HWND, state: &mut ViewState) {
    if state.mouse_tracking {
        return;
    }
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
        state.mouse_tracking = true;
    }
}

/// hover 行を `hot` へ更新し、変化した行（旧・新）だけ部分再描画する（#731）。同一なら何もしない。
fn apply_hot(hwnd: HWND, state: &mut ViewState, hot: Option<usize>) {
    if hot == state.hot_index {
        return;
    }
    let old = std::mem::replace(&mut state.hot_index, hot);
    if let Some(old) = old {
        invalidate_row(hwnd, state, old);
    }
    if let Some(new) = hot {
        invalidate_row(hwnd, state, new);
    }
}

/// 現在のカーソル位置がビュー内なら直下の行インデックスを、ビュー外なら `None` を返す（#731）。
fn cursor_hot_index(hwnd: HWND, state: &ViewState) -> Option<usize> {
    let mut pt = POINT::default();
    let inside = unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            false
        } else {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
        }
    };
    inside
        .then(|| state.layouter.hit_test(pt.x, pt.y))
        .flatten()
}

/// マウス移動（`WM_MOUSEMOVE`）で hover 行を追跡する（#731）。カーソルがビューを離れたときに
/// hover を消せるよう、`WM_MOUSELEAVE` を購読しておく。
fn on_hover_move(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    ensure_mouse_leave_tracked(hwnd, state);
    let hot = state.layouter.hit_test(x, y);
    apply_hot(hwnd, state, hot);
}

/// レイアウタの現在位置をスクロールバーへ反映し、再描画する。
///
/// スクロールはカーソルを動かさないため `WM_MOUSEMOVE` が届かず、放置すると hover 背景が
/// スクロール前の行に取り残される。`sync_scroll_pos` を通る全経路（ホイール／スクロールバー／
/// PageDown・矢印移動の `ensure_visible`／`select_node` 等）で hover をカーソル直下へ追従させる
/// ため、ここで一元的に hit-test し直す。カーソルがビュー外なら hover をクリアする（#731 レビュー）。
fn sync_scroll_pos(hwnd: HWND, state: &mut ViewState) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        nPos: state.layouter.scroll_offset(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
    let hot = cursor_hot_index(hwnd, state);
    if hot.is_some() {
        ensure_mouse_leave_tracked(hwnd, state);
    }
    apply_hot(hwnd, state, hot);
    unsafe {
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

/// クライアント座標 `(x, y)` が List ヘッダー帯のいずれかの列右端グリップ内なら、その列
/// インデックスを返す（#834）。ヘッダー無し（Tree/Grid）・帯の外・列外は `None`。境界の
/// 左右どちら側からでも掴める（Explorer 相当）。左端の列左境界（x=0）はリサイズ対象にしない。
fn resize_target_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    resize_hit(
        &state.metrics.columns,
        state.metrics.header_height,
        state.dpi,
        x,
        y,
    )
}

/// [`resize_target_at`] の純粋部分（テスト可能）。列右端グリップ内なら列インデックスを返す。
fn resize_hit(
    columns: &[ColumnSpec],
    header_height: i32,
    dpi: u32,
    x: i32,
    y: i32,
) -> Option<usize> {
    if header_height <= 0 || y < 0 || y >= header_height || columns.is_empty() {
        return None;
    }
    let grip = (COL_RESIZE_GRIP * dpi as i32 / 96).max(1);
    let mut right = 0;
    for (i, spec) in columns.iter().enumerate() {
        right += spec.width;
        if (x - right).abs() <= grip {
            return Some(i);
        }
    }
    None
}

/// device px の列幅を 96dpi 論理 px（config 保存単位）へ戻す（#834）。最小幅でクランプする。
fn logical_width(device_width: i32, dpi: u32) -> i32 {
    (device_width * 96 / dpi as i32).max(COL_MIN_WIDTH)
}

/// 列リサイズを開始する（#834）。`col_index` 列の右端グリップを掴んだ `WM_LBUTTONDOWN` で呼ぶ。
/// 開始 x と現在幅を控え、マウスキャプチャを取る。
fn begin_column_resize(hwnd: HWND, col_index: usize, x: i32) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let Some(spec) = state.metrics.columns.get(col_index) else {
            return;
        };
        state.col_resize = Some(ColResize {
            col_index,
            start_x: x,
            orig_width: spec.width,
        });
    }
    unsafe {
        SetCapture(hwnd);
    }
}

/// 列リサイズ中の `WM_MOUSEMOVE`（#834）。開始幅＋Δを最小幅でクランプして対象列へ反映し再描画する。
fn update_column_resize(hwnd: HWND, x: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(resize) = state.col_resize else {
        return;
    };
    let min_w = (COL_MIN_WIDTH * state.dpi as i32 / 96).max(1);
    let new_w = (resize.orig_width + (x - resize.start_x)).max(min_w);
    match state.metrics.columns.get_mut(resize.col_index) {
        Some(spec) if spec.width != new_w => spec.width = new_w,
        _ => return, // 対象列消失・幅不変なら再描画不要。
    }
    state.layouter.set_columns(state.metrics.columns.clone());
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// 列リサイズを確定する（#834）。**変更した 1 列のみ**の現在幅を override（96dpi 論理 px）へ反映し、
/// 同じ 1 列だけを親通知用の pending 列幅マップへ載せ、キャプチャを解放する。未変更列を載せると
/// フォルダー個別値として固定され `resolved_column_widths` の列単位フォールバック（未指定列は
/// グローバル既定へ）が壊れるため、必ずドラッグした列だけを保存する（部分 upsert）。確定したら
/// `true`（呼び出し側が `ILVN_COLUMN_RESIZED` を親へ送る）。リサイズ中でなければ `false`。
fn finish_column_resize(hwnd: HWND) -> bool {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let Some(resize) = state.col_resize.take() else {
            return false;
        };
        if let Some(spec) = state.metrics.columns.get(resize.col_index) {
            let logical = logical_width(spec.width, state.dpi);
            state.column_widths.insert(spec.column, logical);
            // 場所列（#653）は検索専用で幅を永続化しない。それ以外の列だけ、その 1 列だけを
            // pending に載せる（部分 upsert で未変更列のフォールバックを維持）。
            if spec.column != Column::Location {
                state.pending_column_widths = Some(std::collections::BTreeMap::from([(
                    spec.column.as_config_str().to_string(),
                    logical,
                )]));
            }
        }
    }
    unsafe {
        let _ = ReleaseCapture();
    }
    true
}

/// 列境界の左右リサイズカーソル（`IDC_SIZEWE`）を出すべきか（#834）。リサイズ中は常に真。
/// それ以外はカーソル現在位置を取り直し（`WM_SETCURSOR` はヒット位置を持たない）、列右端
/// グリップ上なら真。
fn column_resize_cursor_wanted(hwnd: HWND) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    if state.col_resize.is_some() {
        return true;
    }
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            return false;
        }
    }
    resize_target_at(state, pt.x, pt.y).is_some()
}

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
    // ソート非対応の列（場所列 #653）はヘッダークリックを無視する。
    let Some(role) = spec.column.sort_role() else {
        return false;
    };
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
        let m96 = build_metrics(96, false, None);
        assert_eq!(m96.row_height, ROW_HEIGHT);
        assert_eq!(m96.header_height, HEADER_HEIGHT);
        assert_eq!(m96.columns.len(), 4);
        assert_eq!(m96.columns[0].width, COL_NAME_WIDTH);

        let m144 = build_metrics(144, false, None); // 150%
        assert_eq!(m144.row_height, ROW_HEIGHT * 144 / 96);
        assert_eq!(m144.columns[0].width, COL_NAME_WIDTH * 144 / 96);
    }

    #[test]
    fn size_column_is_right_aligned() {
        let m = build_metrics(96, false, None);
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
        assert_eq!(
            build_metrics_for(ViewMode::List, 96, false, None)
                .columns
                .len(),
            4
        );
        assert_eq!(
            build_metrics_for(ViewMode::Tree, 96, false, None).header_height,
            0
        );
    }

    #[test]
    fn build_metrics_appends_location_column_when_requested() {
        // 検索結果表示（#653）: 場所列を末尾（更新日時の後）に追加する。
        let m = build_metrics(96, true, None);
        assert_eq!(m.columns.len(), 5);
        assert_eq!(m.columns[3].column, Column::Modified);
        assert_eq!(m.columns[4].column, Column::Location);
        assert!(!m.columns[4].right_aligned);
        // 場所列なしは従来どおり 4 列。
        assert_eq!(build_metrics(96, false, None).columns.len(), 4);
    }

    #[test]
    fn build_metrics_filters_to_visible_columns() {
        // #836: 可視集合で基本列を取捨する。Name/Modified のみ指定 → 正準順で 2 列。
        let m = build_metrics(96, false, Some(&[Column::Modified, Column::Name]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, Column::Name, "Name は先頭・正準順");
        assert_eq!(m.columns[1].column, Column::Modified);
    }

    #[test]
    fn build_metrics_forces_name_column_even_if_omitted() {
        // Name を含まない集合でも Name は必須で残る（列ゼロを防ぐ）。
        let m = build_metrics(96, false, Some(&[Column::Size]));
        assert_eq!(m.columns[0].column, Column::Name);
        assert_eq!(m.columns[1].column, Column::Size);
        assert_eq!(m.columns.len(), 2);
        // 空集合でも最低 Name 1 列。
        let empty = build_metrics(96, false, Some(&[]));
        assert_eq!(empty.columns.len(), 1);
        assert_eq!(empty.columns[0].column, Column::Name);
    }

    #[test]
    fn build_metrics_visible_columns_keeps_location_when_searching() {
        // 可視集合（Name のみ）でも検索の場所列（#653）は別軸として末尾に付く。
        let m = build_metrics(96, true, Some(&[Column::Name]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, Column::Name);
        assert_eq!(m.columns[1].column, Column::Location);
    }

    #[test]
    fn normalize_visible_columns_dedups_and_orders() {
        // 重複除去・正準順・Location 除外・Name 必須。
        assert_eq!(normalize_visible_columns(None), BASE_COLUMNS.to_vec());
        assert_eq!(
            normalize_visible_columns(Some(&[
                Column::Modified,
                Column::Modified,
                Column::Name,
                Column::Location,
            ])),
            vec![Column::Name, Column::Modified],
        );
    }

    // ============================================================
    // 列幅ドラッグ変更 / 永続化（#834）
    // ============================================================

    #[test]
    fn apply_width_overrides_scales_and_clamps() {
        // 列は本番同様に対象 DPI（144=150%）で生成し、同 DPI で上書きを適用する。
        let mut cols = build_metrics(144, false, None).columns;
        let overrides = HashMap::from([
            (Column::Name, 320),
            (Column::Size, 5), // 最小幅未満 → COL_MIN_WIDTH へクランプ
        ]);
        apply_width_overrides(&mut cols, &overrides, 144);
        assert_eq!(cols[0].width, 320 * 144 / 96); // name（論理320→device）
        assert_eq!(cols[1].width, COL_MIN_WIDTH * 144 / 96); // size クランプ後
        // 未指定列（type/modified）は既定のまま（DPI スケール済み）。
        assert_eq!(cols[2].width, COL_TYPE_WIDTH * 144 / 96);
        assert_eq!(cols[3].width, COL_MODIFIED_WIDTH * 144 / 96);
    }

    #[test]
    fn apply_width_overrides_empty_is_noop() {
        let mut cols = build_metrics(96, false, None).columns;
        let before = cols.clone();
        apply_width_overrides(&mut cols, &HashMap::new(), 192);
        assert_eq!(cols, before);
    }

    #[test]
    fn resize_hit_detects_column_boundaries() {
        // 96dpi・4列（name240 size100 type120 modified152）。右端は 240/340/460/612。
        let cols = build_metrics(96, false, None).columns;
        let header_h = 28;
        // name 右端 240 ちょうど・±grip(5) 内。
        assert_eq!(resize_hit(&cols, header_h, 96, 240, 5), Some(0));
        assert_eq!(resize_hit(&cols, header_h, 96, 236, 5), Some(0)); // 左側から
        assert_eq!(resize_hit(&cols, header_h, 96, 245, 5), Some(0)); // 右側から
        // size 右端 340。
        assert_eq!(resize_hit(&cols, header_h, 96, 340, 5), Some(1));
        // 境界から離れた列中央（120）はヒットしない。
        assert_eq!(resize_hit(&cols, header_h, 96, 120, 5), None);
        // ヘッダー帯の外（y >= header_h）はヒットしない。
        assert_eq!(resize_hit(&cols, header_h, 96, 240, header_h), None);
        // ヘッダー無し（Tree/Grid）はヒットしない。
        assert_eq!(resize_hit(&cols, 0, 96, 240, 0), None);
        assert_eq!(resize_hit(&[], header_h, 96, 0, 5), None);
    }

    #[test]
    fn logical_width_delogicalizes_and_clamps() {
        // device px → 96dpi 論理 px（240*144/96=360 → 360*96/144=240）。
        assert_eq!(
            logical_width(COL_NAME_WIDTH * 144 / 96, 144),
            COL_NAME_WIDTH
        );
        assert_eq!(
            logical_width(COL_SIZE_WIDTH * 144 / 96, 144),
            COL_SIZE_WIDTH
        );
        // 等倍 DPI はそのまま。
        assert_eq!(logical_width(200, 96), 200);
        // 最小幅未満はクランプ。
        assert_eq!(logical_width(10, 96), COL_MIN_WIDTH);
    }

    #[test]
    fn cell_text_maps_each_column() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            type_text: "TXT".into(),
            modified_text: "2026/05/30 12:00".into(),
            location_text: "reports\\2024".into(),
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
        assert_eq!(cell_text(Column::Location, &roles), "reports\\2024");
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
