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

use crate::application::folder_compare::{CompareCriteria, FolderIndex};
use crate::application::item_model::{GroupKey, GroupSpan, IconRef, ItemModel, SortRole, SortSpec};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewportRange;
use crate::domain::file_system::FileItem;
use crate::domain::suspicious_name::display_safe;
use crate::presentation::components::info_tip::{
    self, InfoTip, InfoTipContent, TipPalette, TipThumbCache, TipThumbRequest,
};
use crate::presentation::components::specs::{
    DropDestination, DropEffectKind, ListDiff, ListDiffApplied, PendingDrop,
};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::icon_helper;
use crate::presentation::itemviews::columns::{self, ColumnId};
use crate::presentation::itemviews::controller::{
    AccessibleSelect, InputOutcome, ItemListController, NavKey, accessible_select_keeps_single,
};
use crate::presentation::itemviews::layouter::{
    ColumnSpec, GridMetrics, GridSpot, GroupLayout, LayoutMetrics, LayoutMode, Layouter, Rect,
    RowKind,
};
use crate::presentation::itemviews::selection_manager::{
    ItemChanges, SelectionManager, SelectionSnapshot,
};
use crate::presentation::keyboard::binding;
use crate::presentation::motion::{self, FadeClock, HoverFade};
use crate::presentation::theme::{ColorTokens, Theme, ThemeMode};
use crate::presentation::windows::window_state::{
    CaptureUndo, FileOperationController, MarkMemoryController, WindowState,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::AlphaBlend;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_OVER, BACKGROUND_MODE, BLENDFUNCTION, BeginPaint, BitBlt, ClientToScreen,
    CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn, FrameRect, HFONT,
    HGDIOBJ, HPEN, IntersectClipRect, PAINTSTRUCT, PS_SOLID, Polygon, Polyline, SRCCOPY,
    ScreenToClient, SelectClipRgn, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ILC_MASK, ILD_TRANSPARENT, ImageList_Create, ImageList_Destroy,
    ImageList_GetIcon, ImageList_ReplaceIcon, NMHDR, SetScrollInfo, SetWindowTheme, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    DragDetect, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DrawIconEx, GA_ROOT, GWLP_USERDATA, GetAncestor, GetClassNameW, GetClientRect,
    GetCursorPos, GetDlgCtrlID, GetParent, GetWindowLongPtrW, HCURSOR, HICON, HMENU, IDC_ARROW,
    IDC_NO, IDC_SIZEWE, KillTimer, LoadCursorW, MoveWindow, OBJID_CLIENT, RegisterClassW,
    SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
    SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE, SW_HIDE, SW_INVALIDATE,
    SW_SHOW, ScrollWindowEx, SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NOTIFY, WM_PAINT,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER,
    WM_USER, WM_VSCROLL, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
    WS_VSCROLL, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

mod accessible;
mod auto_hide;
mod autofit;
mod dnd;
mod gesture;
mod group_focus;
mod inline_edit;
mod input;
mod label_layout;
mod node_ops;
mod placeholder;
mod ports;
mod renderer;
mod rubber_band;
mod scroll_markers;
mod search_highlight;
mod selection_ops;
mod uia;
mod view_ops;

/// フラグはプロセス全体で 1 つなので、触るテストは RAII ガードで直列化する（#1422）。
#[cfg(test)]
pub(crate) use auto_hide::AutoHideGuard;
/// 列の自動非表示（#1422）のプロセス全体フラグ。設定の反映は
/// `ViewSettingsController::apply_auto_hide_columns` から行う。
pub use auto_hide::{auto_hide_columns_enabled, set_auto_hide_columns_enabled};
/// フラグはプロセス全体で 1 つなので、触るテストは RAII ガードで直列化する（#1829）。
#[cfg(test)]
pub(crate) use autofit::AutoFitGuard;
/// 常時オートフィット（#1829）のプロセス全体フラグ。設定の反映は
/// `ViewSettingsController::apply_auto_fit_columns` から行う。
pub use autofit::{auto_fit_columns_enabled, set_auto_fit_columns_enabled};

#[cfg(test)]
pub(crate) use input::CursorWrapGuard;
/// 一覧の端で ↑↓ が反対の端へ回り込むか（#1482）のプロセス全体フラグ。
/// 設定の反映は起動時と `SettingsChanged` で行う。
pub use input::{cursor_wrap_enabled, set_cursor_wrap};

pub use placeholder::ViewPlaceholder;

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
/// 副ソートキー（#1462）の序数（「2」「3」）が三角の左で占める予約幅（96 DPI 基準）。数字 1 桁＋余白。
/// 副キーの列はテキスト右端をこの分だけさらに詰める。オートフィットの下限は列がいつ副キーに
/// なっても省略されないよう、常にこの幅を見込む。
const SORT_ORDINAL_WIDTH: i32 = 10;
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
/// ラバーバンド（#838）の選択矩形の塗りの不透明度（0〜255）。Explorer の選択矩形と同じく、
/// 囲んだ行が透けて見える程度に薄くアクセント色を乗せる。枠は不透明の 1px。
const RUBBER_BAND_FILL_ALPHA: u8 = 48;

/// `WM_LBUTTONDOWN` の wparam に入る修飾キーフラグ（`MK_CONTROL` / `MK_SHIFT`）。
/// カスタムアイコン（クラウド SVG 等）の iIcon オフセット。この値以上の iIcon は
/// システムイメージリストではなく `custom_image_list` の `iIcon - CUSTOM_ICON_BASE`
/// 番目を指す。システムリストの実 index（数千程度）と衝突しない十分大きな値。
///
/// シェルが `SHGFI_OVERLAYINDEX` で返す生の `iIcon` は上位 8bit にオーバーレイ索引を持ち
/// この値と重なるため、オーバーレイは索引と分けて
/// [`IconRef`](crate::application::item_model::IconRef) で持ち回る（#898）。
const CUSTOM_ICON_BASE: i32 = 1 << 24;

const MK_CONTROL_BIT: usize = 0x0008;
const MK_SHIFT_BIT: usize = 0x0004;

// 列の既定幅（96dpi 論理 px）は列レジストリ（[`columns::default_width`]）を単一の真実源とする
// （#887: Column enum 撤廃で散在していた COL_*_WIDTH 定数を集約）。ここでは Name/Size/Type/Modified/
// Location いずれも `columns::default_width(id)` で引く。

/// details モードでユーザーがトグルできる基本列の**正準順**（#836）を返す。列の表示/非表示を
/// 切り替えても列位置がこの順で安定する（Explorer と同じ挙動）。Name は先頭・必須。検索結果の
/// 「場所」列（#653）はこの集合とは別軸（自動増減）のため含めない。並び順は列レジストリが定義する。
fn base_columns() -> Vec<ColumnId> {
    columns::toggleable_columns().collect()
}

/// 保存済み設定が無いときに表示する列の**正準順**（#1105）。[`base_columns`] からトグル可能だが
/// 既定非表示の列（「状態」列）を除いた集合。既定表示とトグル可否を分けているため、
/// 「メニューには出るが最初は出ない」列を持てる。
fn default_visible_columns() -> Vec<ColumnId> {
    columns::default_columns().collect()
}

/// 列ヘッダー境界のドラッグ判定グリップ幅（片側・96 DPI 基準, #834）。列右端からこの距離以内に
/// カーソルがあれば「境界を掴んだ」とみなしてリサイズを開始する（Explorer 相当の当たり判定）。
const COL_RESIZE_GRIP: i32 = 5;
/// 列をドラッグで縮められる下限幅（96 DPI 基準, #834）。0/負幅で列が消えるのを防ぐ。
/// **名前列だけは別の下限**を使う（[`col_min_width`]）。
const COL_MIN_WIDTH: i32 = 40;

/// 列 `column` を縮められる下限幅（device px, #1911）。
///
/// 名前列は [`renderer::name_col_min_width`]（固定分＋最小テキスト幅）、他の列は
/// [`COL_MIN_WIDTH`] をスケールした値。名前セルはチェックボックスとアイコンのぶんだけ左端が
/// 内側から始まるので、テキストが左端から始まる列と同じ下限を当てるとテキスト矩形が潰れる。
///
/// **列ごとの下限を引くのはここ 1 か所**にして、幅が入る 3 経路——ドラッグ
/// （[`update_column_resize`]）・保存値の適用（[`apply_width_overrides`]）・オートフィット
/// （[`autofit`]）——から呼ぶ。下限の定義が経路ごとに割れると、片方だけ直しても気付けない。
fn col_min_width(column: ColumnId, dpi: u32) -> i32 {
    if column == columns::NAME {
        renderer::name_col_min_width(dpi)
    } else {
        (COL_MIN_WIDTH * dpi as i32 / 96).max(1)
    }
}

// ---- グリッド（大アイコン）表示のセル寸法（96 DPI 基準, #535 / #883）----
//
// サムネイル枠の一辺は段（[`IconSize`]）で変わるため定数を持たず、[`IconSize::thumb_px`] が返す。
// セル寸法も枠から導く（[`IconSize::cell_width`] / [`IconSize::cell_height_px`]）ので、以下は
// 枠のまわりに取る余白だけを定義する。中サイズでは #535 当時の実装値（枠 96・セル幅 120）と
// 一致する。
//
// **ラベル領域の高さだけは定数にしない**（#1624）。ここはフォント 1 行ぶんで、行高はタイプ
// ランプ（#670）とユーザー指定フォントで変わる。96 DPI 基準の定数を DPI 倍する形にすると、
// 行高が変わった時点で追随できず——実際 #535 当時のフォント（行高 15px）の 2 行ぶんだった 34px
// が Body 14px（行高 19px）に合わなくなり、折り返した名前が枠の下端で縦に切られていた。
// 実測した行高（[`crate::presentation::text_draw::line_height`]）を [`ViewState::label`] が
// 持ち回り、ラベル枠・セル高・インラインリネームの `EDIT` はそこから導く。
/// サムネイル枠の左右の余白（片側）。
const GRID_CELL_SIDE_PADDING: i32 = 12;
/// サムネイル枠の上端の余白。
const GRID_CELL_TOP_PADDING: i32 = 8;
/// ラベル領域の下端の余白。
const GRID_CELL_BOTTOM_PADDING: i32 = 6;
/// サムネイル枠とファイル名ラベルの間隔。
const GRID_THUMB_LABEL_GAP: i32 = 4;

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
/// フォーカス行が活性化された（ダブルクリック or Enter）。ネイティブ ListView の
/// `NM_DBLCLK` / `NM_RETURN` 相当。親は [`ItemListView::focused_index`] で対象行を読み、
/// フォルダー進入・アーカイブ進入・ファイル実行を行う。
///
/// ダブルクリック経路はコンテンツペイン（List / Grid）に限るが、**Enter 経路はモードを問わない**
/// ため tree モードのビューも送る。`treeview_notify_handler` はこのコードを処理しないので素通り
/// する（ツリーの進入は `ILVN_TREE_SELECTION_CHANGED` が担う）。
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
///
/// 導出はモードを問わないので **tree モードのビューも送る**（クリック・矢印キーで選択要約が
/// 変わるため）。`treeview_notify_handler` はこのコードを処理しないので素通りする。
pub const ILVN_COMMAND_TARGET_CHANGED: u32 = 0x1B0B;

/// 内部 D&D（#587）。ソースビューでドロップが確定した。親は通知元（`idFrom`）のビューから
/// [`ItemListView::take_pending_drop`] で確定情報（宛先ビュー/座標/操作種別）を引き取り、
/// 選択アイテム群を解決して転送（`submit_transfer`）へ合流する。
pub const ILVN_DROP: u32 = 0x1B09;

/// 列ヘッダーのクリックでソート要求が発生したことを親へ通知する（#540 Phase 2）。
/// 親は [`ItemListView::take_pending_sort`] で確定した [`SortSpec`] を引き取り、
/// ソート（PR-1 は同期、PR-2 は背景ジョブ）を駆動する。
pub const ILVN_HEADER_CLICK: u32 = 0x1B0A;

/// 列幅がヘッダードラッグで変更・確定された（#834）。親は通知元ビューから
/// [`ItemListView::take_pending_column_widths`] で確定した列幅マップを引き取り、アクティブ
/// フォルダーの `ViewProperties.column_widths`（#478 経路）へ保存する。
pub const ILVN_COLUMN_RESIZED: u32 = 0x1B0C;

/// インラインリネーム（#899）が確定した。親は通知元ビューから
/// [`ItemListView::take_pending_rename`] で `(表示 index, 新しい名前)` を引き取り、既存の
/// 改名ジョブ経路（Undo 登録込み）へ流す。無変更・空入力・`Esc` では送らない。
pub const ILVN_RENAME_COMMIT: u32 = 0x1B0D;

/// Ctrl+ホイールで表示段（表示モード＋アイコンサイズ）が変わった（#883）。親は通知元ビューから
/// [`ItemListView::take_pending_icon_size`] で確定した `(ViewMode, IconSize)` を引き取り、
/// サムネイル生成ゲートの更新・再投入と、`ViewProperties`（#478 経路）への保存を行う。
/// ツリー（左ペイン）は段を持たないので送らない。
pub const ILVN_ICON_SIZE_CHANGED: u32 = 0x1B0F;

/// ドラッグ中にフォルダー行へ滞留したのでそのフォルダーへ画面遷移したい（spring-loaded folders,
/// #902）。親は通知元ビューから [`ItemListView::take_pending_spring`] で遷移先の表示インデックス
/// を引き取り、ダブルクリックと同じフォルダー進入経路へ流す。ツリーは展開で完結する（#590）ので
/// このコードを送らない。
pub const ILVN_SPRING_NAVIGATE: u32 = 0x1B0E;

/// グループ見出しの折りたたみ/展開で**可視集合と表示順が変わった**（#880）。親は
/// `roles_updater` の可視集合を新しい表示順へ組み直して可視範囲を再投入する。
///
/// [`ILVN_VIEWPORT_CHANGED`] では足りない。あちらは「同じ並びのままスクロールした」通知で、
/// 親は `update_viewport` だけを呼ぶ。`entry.items` の位置がそのまま可視 index として解決対象の
/// 選択に使われるため、並びが変わったときに更新しないと画面の行と解決対象がずれる。
/// メニューからのグループ基準変更は親（`ViewSettingsController`）が同じ再同期を直接呼ぶので、
/// このコードはビュー内で完結する折りたたみ操作の口になる。
pub const ILVN_GROUP_CHANGED: u32 = 0x1B10;

/// 行の上で中ボタンが離された（#1418）。親はそのフォルダーをバックグラウンドの新規タブで開く。
///
/// 対象行は取り出し口が**モードで分かれる**: List/Grid は
/// [`ItemListView::take_pending_middle_click`]（表示 index）、ツリーは
/// [`ItemListView::take_pending_middle_click_node`]（ノードハンドル）。ツリー側で表示 index を
/// 返しても親は `item_map` を引けない（あちらの鍵はノードハンドル）ので、インラインリネームの
/// `take_pending_rename` / `take_pending_rename_node` と同じ分け方にしてある。
///
/// 行に当たらなかった中クリックでは送らない（余白は対象なし）。
pub const ILVN_MIDDLE_CLICK: u32 = 0x1B11;

/// ツリーのノードが**修飾キー付きで**左クリックされた（#1468）。何をするかは
/// [`ItemListView::take_pending_modifier_click_node`] が返す [`ModifierClickAction`] が持つ
/// （`Alt` = バックグラウンドの新規タブ / `Ctrl` = もう一方のペイン）。
///
/// **ツリーモード限定。** List/Grid の `Ctrl+クリック` は選択のトグル（複数選択）で、
/// ツリーはそれを持たない（[`input::handle_click`] がツリー枝で `ctrl`/`shift` を捨てている）
/// ため、ツリーでだけ修飾キーが空いている。
///
/// [`ILVN_MIDDLE_CLICK`] と分けてあるのは出どころが別のメッセージ（こちらは `WM_LBUTTONDOWN`
/// のクリック確定、あちらは `WM_MBUTTONUP`）で、載る意図の数も違うため。開き先の合流点
/// （`tab_ops::open_path_in_background_tab` / `NavigationController::open_path_in_other_pane`）
/// は共有する。
pub const ILVN_TREE_MODIFIER_CLICK: u32 = 0x1B13;

/// [`ILVN_TREE_MODIFIER_CLICK`] が載せる「どこで開くか」（#1468）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierClickAction {
    /// `Alt+クリック`: アクティブペインのバックグラウンド新規タブで開く（中クリックと同じ）。
    BackgroundTab,
    /// `Ctrl+クリック`: もう一方のペインで開く。単一ペイン表示なら 2 ペインにしてから開く（#1496）。
    OtherPane,
}

/// 修飾キーの押下状態から「どこで開くか」を決める（#1468）。どちらでもなければ `None` で、
/// 呼び出し側は通常のクリック処理（選択＝ナビゲート）へ落とす。
///
/// **両方押されていたら `None`。** どちらを優先しても片方の利用者には誤爆になるので、
/// 曖昧な組み合わせは修飾キー無しと同じ扱いにして、意図が確定しているときだけ横取りする。
/// `Shift` は見ない——ツリーは範囲選択を持たないので押されていても意味を変えない。
pub(crate) fn modifier_click_action(ctrl: bool, alt: bool) -> Option<ModifierClickAction> {
    match (ctrl, alt) {
        (true, false) => Some(ModifierClickAction::OtherPane),
        (false, true) => Some(ModifierClickAction::BackgroundTab),
        _ => None,
    }
}

/// コンテンツペインの余白（行のない領域）がダブルクリックされた（#1506）。親は設定
/// `[navigation] blank_double_click_go_up` が on のときだけ親フォルダーへ移動する。
///
/// [`ILVN_ITEM_ACTIVATED`] と**排他**で、どちらを送るかは
/// [`input::dblclick_action`] が 1 か所で決める。余白かどうかの判定は
/// [`Layouter::hit_test`](crate::presentation::itemviews::layouter::Layouter::hit_test) に
/// 委ねるので、列合計幅より右の余白・グリッドの末尾セル以降といった「押しても行が選ばれない
/// 場所」の定義は選択操作と自動的に一致する。
///
/// 対象を運ばない（余白に行は無い）ので `take_pending_*` は持たない。
pub const ILVN_BLANK_DBLCLK: u32 = 0x1B12;

/// 詳細表示・グループ無しで ←（修飾キー無し）が押された（#1482）。親が設定
/// （`[navigation] side_arrow_go_up`）とペインの位置を見て「親フォルダーへ」に使うかを決める。
/// ビューは config を持たないので、押された事実だけを送る（`lparam` は未使用）。
pub const ILVN_LEFT_ARROW: u32 = 0x1B14;

/// 詳細表示・グループ無しで →（修飾キー無し）が押された（#1482）。扱いは [`ILVN_LEFT_ARROW`] と同じ。
pub const ILVN_RIGHT_ARROW: u32 = 0x1B15;

/// インフォチップに添えるサムネイル（#1435）が手元に無いので作ってほしい。親は通知元ビューから
/// [`ItemListView::take_pending_tip_thumbnail`] で `(表示 index, 安定 ID)` を引き取り、チップ用の
/// 生成ジョブを投入する。結果は [`ItemListView::apply_tip_thumbnail`] で返す。ビューはジョブも
/// 解決層も知らない（グリッドのサムネイルと同じく、投入は親の `RolesController` の仕事）。
pub const ILVN_TIP_THUMBNAIL_WANTED: u32 = 0x1B16;

// ---- 内部 D&D のビュー間 private メッセージ（#587）----
//
// ソースビューがマウスキャプチャ中に、カーソル直下の対象ビューへ送る。同一ウィンドウクラスの
// 間でだけ流れるため `WM_USER` 域で衝突しない。`lparam` は対象ビューのクライアント座標
// （`MAKELPARAM(x, y)`）。
/// ドラッグがビュー上を通過中。対象は座標からドロップ先を判定しハイライトを更新する。
const ILVM_DRAG_OVER: u32 = WM_USER + 0x100;
/// ドラッグがビューから外れた / 終了した。対象はハイライトを消去する。
const ILVM_DRAG_LEAVE: u32 = WM_USER + 0x101;

/// インラインリネーム（#899）の終了要求。重ねた EDIT のサブクラスが `Enter` / `Esc` / `Tab` /
/// フォーカス喪失で**自ビューへポスト**する（`wparam != 0` で確定、0 で取消。`lparam` は `Tab`
/// の続行要求で、`0` = 移らない / 正 = 次の行 / 負 = 前の行、#1453）。EDIT を自身の
/// メッセージハンドラー内で破棄しないための緩衝。
const ILVM_INLINE_FINISH: u32 = WM_USER + 0x102;

/// 先頭/末尾へのカーソル移動（#1390）。`Ctrl+Home` / `Ctrl+End` 等のコマンドハンドラーが
/// `WindowState` を借用したまま呼べるよう**自ビューへポスト**する（同期で呼ぶと親通知の再入に
/// なるため）。`wparam` は bit0 = 末尾へ（0 なら先頭へ）、bit1 = 範囲拡張（Shift 相当）。
/// `lparam` は未使用。実キー押下（`WM_KEYDOWN` の Home/End）と同じ `input::apply_nav` /
/// `notify_after_key_nav` を通る（`input::handle_edge_nav` が受ける）。
const ILVM_NAV_EDGE: u32 = WM_USER + 0x103;

/// [`ILVM_NAV_EDGE`] の `wparam` を組む。送り手（`post_nav_edge`）とテストはこれを通し、
/// 受け口の [`decode_nav_edge`] と対で bit の割り付けを 1 か所に閉じる。
fn encode_nav_edge(to_end: bool, extend: bool) -> WPARAM {
    WPARAM((to_end as usize) | ((extend as usize) << 1))
}

/// [`encode_nav_edge`] の逆。`(to_end, extend)` を返す。
fn decode_nav_edge(wparam: WPARAM) -> (bool, bool) {
    (wparam.0 & 0x1 != 0, wparam.0 & 0x2 != 0)
}

/// 内部 D&D（#587）のドロップ先ハイライト状態。ドラッグがこのビュー上にあるとき設定される。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DropHighlight {
    /// ハイライト無し。
    #[default]
    None,
    /// 表示順 `index` の行（フォルダー / ツリーノード）をドロップ先として強調。
    Row(usize),
    /// ビュー全体（＝現在表示中ディレクトリ）をドロップ先として強調。
    View,
    /// 表示順 `row` の行の**境界**へ挿入線を出す（ピン留めの D&D 並べ替え #1899）。`below` が
    /// 真ならその行の下辺、偽なら上辺。行そのものではなく**行と行の間**を指すので、`Row` の枠
    /// では表せない（枠は「この行の中へ落とす」の意味を持つ）。
    Insertion { row: usize, below: bool },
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

/// 内部 D&D（#587）が進行中か（プロセスグローバル）。キーフィルターの Esc ハンドラーが「ドラッグ中の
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

/// ラバーバンド（#838）が進行中か（プロセスグローバル）。[`DRAG_IN_PROGRESS`] と同じ役割で、
/// キーフィルターの Esc ハンドラーが「ドラッグ中の Esc は中止のみ・**終了確認を出さない**」を判定する
/// ために参照する。フィルター（`keyboard::navigation`）はビューの `WM_KEYDOWN` より前に走るため、
/// ビュー内の Esc 分岐だけでは終了確認を止められない。
static RUBBER_BAND_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// ラバーバンド（#838）が進行中か。
pub fn is_rubber_band_in_progress() -> bool {
    RUBBER_BAND_IN_PROGRESS.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_rubber_band_in_progress(active: bool) {
    RUBBER_BAND_IN_PROGRESS.store(active, std::sync::atomic::Ordering::Relaxed);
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
/// ドラッグ中、フォルダー上ホバーでのスプリングローディング用 `SetTimer` の ID
/// （#590 ツリー展開 / #902 リスト遷移）。
const SPRING_TIMER_ID: usize = 3;
/// フォルダー上にドラッグ滞留してからスプリングローディングが発火するまでの遅延（ミリ秒）。
/// 値の定義元はタブバーの自動切替（#1498）と共有の [`constants::drag::SPRING_DELAY_MS`]。
///
/// [`constants::drag::SPRING_DELAY_MS`]: crate::presentation::constants::drag::SPRING_DELAY_MS
const SPRING_DELAY_MS: u32 = crate::presentation::constants::drag::SPRING_DELAY_MS;
/// インフォチップ（#896）の表示待ち `SetTimer` の ID。
const INFOTIP_TIMER_ID: usize = 4;
/// 行に hover してからインフォチップを出すまでの遅延（ミリ秒）。素通りしただけの行で
/// 出さない程度に置き、Explorer の infotip と同程度の待ちにする。
const INFOTIP_DELAY_MS: u32 = 500;
/// インフォチップを自動的に消す `SetTimer` の ID（#896）。
const INFOTIP_AUTOPOP_TIMER_ID: usize = 5;
/// インフォチップを出してから自動的に消すまでの時間（ミリ秒）。
///
/// チップは最前面のポップアップなので、出しっぱなしにすると他アプリへ切り替えたあとも
/// 画面に残る。マウスが動かない限り `WM_MOUSELEAVE` は来ないため、ネイティブツールチップと
/// 同じく時間で畳む。
const INFOTIP_AUTOPOP_MS: u32 = 8000;
/// hover のフェード（#682）を進める `SetTimer` の ID。フェードが進行中のときだけ張る。
const HOVER_FADE_TIMER_ID: usize = 6;

/// 常時オートフィット（#1829）のデバウンス用 `SetTimer` の ID。内容・列構成が変わってから
/// [`autofit::DEBOUNCE_MS`] 静まるのを待って全列を合わせ直す。張り直すたびに数え直されるので、
/// ストリーミング列挙のバッチが続く間は発火しない。
const AUTOFIT_TIMER_ID: usize = 7;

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

    /// 複数選択できるか。ツリーは選択が常に 1 つ、一覧（List / Grid）は複数選択できる。
    ///
    /// 支援技術へ公開する契約（MSAA の `MULTISELECTABLE` / UIA の `CanSelectMultiple`）と、
    /// その契約に沿って要求を断る [`Self::accepts_accessible_select`] の両方がここを読む。
    pub fn selects_multiple(self) -> bool {
        self != ViewMode::Tree
    }

    /// 支援技術（MSAA `accSelect` / UIA `SelectionItemPattern`）からの選択要求を受けるか（#2238）。
    ///
    /// 複数選択できないモード（ツリー）では、結果が単独選択に収まらない要求を断る。MSAA と UIA の
    /// 入口はどちらもこれだけを呼ぶ。モードの判定を入口ごとに書くと、片方だけ契約から外れる
    /// （#2238 は UIA の `AddToSelection` だけが断り、MSAA の `ADDSELECTION` が 2 件選択を作れた）。
    pub fn accepts_accessible_select(
        self,
        sel: &SelectionManager,
        index: usize,
        req: AccessibleSelect,
    ) -> bool {
        self.selects_multiple() || accessible_select_keeps_single(sel, index, req)
    }
}

/// グリッド表示のアイコンサイズ段（#883）。Explorer の「中/大/特大アイコン」に相当する。
///
/// 「小アイコン」に当たる段は設けない。本ビューの詳細表示（[`ViewMode::List`]）が 16px アイコン
/// ＋1 行の一覧で Explorer の小アイコン相当の情報密度を担っており、[`Ladder`] でも詳細表示が
/// 最小段として中サイズの下に繋がっている。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum IconSize {
    /// 中（サムネイル枠 96px）。#535 から続く既定サイズ。
    #[default]
    Medium,
    /// 大（サムネイル枠 144px）。
    Large,
    /// 特大（サムネイル枠 192px）。
    ExtraLarge,
}

impl IconSize {
    /// 小さい順の全段。メニュー構築とホイールの段送りが同じ並びを見るようにする。
    pub const ALL: [IconSize; 3] = [IconSize::Medium, IconSize::Large, IconSize::ExtraLarge];

    /// サムネイル/大アイコン枠の一辺（96 DPI 基準の論理 px）。
    ///
    /// 中は #534 の生成要求サイズ（[`DEFAULT_THUMBNAIL_SIZE`](crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE)
    /// = 96）と等しく、100% DPI で等倍描画になる。大/特大はその 1.5 倍・2 倍。
    pub fn thumb_px(self) -> i32 {
        match self {
            IconSize::Medium => 96,
            IconSize::Large => 144,
            IconSize::ExtraLarge => 192,
        }
    }

    /// グリッド 1 セルの幅（96 DPI 基準）。サムネイル枠の左右へ [`GRID_CELL_SIDE_PADDING`] ずつ
    /// 余白を取る。中では #535 の実装値 120 と一致する。
    pub fn cell_width(self) -> i32 {
        self.thumb_px() + GRID_CELL_SIDE_PADDING * 2
    }

    /// グリッド 1 セルの高さ（**スケール後の実 px**）。上余白＋サムネイル枠＋間隔＋ラベル領域＋
    /// 下余白で、ラベル領域は実測したフォント 1 行ぶん（`LabelLayout::line_height`・#1624）。
    ///
    /// ここだけ 96 DPI 基準を返さないのは、行高が DPI 倍で導けないため（[`ViewState`] が
    /// [`crate::presentation::text_draw::line_height`] で実測して配る）。**引数で受けることで、
    /// セル高に追随が要る箇所——スクロール範囲・ヒットテスト・グループのブロック高——を
    /// コンパイラが漏れなく拾わせる**。ラベル領域は段によらず 1 行で固定（Explorer と同じく
    /// 枠だけが大きくなる）。
    pub fn cell_height_px(self, dpi: u32, label_line_height: i32) -> i32 {
        let scale = |v: i32| v * dpi as i32 / 96;
        scale(GRID_CELL_TOP_PADDING)
            + scale(self.thumb_px())
            + scale(GRID_THUMB_LABEL_GAP)
            + label_line_height.max(1)
            + scale(GRID_CELL_BOTTOM_PADDING)
    }

    /// アイコンサイズ段を config へ永続化する安定文字列（#883・#478 の
    /// `ViewProperties.icon_size`）。enum 名変更に永続化フォーマットを引きずられないための
    /// 明示写像（`ViewMode::as_config_str` と同方針）。
    pub fn as_config_str(self) -> &'static str {
        match self {
            IconSize::Medium => "medium",
            IconSize::Large => "large",
            IconSize::ExtraLarge => "extra-large",
        }
    }

    /// config 文字列をアイコンサイズ段へ写す（#883）。未知の値は `None`（呼び出し側で
    /// ハードコード既定＝中サイズへフォールバック）。
    pub fn from_config_str(s: &str) -> Option<IconSize> {
        IconSize::ALL.into_iter().find(|v| v.as_config_str() == s)
    }
}

/// Ctrl+ホイールで辿る表示段（#883）。Explorer 準拠で、詳細表示を最小段としてアイコンサイズの
/// 3 段が上に続く一直線の梯子になる。
///
/// 表示モードとアイコンサイズという別々の設定を 1 本の順序へ畳んでいるのは、ユーザーから見た
/// 「ホイールを回すと表示が段階的に大きく/小さくなる」という 1 つの操作だからで、両端では
/// クランプする（巡回しない）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Ladder {
    /// 詳細表示（[`ViewMode::List`]）。梯子の最下段。
    Details,
    /// グリッド表示（[`ViewMode::Grid`]）の各アイコンサイズ段。
    Grid(IconSize),
}

impl Ladder {
    /// 小さい順の全段（詳細 → 中 → 大 → 特大）。
    const STEPS: [Ladder; 4] = [
        Ladder::Details,
        Ladder::Grid(IconSize::Medium),
        Ladder::Grid(IconSize::Large),
        Ladder::Grid(IconSize::ExtraLarge),
    ];

    /// 現在の表示モードとアイコンサイズから段を求める。`Tree` は梯子の対象外（`None`）。
    pub fn of(mode: ViewMode, icon_size: IconSize) -> Option<Ladder> {
        match mode {
            ViewMode::List => Some(Ladder::Details),
            ViewMode::Grid => Some(Ladder::Grid(icon_size)),
            ViewMode::Tree => None,
        }
    }

    /// 段を `steps` 段ぶん動かす（正で拡大・負で縮小）。両端ではクランプするため、端で
    /// さらに回しても同じ段を返す（`==` で比較して no-op を判定できる）。
    pub fn shifted(self, steps: i32) -> Ladder {
        let current = Ladder::STEPS.iter().position(|s| *s == self).unwrap_or(0) as i32;
        let last = Ladder::STEPS.len() as i32 - 1;
        Ladder::STEPS[current.saturating_add(steps).clamp(0, last) as usize]
    }

    /// この段が表す表示モード。
    pub fn view_mode(self) -> ViewMode {
        match self {
            Ladder::Details => ViewMode::List,
            Ladder::Grid(_) => ViewMode::Grid,
        }
    }

    /// この段が表すアイコンサイズ。詳細表示の段はグリッドのサイズを持たないため、直前のサイズを
    /// `current` として渡し、そのまま維持する（詳細へ落として戻したときにサイズが変わらない）。
    pub fn icon_size(self, current: IconSize) -> IconSize {
        match self {
            Ladder::Details => current,
            Ladder::Grid(size) => size,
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
    /// 選択行のテキスト色。ライト/ダークでは [`Palette::text`] と同値（＝選択で色を変えない）。
    /// ハイコントラストでのみ `COLOR_HIGHLIGHTTEXT` へ分かれる（#905）。
    sel_text: COLORREF,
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
    /// ビュー内プレースホルダー（#897）のグリフ・本文色。行が無いときの説明文なので、
    /// 実データの行テキストより一段弱い副次色を使う。
    placeholder_text: COLORREF,
    /// ハイコントラストで hover を示す 1px 枠の色（#905）。
    hover_stroke: COLORREF,
    /// ハイコントラスト配色か（#905）。真のとき、バックプレートの角丸を落とし、未選択行の
    /// hover は塗らずに [`Palette::hover_stroke`] の枠で示す。
    high_contrast: bool,
    /// インクリメンタルサーチの一致範囲を塗るマーカー色（#1469）。ハイコントラストでは使わず、
    /// 一致範囲の下に文字色の下線を引く。
    search_match_fill: COLORREF,
    /// インクリメンタルサーチの一致位置マーカー（#2294）。一覧右端の帯に描く目印の色。
    /// ハイコントラストでは帯の地を `bg` で塗ってから、この色（`COLOR_WINDOWTEXT`）で描く。
    search_marker_fill: COLORREF,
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
            sel_text: tokens.selection_text,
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
            placeholder_text: tokens.text_secondary,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
            search_match_fill: tokens.search_match_fill,
            search_marker_fill: tokens.search_marker_fill,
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
    /// キーボードフォーカスがグループ見出しにあるとき、そのグループの**安定キー**（#1292）。
    ///
    /// 見出しはモデルの可視 index 空間に存在しない（#880: 見出しは `Layouter` だけが知る行）ため、
    /// `SelectionManager::current()` では「見出しにフォーカス」を表せない。畳んだ瞬間にフォーカス行が
    /// 可視 index から落ちるので、これが無いと **← で畳めても → で戻せない**。
    ///
    /// **位置ではなくキーで持つ。** 位置だと、降順への切替（グループの並びごと反転する）・差分更新・
    /// 背景ソートでグループ数が変わらないまま順序だけ変わったとき、同じ位置の別グループへ黙って
    /// フォーカスが移る。読み出し（[`group_focus::focused`]）はキーから現在位置を引き直すので、
    /// 並びが変わっても同じグループを追い、消えていれば `None` になる。
    focus_group: Option<GroupKey>,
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
    /// 交互行色（#1430）で 1 行おきに敷く帯の色。**`None` は帯を描かない**（既定・
    /// ハイコントラスト・詳細表示以外）。
    ///
    /// [`Palette`] に混ぜないのは、パレットがトークンの純粋な導出ビューであるのに対し、こちらは
    /// **利用者の設定**（`[theme] alternating_rows` と色の上書き）が入った値だから。値は
    /// [`Theme::alternating_row_fill`](crate::presentation::theme::Theme::alternating_row_fill)
    /// が 1 か所で決め、ビュー生成と `apply_theme` の両方がそこから取る。
    alternating_fill: Option<COLORREF>,
    /// 非アクティブペインの減光量（#1429）。中身を描いたあとに [`Palette::bg`] をこの不透明度で
    /// 被せる。**0 は減光しない**（既定・ハイコントラスト・アクティブペイン）。
    ///
    /// 「自分がアクティブか」はビューには分からない（フォーカスの有無では代用できない——
    /// アプリが非アクティブ化されると両ペインがフォーカスを失い、ツリーも同じビュー実装を
    /// 使っている）。値は [`PaneManager`](crate::presentation::windows::window_state::PaneManager)
    /// が押し込む。
    inactive_dim: u8,
    /// インクリメンタルサーチ中、このビューが可視行のハイライトに使う照合器（#1469）。
    /// `None` は検索していない・このタブが対象外（アクティブペインのアクティブタブ以外）。
    /// [`ItemListView::set_search_highlight`] だけが書き換える。
    search_highlight:
        Option<std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>>,
    /// マークサーチ中（#2293 M2）かどうか。真のときは [`search_highlight`](Self::search_highlight)
    /// による一致箇所の塗りを未チェック行では行わない。[`ItemListView::set_search_highlight`]
    /// だけが書き換える。
    search_highlight_marked_only: bool,
    /// スクロール位置の一致マーカー（#2294）が描く一致 index の集合。`WM_PAINT` の
    /// [`scroll_markers::refresh`] だけが書き換え、`paint_dirty` が読む。
    scroll_markers: scroll_markers::HitCache,
    /// 描画フォント（本ビューが所有・破棄する）。
    font: HFONT,
    /// [`font`](Self::font) 1 世代ぶんのラベルのレイアウト値——1 行の高さ（実 px・#1624）と
    /// 中間省略の結果キャッシュ（#1625）。グリッドのラベル枠・セル高・インラインリネームの
    /// `EDIT` 高が行高から導かれる。
    ///
    /// 96 DPI 基準の定数を持たないのは、行高がタイプランプ（#670）とユーザー指定フォント
    /// （`Theme::font_family` / `font_size`）で変わり、DPI 倍では導けないため。フォントを差し替える
    /// 経路（生成・テーマ適用・DPI 変更）は [`LabelLayout::for_font`] を呼び直すしかないので、
    /// 旧フォントで詰めた文字列が残ることは起こらない（[`label_layout`] の型で担保）。
    ///
    /// [`LabelLayout::for_font`]: label_layout::LabelLayout::for_font
    label: label_layout::LabelLayout,
    /// システムイメージリスト（共有ハンドル。破棄してはいけない）。
    image_list: HIMAGELIST,
    /// カスタムアイコン（クラウドルートの SVG 等）専用の独立イメージリスト。
    /// [`ItemListView::add_custom_icon`] が初回に生成して所有し、描画時は
    /// [`CUSTOM_ICON_BASE`] 以上の iIcon だけをここから引く（それ以外はシステムリスト）。
    /// システムリストの複製（スナップショット）だと、複製後にシェルへ新規登録された
    /// アイコン index が範囲外になり空白描画になるため独立させている（#656 レビュー）。
    /// `WM_DESTROY` で破棄する。
    custom_image_list: Option<HIMAGELIST>,
    /// (SVG リソース ID, 塗り色) → 登録済みカスタム iIcon のキャッシュ。同じ SVG を再表示の
    /// たびにラスタライズ・追記してイメージリストが成長しないようにする（#656 レビュー）。
    /// **キーは res_id と色の対。** res_id だけにすると、色違いを焼いたとき 2 色目が
    /// 1 色目のキャッシュを引いて別タグが同じ絵になる（#1771）。
    svg_icon_cache: HashMap<(u16, Option<u32>), i32>,
    /// 非同期に解決された実アイコン（**安定 ID（source index）** → iIcon ＋ シェルの
    /// オーバーレイ索引, #548 / #898）。
    /// 列挙直後はモデルの仮アイコンで描画し、[roles_updater](crate::application::roles_updater)
    /// が解決した値をここへ上書き保持する。差分で表示 index がずれても安定 ID キーなので誤適用
    /// しない。`set_model` でクリアする。
    icon_overrides: HashMap<usize, IconRef>,
    /// 非同期に解決されたセルテキスト（**(安定 ID, 列)** → 表示文字列, #1105）。`icon_overrides` の
    /// テキスト版で、`FileItem` から同期的に導けない列（「状態」列＝シェルプロパティ）の値を保持する。
    /// 解決前・未解決（非クラウド項目など）はエントリが無く空セルとして描かれる。差分で表示 index が
    /// ずれても安定 ID キーなので誤適用しない。`set_model` でクリアする。
    cell_overrides: HashMap<(usize, ColumnId), CellOverride>,
    /// 非同期に生成されたサムネイル（**安定 ID** → 所有 `HBITMAP`）のビュー側 LRU キャッシュ
    /// （#534 Phase 3）。`icon_overrides` と対をなす。容量超過・`set_model`・破棄時に退避し、
    /// `Box<dyn ThumbBitmap>` の drop で `DeleteObject` される。実描画は #535。
    thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache,
    /// スクロール中か（`ILVN_SCROLL_BEGIN`/`END` の二重送出防止）。
    scrolling: bool,
    /// 表示モード（List / Tree / Grid）。
    mode: ViewMode,
    /// グリッド表示のアイコンサイズ段（#883）。Grid 以外のモードでも保持し続けるため、詳細へ
    /// 落として戻したときに元のサイズへ復帰する。セル幾何（[`grid_metrics`] /
    /// [`build_grid_metrics`]）と描画（`renderer::draw_grid_cell`）が参照する。
    icon_size: IconSize,
    /// Ctrl+ホイールで確定した新しい表示段（#883）。`ILVN_ICON_SIZE_CHANGED` を送る前に置き、
    /// 親が [`ItemListView::take_pending_icon_size`] で引き取って永続化とサムネイル再投入を行う。
    pending_icon_size: Option<(ViewMode, IconSize)>,
    /// 検索結果の「場所」列（#653）を表示中か。List モードでのみ意味を持つ。`set_model` が
    /// `ItemModel::has_location()` を見て切り替え、`apply_theme`（DPI/テーマ再適用）でも保持する。
    show_location: bool,
    /// ユーザーが選んだ「表示する列（可視カラム）」の基本集合（#836）。`None` は既定＝基本 4 列
    /// （Name/Size/Type/Modified）を全表示。`Some` は表示する列の集合で、Name は必須のため常に
    /// 含む。検索結果の「場所」列（[`show_location`](Self::show_location)）はこの集合とは独立の
    /// 別軸（検索時に自動増減）で、ここには含めない。列順は常に正準順
    /// （Name→Size→Type→Modified→Status）で安定させるため、[`build_metrics`] が正準順で走査して
    /// 取捨する。
    visible_columns: Option<Vec<ColumnId>>,
    /// ツリーモード固有の UI 状態（展開要求・選択差分通知・展開変化通知）。
    tree: TreeUiState,
    /// 内部/外部 D&D（#587/#588/#590）の進行状態（ドラッグ元・ドロップ先の両役割）。
    /// 定義は [`dnd::DndState`]。
    dnd: dnd::DndState,
    /// マウスジェスチャ（#1436）の追跡状態。右ボタン押下中だけ `Some`。定義は
    /// [`gesture::Pending`]。行の上の右押下は既定で [`dnd::DndState::rdrag`] 側へ分かれる。
    gesture: Option<gesture::Pending>,
    /// 余白ドラッグによる矩形（ラバーバンド）選択の進行状態（#838）。定義は
    /// [`rubber_band::RubberBand`]。押下位置が行なら D&D、余白ならこちらへ分かれる。
    rubber: rubber_band::RubberBand,
    /// ソート要求の保留状態（#540）。ヘッダークリックで確定した要求とトグル判定基準。
    sort: SortRequest,
    /// 中クリックされた行（#1418）。`WM_MBUTTONUP` で立て、`ILVN_MIDDLE_CLICK` を受けた親が
    /// 取り出す（取り出すとクリア）。
    ///
    /// **値の意味はモードで変わる**: ツリーモードはノードハンドル、List/Grid は表示 index。
    /// 取り出し口を [`ItemListView::take_pending_middle_click`] /
    /// [`ItemListView::take_pending_middle_click_node`] に分け、どちらもモードが合わないときは
    /// `None` を返すので、取り違えた側から読んでも別の空間の数値が漏れることはない。
    pending_middle_click: Option<usize>,
    /// 修飾キー付きで左クリックされたツリーノードと、その意図（#1468）。`WM_LBUTTONDOWN` の
    /// クリック確定時に立て、`ILVN_TREE_MODIFIER_CLICK` を受けた親が取り出す（取り出すとクリア）。
    ///
    /// 値は**必ずノードハンドル**（ツリーモードでしか立てない）。[`pending_middle_click`]
    /// のようにモードで意味が変わることはない。
    ///
    /// [`pending_middle_click`]: Self::pending_middle_click
    pending_modifier_click: Option<(usize, ModifierClickAction)>,
    /// 修飾キー付きの行クリックの直前に控えた選択状態と、そのときの並びの版数
    /// （[`SelectionManager::structure_epoch`]）（#1737）。
    ///
    /// その修飾の組に `[navigation.double_click]` の割り当てがあるときだけ `WM_LBUTTONDOWN` が
    /// 立て、続く `WM_LBUTTONDBLCLK` が取り出す（次の押下でも捨てる）。1 打目の修飾クリックは
    /// チェックまで書き換える（#600）ので、コマンドへ進むならここへ戻してから対象を揃える
    /// （[`ItemListController::on_modifier_dblclick_command`]）。並びの版数が変わっていたら
    /// index が別の項目を指すので使わない。
    pre_modifier_click: Option<(SelectionSnapshot, u64)>,
    /// 即時フィルター（#642）セッション中の選択バックアップ（安定 ID 空間）。フィルターで隠れた選択も
    /// 失わないよう、フィルター中は「フィルターが無いものとした全選択」を安定 ID で保持し、解除時に
    /// 全件へ復元する。フィルター無効時は `None`。
    filter_sel_backup: Option<FilterSelBackup>,
    /// hover 行とマウス追跡購読の状態（#731）。
    hover: HoverState,
    /// hover 滞留で名前/種類/サイズ/更新日時を出すインフォチップ（#896）。List/Grid モードの
    /// ときだけ使う（ツリーは対象外）。ウィンドウは初回表示時に生成される。
    info_tip: InfoTip,
    /// インフォチップの配色。`palette` と同じくテーマ再適用で更新する。
    tip_palette: TipPalette,
    /// インフォチップのサムネイル（#1435、安定 ID キー）。グリッドの `thumbnails` とは要求サイズが
    /// 違うので別に持ち、破棄の契機（一覧の差し替え・DPI 変更・内容/パスの差分）は同じにする。
    tip_thumbs: TipThumbCache,
    /// 今出しているインフォチップのうち、サムネイルの到着を待てるもの（#1435）。到着した結果が
    /// この安定 ID なら、同じ内容・同じアンカーで出し直す。チップを畳むと `None`。
    tip_shown: Option<ShownTip>,
    /// 親へ生成を頼むサムネイルの `(表示 index, 安定 ID)`（#1435）。`ILVN_TIP_THUMBNAIL_WANTED` を
    /// 送る直前に置き、親が [`ItemListView::take_pending_tip_thumbnail`] で取り出す。
    pending_tip_thumb: Option<(usize, usize)>,
    /// 最後に生成を頼んだ項目（#1435）。結果はこれと合うときだけ受け取る。一覧の差し替えと
    /// その項目の差分で捨てる（同じ安定 ID の別の項目や、変わる前の内容の絵を付けないため）。
    tip_requested: TipThumbRequest,
    /// 最後に親へ通知したコマンド対象の要約（#677）。[`command_target_summary`] の戻り値。
    last_command_target: CommandTargetSummary,
    /// ステータスバー向け選択サマリのキャッシュ `(集計時のチェック集合の版数, 結果)`（#680 / #2424）。
    ///
    /// `ILVN_COMMAND_TARGET_CHANGED` はフォーカスが動くだけでも発火するため、マークが
    /// 変わっていない通知でマーク件数ぶんの再集計をやり直さないよう、
    /// [`SelectionManager::check_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::check_epoch)
    /// をキーに保持する。一覧の差し替え・差分適用・フィルター・並べ替えもチェック集合への書き込みを
    /// 伴うため版数が進み、内容が変わったときは自然に無効化される。マークが無いとき（カーソル行
    /// 1 件へのフォールバック）は使わない（[`ItemListView::selection_summary`] 参照）。
    selection_summary_cache: Option<(u64, crate::presentation::utils::SelectionSummary)>,
    /// 列幅上書き・列リサイズの進行状態（#834）。
    columns: ColumnState,
    /// ビュー内プレースホルダー（#897）。コントローラーが列挙の開始/完了/失敗に応じて設定し、
    /// 行が 1 件も無いときだけ [`placeholder::draw`] が中央へ描く。フィルター 0 件はここではなく
    /// モデルの `is_filtered()` から導出する。
    placeholder: ViewPlaceholder,
    /// インラインリネーム（#899）の進行状態。定義は [`inline_edit::InlineEdit`]。
    inline: inline_edit::InlineEdit,
    /// 最後に支援技術へ通知したときの状態（#802）。[`accessible::pending_events`] が毎メッセージ後に
    /// ここと現在値を比べて差分だけを取り出す（送出側に状態を持たせない）。
    last_a11y: accessible::Snapshot,
    /// UIA のフラグメントルート（#1223）。`WM_GETOBJECT`（`UiaRootObjectId`）で初回に作り、以降は
    /// 使い回す。`WM_DESTROY` の先頭で [`uia::on_destroy`] が `UiaDisconnectProvider` してから外す
    /// （UIA へ渡した木を確実に切り離すには、渡したのと同じプロバイダーが要る）。
    uia_root: Option<windows::Win32::UI::Accessibility::IRawElementProviderSimple>,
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

/// ツリーモード固有の UI 状態（#537）。展開要求・選択差分通知・展開変化通知を 1 箇所に集約する。
/// List/Grid モードでは未使用（既定値のまま）。
#[derive(Default)]
struct TreeUiState {
    /// 展開され子取得待ちのノードハンドル（[`ItemModel::pending_load`] 由来）。親が
    /// `ILVN_EXPAND_NEEDED` を受けて [`ItemListView::take_pending_expand`] で取り出す。
    pending_expand: Option<usize>,
    /// 最後に親へ `ILVN_TREE_SELECTION_CHANGED` を送ったときの選択ノードハンドル。ユーザー操作で
    /// 選択ノードが変わったときだけ通知するための差分検出に使う。プログラム的な
    /// [`ItemListView::select_node`] でも更新し、直後の重複通知を防ぐ。
    last_selected_node: Option<usize>,
    /// ユーザー操作で展開/折りたたみ状態が変わったことを親へ通知すべきか。`on_tree_toggle` で立て、
    /// 借用解放後に `notify_tree_expansion_changed_if_pending` が `ILVN_TREE_EXPANSION_CHANGED` を
    /// 送る。受信側はツリー監視 watcher を展開状態へ再追従（折りたたみで停止）させる。
    pending_expansion_changed: bool,
}

/// 列ヘッダークリックによるソート要求の保留状態（#540 Phase 2）。[`SortSpec`]（#1462）。
#[derive(Default)]
struct SortRequest {
    /// ヘッダー上のクリックが計算したトグル済みソート要求。`WM_LBUTTONDOWN` で立て、
    /// `ILVN_HEADER_CLICK` 通知後に親が [`ItemListView::take_pending_sort`] で引き取る。
    pending: Option<SortSpec>,
    /// 最後にユーザーが要求したソート（#540 経路B P2）。背景ソートは完了までモデルの sort 状態を
    /// 更新しないため、トグル判定の基準にモデルでなくこの値を使う（async 完了前の再クリックでも
    /// 昇順/降順を正しく切り替える）。新規一覧（`set_model`）でリセットし、既定（Name 昇順）へ戻す。
    requested: Option<SortSpec>,
}

/// hover 行とマウス追跡購読の状態（#731）。
#[derive(Default)]
struct HoverState {
    /// hover 中（カーソル直下）の行と、そこへ出入りするフェード（#682）。
    /// `WM_MOUSEMOVE` で更新し、`WM_MOUSELEAVE` で消す。非選択行にだけ hover 背景を描く。
    ///
    /// 現在の hover 行は [`HoverFade::target`]。「今どの行がどれだけ濃いか」までを持つので、
    /// 退場中の行（カーソルが去った直後の行）もここから引ける。
    fade: HoverFade<usize>,
    /// フェードのコマ送り時計。`WM_TIMER` の実間隔で進めるためのもの。
    clock: FadeClock,
    /// `TrackMouseEvent(TME_LEAVE)` を購読済みか。`WM_MOUSELEAVE` 受信で解除される。
    mouse_tracking: bool,
}

/// 列幅上書き・列リサイズの状態（#834）。
#[derive(Default)]
struct ColumnState {
    /// 列幅のユーザー上書き。列 → **96dpi 基準の論理 px**。空なら全列ハードコード既定。列を作り直す
    /// 全経路（`build_metrics_for` の後）で `apply_width_overrides` が DPI 換算して適用するため、mode
    /// 切替や DPI 変更をまたいで維持される。ヘッダードラッグ確定・保存済み値の適用
    /// （`apply_saved_column_widths`）で更新する。
    widths: HashMap<ColumnId, i32>,
    /// ヘッダー境界ドラッグによる列リサイズの進行状態。`WM_LBUTTONDOWN` が列右端のグリップで開始し
    /// （`SetCapture`）、`WM_MOUSEMOVE` で幅を追従、`WM_LBUTTONUP` で確定して `ILVN_COLUMN_RESIZED`
    /// を親へ通知する。`WM_CAPTURECHANGED` で中断（クリア）。
    resize: Option<ColResize>,
    /// 列リサイズ確定時に親へ渡す、List 列の論理幅マップ。`WM_LBUTTONUP` で立て、親
    /// （`listview_notify_handler`）が `ILVN_COLUMN_RESIZED` 受信時に `take_pending_column_widths`
    /// で引き取り config へ保存する。**立てるのは [`stage_pending_widths`] だけ**（#1829）。
    pending_widths: Option<std::collections::BTreeMap<String, i32>>,
    /// 内容・列構成が変わったので全列を合わせ直す必要がある（常時オートフィット, #1829）。
    /// [`autofit::mark_dirty`] が立て、`WM_PAINT` の [`autofit::arm_if_dirty`] がデバウンス
    /// タイマーを張り、[`autofit::run_pending`] が実際に合わせて落とす。
    autofit_dirty: bool,
    /// デバウンスのタイマーを張り済みか（#1829）。**新しい印が来たときだけ張り直す**ための
    /// もので、これが無いと `WM_PAINT` のたびに数え直されて「内容の静穏」ではなく「描画の
    /// 静穏」を測ることになる（hover の再描画が続くあいだ永久に明けない）。
    autofit_armed: bool,
}

/// 確定した列幅（列 config キー → 96dpi 論理 px）を、親が引き取る pending へ載せる（#834）。
///
/// **列幅が config へ向かう唯一の口**。ヘッダードラッグの確定（[`finish_column_resize`]）と
/// オートフィット（[`autofit`]）の両方がここを通る（通っていることは
/// `column_widths_reach_the_config_through_one_gate` が走査で固定する）。
///
/// 常時オートフィット中（#1829）は**何も載せない**。幅を内容が決めている間に保存すると、開いた
/// フォルダーの数だけ「最後に見たときの内容幅」が `ViewProperties.column_widths` へ溜まり、設定を
/// off に戻した利用者には身に覚えのない幅が残る。off の間に保存した幅はここを通らないので無傷で、
/// off に戻せばそのまま復活する。
fn stage_pending_widths(state: &mut ViewState, widths: std::collections::BTreeMap<String, i32>) {
    if widths.is_empty() || autofit::auto_fit_columns_enabled() {
        return;
    }
    state.columns.pending_widths = Some(widths);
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
    /// でも要約を変えて `ILVN_COMMAND_TARGET_CHANGED` を発火させるためのカウント。`BTreeSet::len`
    /// で O(1)。
    ///
    /// 導入時の目的はプレビューの複数選択ダイジェストの追随だったが、ダイジェストもステータス
    /// バーもマーク基準になった（#2424 / #2430）ので、いまの受け手（可否・ステータスバー・
    /// プレビュー）はどれもハイライト件数に依存しない。マークの増減は `check_epoch` が、
    /// カーソルの移動は `focus` が拾う。
    selected_count: usize,
    /// チェック集合の版数（#2424）。ステータスバーの「N 個選択」はマーク件数を数えるので、
    /// `has_checked` が真のまま・フォーカスも動かずにマークだけが増減するケース（マーク反転・
    /// パターンでマーク・全マークトグルの 2 回目など）でも要約を変えて通知を飛ばし、表示を
    /// 追随させる。真偽値の `has_checked` や件数では足りない（反転で件数が偶然一致する）。
    ///
    /// **マークが 1 件も無いときは `None` に固定する。** `set_count` / `remap` / `reset` は
    /// マークの有無に関係なくチェック集合へ書き込んで版数を進めるので、そのまま載せると
    /// ストリーミング列挙のバッチ追加・即時フィルターの打鍵・監視の差分適用のたびに通知が
    /// 飛ぶ。マーク 0 件のとき「N 個選択」はカーソル行で決まり、そちらは `focus` が拾う。
    check_epoch: Option<u64>,
}

/// 現在の選択状態からコマンド対象の要約を導出する。
fn command_target_summary(state: &ViewState) -> CommandTargetSummary {
    CommandTargetSummary {
        has_checked: state.selection.has_any_checked(),
        has_focus: state.selection.current().is_some(),
        has_items: state.selection.count() > 0,
        focus: state.selection.current(),
        selected_count: state.selection.selected_count(),
        check_epoch: state
            .selection
            .has_any_checked()
            .then(|| state.selection.check_epoch()),
    }
}

/// 即時フィルター中の選択状態を安定 ID で保持するバックアップ（#642）。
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

/// 任意の列  1 列の `ColumnSpec`（スケール後幅）を列レジストリ（#887）から作る。既定幅・右寄せは
/// [`columns::column_def`] を単一の真実源とする。未知 ID はフォールバック既定幅で扱う。
fn base_column_spec(column: ColumnId, dpi: u32) -> ColumnSpec {
    ColumnSpec {
        column,
        width: columns::default_width(column) * dpi as i32 / 96,
        right_aligned: columns::right_aligned(column),
    }
}

/// 可視カラム集合を正準順・重複排除・Name 必須で正規化する（#836）。`None`（未設定）は既定表示の
/// 列（[`default_visible_columns`]）を返す。`Some` の走査元は**トグル可能列すべて**
/// （[`base_columns`]）で、既定非表示の「状態」列（#1105）もユーザーが選べば通る。場所列（#653）は
/// ユーザー可視カラム集合の対象外のため除外する。結果は必ず先頭が `Name` で、正準順に並ぶ。
fn normalize_visible_columns(visible: Option<&[ColumnId]>) -> Vec<ColumnId> {
    let Some(set) = visible else {
        return default_visible_columns();
    };
    // 正準順（レジストリ順）で走査し、集合に含まれる基本列だけを拾う。Name は必須。
    base_columns()
        .into_iter()
        .filter(|c| *c == columns::NAME || set.contains(c))
        .collect()
}

/// 指定 DPI に合わせた details 列定義を作る。`visible` はユーザーが選んだ基本列の可視集合
/// （#836・`None` は全基本列）。`show_location` が真のとき、末尾に検索結果用の「場所」列
/// （#653）を加える（可視集合とは独立の別軸）。
fn build_metrics(dpi: u32, show_location: bool, visible: Option<&[ColumnId]>) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    let mut cols: Vec<ColumnSpec> = normalize_visible_columns(visible)
        .into_iter()
        .map(|c| base_column_spec(c, dpi))
        .collect();
    if show_location {
        // 場所列（#653）も列レジストリの定義（幅・右寄せ）から作る。
        cols.push(base_column_spec(columns::LOCATION, dpi));
    }
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: scale(HEADER_HEIGHT),
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns: cols,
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
        columns: vec![base_column_spec(columns::NAME, dpi)],
    }
}

/// グリッドモードの `LayoutMetrics`（#535）。ヘッダー無し・列無し。行高はセル高に一致させ、
/// スクロール量算出（ホイール等）で行ベースのフォールバックが使われても破綻しないようにする。
/// 実際のセル幾何は [`Layouter`] の [`GridMetrics`] が担う。セル高はアイコンサイズ段で変わる（#883）。
fn build_grid_metrics(dpi: u32, icon_size: IconSize, label_line_height: i32) -> LayoutMetrics {
    LayoutMetrics {
        row_height: icon_size.cell_height_px(dpi, label_line_height),
        header_height: 0,
        indent_per_level: 0,
        columns: Vec::new(),
    }
}

/// グリッドモードのセル寸法（#535）。スケール後のピクセル値。アイコンサイズ段（#883）で変わる。
///
/// グループ見出し帯（#1291）はアイコンサイズ段に**追随させない**。見出しは文字 1 行なので、
/// セル高（特大なら 200px 超）へ合わせると帯だけで画面が埋まる。詳細表示の行高（`ROW_HEIGHT`）に
/// 揃えることで、見出しの見た目が表示モードによらず同じになる。
fn grid_metrics(dpi: u32, icon_size: IconSize, label_line_height: i32) -> GridMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    GridMetrics {
        cell_width: scale(icon_size.cell_width()),
        cell_height: icon_size.cell_height_px(dpi, label_line_height),
        group_header_height: scale(ROW_HEIGHT),
    }
}

/// モードに応じた列定義を作る。`show_location` は List モードで検索結果の「場所」列（#653）を
/// 出すかどうか。`visible` は List モードでユーザーが選んだ基本列の可視集合（#836・`None` は全列）。
/// Tree/Grid モードでは列を持たないため両者とも無視する（ヘッダー無し）。
fn build_metrics_for(
    mode: ViewMode,
    dpi: u32,
    show_location: bool,
    visible: Option<&[ColumnId]>,
    icon_size: IconSize,
    label_line_height: i32,
) -> LayoutMetrics {
    match mode {
        ViewMode::List => build_metrics(dpi, show_location, visible),
        ViewMode::Tree => build_tree_metrics(dpi),
        ViewMode::Grid => build_grid_metrics(dpi, icon_size, label_line_height),
    }
}

/// 列幅のユーザー上書き（#834）を、新しく作った列定義へ適用する。`overrides` は 96dpi 基準の
/// 論理 px で、ここで現在の DPI へ換算する。上書きの無い列は既定幅のまま。列を作り直す全経路
/// （`build_metrics_for` 直後）で呼び、mode 切替・DPI 変更をまたいで幅が維持されるようにする。
fn apply_width_overrides(specs: &mut [ColumnSpec], overrides: &HashMap<ColumnId, i32>, dpi: u32) {
    if overrides.is_empty() {
        return;
    }
    for spec in specs.iter_mut() {
        if let Some(&logical) = overrides.get(&spec.column) {
            // クランプは **device px で**行う（#1911）。名前列の下限は固定分（チェックボックス＋
            // アイコン）を含み、その固定分は DPI に比例しないので、論理 px で挟むと DPI ごとに
            // 1px ずれる。
            spec.width = (logical * dpi as i32 / 96).max(col_min_width(spec.column, dpi));
        }
    }
}

/// モデルの可視 index 空間（件数とグループ行構成）を `Layouter` へ同期し、件数を返す（#880）。
///
/// **件数とグループ行構成は必ず同時に入れる。** 件数だけ更新してグループ行構成を入れ忘れると、
/// 見出し行のぶんだけ行がずれ、「クリックした行と選択される行が 1 つずれる」形で表面化する。
/// 件数が変わる経路は 10 か所以上に散っているので、入口ごとに 2 行書くのではなくここへ集約する。
///
/// **読むのは引数ではなく `state.model` なので、呼ぶ前にモデルを据え直しておくこと**（#1978）。
/// モデルを差し替える経路がこれを先に呼ぶと、`Layouter` には**旧モデルの**件数とグループ構成が
/// 入り、以降そこを直す経路が無い——`WM_SIZE`・`update_scrollbar`・`ensure_visible`・
/// `set_visible_columns` のどれも件数を触らないので、次にモデルを触る誰かが同期し直すまで
/// 1 世代前のままになる（描画する行・スクロール範囲・当たり判定がすべて旧件数基準になる）。
fn sync_model_layout(state: &mut ViewState) -> usize {
    let (count, groups) = match state.model.as_deref() {
        Some(model) => (model.count(), group_layout_of(model)),
        None => (0, None),
    };
    state.layouter.set_item_count(count);
    state.layouter.set_group_layout(groups);
    // 内容が変わった＝常時オートフィット（#1829）の合わせ直しが要る。モデルを触る経路は
    // すべてここを通るので、入口ごとに印を撒かずに済む。
    autofit::mark_dirty(state);
    count
}

/// 作り直した列定義をビューへ据える（#1829 で合流点として切り出し）。
///
/// `layouter` に `Some` を渡すと [`Layouter`] ごと差し替える（DPI 変更・表示モード切替のように
/// 件数やビューポートを組み直す経路）。`None` なら現在の `Layouter` の列だけを差し替える
/// （可視カラム切替・保存幅の適用のように幾何が変わらない経路）。
///
/// **列を作り直す全経路がここを通る**。以前は「ヘッダーラベルを作る → `layouter` へ渡す →
/// `metrics` へ代入」の 4 行が 6 か所へ写されており、常時オートフィット（#1829）の追随を
/// 足すには 6 か所すべてを覚えておく必要があった——`#1105` のゲート追随と同じ形の穴になる。
///
/// 列の自動非表示（#1422）もここで掛ける。幅が足りない列は `metrics.columns` から外してから
/// 据えるので、描画・当たり判定・オートフィット・支援技術への公開はすべて「見えている列」だけを
/// 相手にする。`layouter` を `Some` で受けた経路は絞る前の列で `Layouter` を作っているので、
/// 列を入れ直してから据える。
fn install_metrics(state: &mut ViewState, mut metrics: LayoutMetrics, layouter: Option<Layouter>) {
    if state.mode == ViewMode::List && auto_hide::auto_hide_columns_enabled() {
        metrics.columns = auto_hide::effective_columns(&metrics.columns, state.client_width);
    }
    match layouter {
        Some(mut layouter) => {
            layouter.set_columns(metrics.columns.clone());
            state.layouter = layouter;
        }
        None => state.layouter.set_columns(metrics.columns.clone()),
    }
    state.metrics = metrics;
    relabel_headers(state);
}

/// 列の自動非表示（#1422）を今のクライアント幅と列幅で判定し直し、見える列が変わるときだけ
/// 列を据え直す。据え直したら `true`。
///
/// 列構成は変えずに**幅だけ**が変わる経路——ペインのリサイズ（`WM_SIZE`）・全列オートフィット・
/// 設定の切替——から呼ぶ。列を作り直す経路は [`install_metrics`] が判定するのでここは要らない。
/// 隠れている列の幅は `metrics` に残っていないので、可視集合と保存幅（`state.columns.widths`
/// は場所列も含めて全列の幅を持つ）から作り直して比べる。
///
/// **列をドラッグしているあいだは判定しない**。`ColumnState::resize` は掴んだ列を並び順 index で
/// 持つので、途中で列が増減すると別の列の幅を書き換える。同じ理由で、ドラッグの確定
/// （`finish_column_resize`）と 1 列だけのオートフィットからも呼ばない——広げた当の列が
/// 優先度の低い列なら、手を離した瞬間にその列自身が消える。次のリサイズで判定される。
fn refresh_auto_hide(state: &mut ViewState) -> bool {
    if state.mode != ViewMode::List || state.columns.resize.is_some() {
        return false;
    }
    let mut metrics = build_metrics_for(
        state.mode,
        state.dpi,
        state.show_location,
        state.visible_columns.as_deref(),
        state.icon_size,
        state.label.line_height(),
    );
    apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
    let wanted: Vec<ColumnId> = if auto_hide::auto_hide_columns_enabled() {
        auto_hide::effective_columns(&metrics.columns, state.client_width)
            .iter()
            .map(|c| c.column)
            .collect()
    } else {
        metrics.columns.iter().map(|c| c.column).collect()
    };
    let current = state.metrics.columns.iter().map(|c| c.column);
    if current.eq(wanted.iter().copied()) {
        return false;
    }
    install_metrics(state, metrics, None);
    true
}

/// ヘッダーラベルを現在のロケールで作り直す（#1829 で合流点として切り出し）。
///
/// **ヘッダー文字列が変わる唯一の口**。ラベルはオートフィットの幅の下限を決める（`fitted_width`）
/// ので、ロケール切替（[`ItemListView::update_column_headers`]）でも合わせ直しの印が要る。
fn relabel_headers(state: &mut ViewState) {
    state.headers = state
        .metrics
        .columns
        .iter()
        .map(|c| column_label(c.column))
        .collect();
    autofit::mark_dirty(state);
}

/// モデルのグループ境界を [`GroupLayout`] へ写す（#880）。グループ化していなければ `None`。
fn group_layout_of(model: &dyn ItemModel) -> Option<GroupLayout> {
    let spans = model.group_spans();
    if spans.is_empty() {
        return None;
    }
    Some(GroupLayout::new(
        model.leading_ungrouped(),
        spans.iter().map(|s| s.visible_len()).collect(),
    ))
}

/// グループ見出しに出す文字列（「ラベル (件数)」, #880）。
///
/// **描画（[`renderer`]）と支援技術への公開（[`accessible`] / [`uia`], #1292）で同じ関数を通す。**
/// 片方だけ書式を変えると、画面に見えている見出しと読み上げられる名前が食い違う。件数は
/// 折りたたみ中でも実件数を出す（畳んだ結果 0 件に見えるとそのグループが空だと誤解される）。
fn group_header_text(span: &GroupSpan) -> String {
    format!(
        "{} {}",
        // 見出しも名前由来の文字列（#1987）。頭文字グループは記号バケットへ落ちるので
        // 制御文字が出ることは無いが、**種別グループのラベルは拡張子そのもの**なので
        // `a.tx\u{202E}t` のような名前がそのまま見出しへ届く。
        display_safe(&span.label),
        crate::fl!("group-header-count", count = span.total)
    )
}

/// グリッドモードのとき、[`Layouter`] にグリッド幾何（モード・セル寸法・ビューポート幅）を反映する
/// （#535）。List/Tree モードでは Detail 幾何に戻す。`WM_SIZE`・DPI 再適用・モード切替で呼ぶ。
fn sync_grid_layout(state: &mut ViewState) {
    if state.mode == ViewMode::Grid {
        state.layouter.set_mode(LayoutMode::Grid);
        state.layouter.set_grid_metrics(grid_metrics(
            state.dpi,
            state.icon_size,
            state.label.line_height(),
        ));
        state.layouter.set_viewport_width(state.client_width);
    } else {
        state.layouter.set_mode(LayoutMode::Detail);
    }
}

/// 表示モード（#535）とグリッドのアイコンサイズ段（#883）を適用し、幾何を作り直して再描画する。
///
/// `mode` / `icon_size` は `None` なら現状維持。両方が現状と同じなら完全な no-op（スクロール・
/// 選択は動かない）。Tree モード（左ペイン）は List/Grid 切替の対象外なので、現在または指定が
/// Tree なら何もしない。
///
/// 件数・ビューポート高・選択・チェック・解決済みアイコンは保持する。スクロールは:
///
/// - **モードが変わるとき**は先頭へ戻す。幾何単位（行 ⇔ セル行）がモード間で異なり、px 位置の
///   保存が無意味なため（#535 からの挙動）。
/// - **アイコンサイズだけ変わるとき**は上端に見えていた項目を上端に保つ。Ctrl+ホイールは 1 段ごとに
///   ここを通るので、先頭へ戻すと拡大のたびに見ていた場所を失う。
///
/// サムネイル LRU は、**枠の一辺が変わるとき**（＝グリッドでアイコンサイズが変わるとき）だけ破棄し、
/// 破棄した安定 ID を返す。旧サイズのビットマップを残すと、新サイズの生成が届くまで拡大表示されて
/// 滲む（#883 の受け入れ基準）。呼び出し側はこの ID を解決層で未解決へ戻して再投入する。
fn apply_display_geometry(
    hwnd: HWND,
    mode: Option<ViewMode>,
    icon_size: Option<IconSize>,
) -> Vec<usize> {
    // 名前セルの幾何が変わるため、編集中なら畳む（#899）。
    inline_edit::cancel(hwnd);
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return Vec::new();
    };
    let mode = mode.unwrap_or(state.mode);
    let icon_size = icon_size.unwrap_or(state.icon_size);
    // Tree は content ペインの List/Grid 切替の対象外。
    if state.mode == ViewMode::Tree || mode == ViewMode::Tree {
        return Vec::new();
    }
    let mode_changed = state.mode != mode;
    let size_changed = state.icon_size != icon_size;
    if !mode_changed && !size_changed {
        return Vec::new();
    }
    // サイズだけ変わるときのスクロールアンカー（上端に見えている項目）。モードが変わるときは
    // 先頭へ戻すので採らない。
    let anchor = (!mode_changed).then(|| state.layouter.visible_range().0);
    // モードが変わったら見出しのキーボードフォーカス（#1292）は捨てる。見出し自体は詳細表示にも
    // グリッドにもある（#1291）が、**幾何が丸ごと作り直され、スクロールも先頭へ戻る**ので、
    // 画面から消えた位置のフォーカスだけが残る。ここで落とさないと、切替後の最初のキーが
    // 「どこにも見えていない見出し」を畳んだり展開したりする。
    if mode_changed {
        let _ = group_focus::clear(state);
    }
    state.mode = mode;
    state.icon_size = icon_size;
    // グリッドで枠の一辺が変わったときだけ旧サムネイルを解放する。詳細表示はサムネイルを描かない
    // ので、詳細のまま段だけ記憶する場合はキャッシュに触れない（次に Grid へ来たとき破棄される）。
    let dropped = if size_changed && mode == ViewMode::Grid {
        state.thumbnails.clear()
    } else {
        Vec::new()
    };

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
        icon_size,
        state.label.line_height(),
    );
    // List へ戻したとき保存済みの列幅（#834）を維持する（Grid は列無しで no-op）。
    apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
    let mut layouter = Layouter::new(metrics.clone());
    layouter.set_item_count(count);
    layouter.set_group_layout(state.model.as_deref().and_then(group_layout_of));
    layouter.set_viewport_height(state.viewport_height);

    install_metrics(state, metrics, Some(layouter));
    // グリッドなら幾何（モード・セル寸法・列数）を反映、List なら Detail へ戻す。
    sync_grid_layout(state);
    if let Some(anchor) = anchor {
        // `offset_to_reveal` は「最小移動で全体が見える位置」なので、いったん末尾まで送ってから
        // 呼ぶと上端合わせになる（下へ余地が無ければクランプされて末尾のまま）。
        let max = state.layouter.max_scroll_offset();
        state.layouter.set_scroll_offset(max);
        let offset = state.layouter.offset_to_reveal(anchor);
        state.layouter.set_scroll_offset(offset);
    }

    update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    dropped
}

/// Ctrl+ホイール（#883）で表示段を 1 段動かし、動いたかを返す。
///
/// 段の並びは [`Ladder`]（詳細 → 中 → 大 → 特大）で、上回転が拡大・下回転が縮小。両端では
/// クランプするので、端でさらに回しても `false`（親へ通知しない）。破棄したサムネイルの安定 ID は
/// [`ViewState::pending_icon_size`] と一緒には返せない（親は `WM_NOTIFY` 受信時に自分で
/// 再投入する）ため、ここでは捨てて**親が再 seed で全件投入し直す**。
fn shift_display_ladder(hwnd: HWND, wheel_delta: i32) -> bool {
    let steps = match wheel_delta.signum() {
        0 => return false,
        s => s,
    };
    let Some((mode, icon_size)) = (unsafe { state_mut(hwnd) }).map(|s| (s.mode, s.icon_size))
    else {
        return false;
    };
    // ツリー（左ペイン）は段を持たない。
    let Some(current) = Ladder::of(mode, icon_size) else {
        return false;
    };
    let next = current.shifted(steps);
    if next == current {
        return false;
    }
    let next_mode = next.view_mode();
    let next_size = next.icon_size(icon_size);
    let _ = apply_display_geometry(hwnd, Some(next_mode), Some(next_size));
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.pending_icon_size = Some((next_mode, next_size));
    }
    true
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
        columns::default_width(columns::NAME) * state.dpi as i32 / 96
    };
    if let Some(col) = state.metrics.columns.first_mut() {
        col.width = width;
    }
    state.layouter.set_columns(state.metrics.columns.clone());
}

/// 列のローカライズ済みヘッダーラベル。列レジストリ（#887）へ委譲する薄いラッパー。
fn column_label(column: ColumnId) -> String {
    columns::column_label(column)
}

/// 「今どの列がどの順で並んでいるか」を 1 つの値へ畳む（#1223）。
///
/// 支援技術へ公開する列要素（ヘッダー項目・セル）は列番号で自分を指すため、可視カラムの切替
/// （#836）や検索結果の「場所」列（#653）の増減で**同じ番号が別の列を指す**ようになる。値が
/// 変わったことを検出できるようにしておき、公開済みの要素を無効化して通知を送るのに使う。
///
/// 変えた側に版数を進めさせるのではなく**現在の状態から導出する**（`structure_epoch` を
/// 毎メッセージ比べるのと同じ方式）。列構成を差し替える経路は 7 箇所あり、覚えさせる方式では
/// 増えるたびに漏れる。
///
/// 列は固定テーブル（[`columns`] レジストリ）からしか作られないので、各列をその添字 + 1 に
/// 写して 4 ビットずつ詰める。レジストリの列数（6）に対して `u64` は 16 列ぶん入る。
fn column_signature(state: &ViewState) -> u64 {
    debug_assert!(columns::column_count() < 16, "4 ビットに収まらない列数");
    state.metrics.columns.iter().fold(1u64, |acc, spec| {
        let tag = columns::column_index(spec.column).map_or(0, |i| i as u64 + 1);
        (acc << 4) | tag
    })
}

/// 画面へ出す名前（#1987）。双方向制御文字だけ `<U+202E>` の綴りへ開く。
///
/// 一覧・ツリー・グリッドで名前を出す口はここへ集める。`ItemRoles::name` を**そのまま渡す
/// のは描かない用途だけ**——インラインリネームの原本（`inline_edit`）・即時フィルターの
/// 照合（`controller`）・D&D の判定（`dnd`）は実名でなければ動かない。
///
/// 列幅のオートフィット（`autofit`）も [`effective_cell_text`] 経由でこれを測る。片方だけ
/// 無害化すると、広がった綴りに列幅が足りず `DT_END_ELLIPSIS` に食われる。
pub(super) fn display_name(roles: &crate::application::item_model::ItemRoles) -> Cow<'_, str> {
    display_safe(&roles.name)
}

/// 行データから当該列に表示するテキストを取り出す。列レジストリ（#887）へ委譲する薄いラッパーで、
/// 名前列だけ [`display_name`] を通す。
fn cell_text(column: ColumnId, roles: &crate::application::item_model::ItemRoles) -> Cow<'_, str> {
    if column == columns::NAME {
        return display_name(roles);
    }
    Cow::Borrowed(columns::cell_text(column, roles))
}

/// セル上書き 1 件（#1105 / #39 / #1415）。`text` は表示文字列。
///
/// `stale` は永続キャッシュ（#1415）から復元した値で、その場で測り直した値ではないという印。
/// `apply_cached_cell_text` が `true` で書き、`apply_resolved_cell_text`（その場で測った値・
/// 「状態」列の解決結果）は常に `false` で書く。描画側（[`renderer`]）は `stale` を見て文字色を
/// 薄くする——キャッシュの値は陳腐化しうるので、実測値と見分けが付く見た目にする。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CellOverride {
    pub text: String,
    pub stale: bool,
}

/// 1 セルに実際に描くテキスト（#1105 / #39）。**サイドテーブルに値があればそれが勝ち**、
/// 無ければ列の種別で分かれる——値を非同期解決で埋める列（[`columns::resolved_role`] が `Some`）は
/// 空セル、それ以外は行データ [`ItemRoles`] から引く。
///
/// サイドテーブルを「状態」列専用にしていない（#39）のは、**行データから同期的に導ける値を
/// 後から上書きしたい列**があるため。フォルダーサイズ計算はサイズ列の ` <dir>` を求めた値へ
/// 差し替える。上書きは意図して書いたときにだけ載り、`set_model`（再列挙）と差分適用で消える
/// ので、行データと食い違ったまま残ることはない。
///
/// 解決前・非対象項目（非クラウド・仮想パス・`..`）はエントリが無い。`stable_id` が
/// 引けないビュー（ツリー等）も同じ。アイコンの [`effective_icon`] と対をなす。
fn effective_cell_text<'a>(
    overrides: &'a HashMap<(usize, ColumnId), CellOverride>,
    stable_id: Option<usize>,
    column: ColumnId,
    roles: &'a crate::application::item_model::ItemRoles,
) -> Cow<'a, str> {
    if let Some(o) = stable_id.and_then(|k| overrides.get(&(k, column))) {
        return Cow::Borrowed(o.text.as_str());
    }
    if columns::resolved_role(column).is_some() {
        return Cow::Borrowed("");
    }
    cell_text(column, roles)
}

/// このセルの上書きが「キャッシュ由来（stale）」か（#1415）。上書きが無ければ `false`
/// （実測値でも陳腐扱いでもなく、単に無い）。
pub(super) fn is_cell_override_stale(
    overrides: &HashMap<(usize, ColumnId), CellOverride>,
    stable_id: Option<usize>,
    column: ColumnId,
) -> bool {
    stable_id
        .and_then(|k| overrides.get(&(k, column)))
        .is_some_and(|o| o.stale)
}

/// 行 `index` に実際に描くアイコンの iIcon。解決済み override があればそれを、
/// なければモデルの仮アイコン `placeholder` を使う。
fn effective_icon(
    overrides: &HashMap<usize, IconRef>,
    index: usize,
    placeholder: IconRef,
) -> IconRef {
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
        // アイコンサイズは既定（中）で作り、保存値の復元は seed_roles_updater_for_pane が行う（#883）。
        // グリッドのセル高はフォントの行高から導く（#1624）ため、フォントを先に作って実測する。
        let font = create_font(theme, dpi)?;
        let label = label_layout::LabelLayout::for_font(font);
        let metrics = build_metrics_for(
            mode,
            dpi,
            false,
            None,
            IconSize::default(),
            label.line_height(),
        );
        let headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();

        let state = Box::new(ViewState {
            model: None,
            layouter: Layouter::new(metrics.clone()),
            selection: SelectionManager::new(),
            focus_group: None,
            metrics,
            headers,
            viewport_height: 0,
            client_width: 0,
            dpi,
            palette: Palette::from_tokens(theme.colors()),
            alternating_fill: theme.alternating_row_fill(),
            inactive_dim: 0,
            search_highlight: None,
            search_highlight_marked_only: false,
            scroll_markers: scroll_markers::HitCache::default(),
            font,
            label,
            image_list: icon_helper::get_system_image_list(true),
            custom_image_list: None,
            svg_icon_cache: HashMap::new(),
            icon_overrides: HashMap::new(),
            cell_overrides: HashMap::new(),
            thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache::default(),
            scrolling: false,
            mode,
            icon_size: IconSize::default(),
            pending_icon_size: None,
            show_location: false,
            visible_columns: None,
            tree: TreeUiState::default(),
            dnd: dnd::DndState::default(),
            gesture: None,
            rubber: rubber_band::RubberBand::default(),
            sort: SortRequest::default(),
            pending_middle_click: None,
            pending_modifier_click: None,
            pre_modifier_click: None,
            filter_sel_backup: None,
            hover: HoverState::default(),
            info_tip: InfoTip::default(),
            tip_palette: TipPalette::from_tokens(theme.colors()),
            tip_thumbs: TipThumbCache::default(),
            tip_shown: None,
            pending_tip_thumb: None,
            tip_requested: TipThumbRequest::default(),
            last_command_target: CommandTargetSummary::default(),
            selection_summary_cache: None,
            columns: ColumnState::default(),
            placeholder: ViewPlaceholder::default(),
            inline: inline_edit::InlineEdit::default(),
            last_a11y: accessible::Snapshot::default(),
            uia_root: None,
        });

        // WS_BORDER でリスト外周に枠線を描く（ネイティブ ListView と同じ。2 ペイン時の
        // ペイン境界が背景と同化しないようにするため）。
        // WS_CLIPCHILDREN はインラインリネーム（#899）の EDIT を守るため。無いと自前描画の
        // `BitBlt` が子の上を塗り潰し、EDIT が再描画されるまで消えて見える。
        let style = WS_CHILD.0
            | WS_VISIBLE.0
            | WS_VSCROLL.0
            | WS_CLIPSIBLINGS.0
            | WS_CLIPCHILDREN.0
            | WS_BORDER.0;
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

        // 支援技術向けの名前（#802）。このクラスはウィンドウテキストを描画しないので、
        // 見た目を変えずに「ファイル一覧」「フォルダーツリー」と呼ばせられる。
        accessible::apply_accessible_name(handle, mode);

        // 外部（Explorer 等）→ NextFiler ドロップ（#588）を受けるため IDropTarget を登録する。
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
        // 一覧が入れ替わると編集中の表示 index は別項目を指す。編集は破棄する（#899）。
        inline_edit::cancel(self.handle);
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
                state.icon_size,
                state.label.line_height(),
            );
            apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
            install_metrics(state, metrics, None);
        }
        let count = model.count();
        // **同期より先にモデルを据える**（#1978）。`sync_model_layout` は引数ではなく
        // `state.model` を読むので、順番が逆だと `Layouter` に旧モデルの件数とグループ構成が
        // 入り、`set_model` の中で件数を入れ直す経路は他に無い。実測では 100 件の一覧から
        // 3 件へ差し替えた直後に 100 行ぶんのスクロール範囲と当たり判定が残り、逆向き
        // （3 件 → 50 件）では 50 件のうち 3 行しか描かれない。
        state.model = Some(model);
        sync_model_layout(state);
        state.layouter.set_scroll_offset(0);
        // 旧一覧で解決した実アイコンは新一覧では無効なので破棄する。
        state.icon_overrides.clear();
        // 非同期解決のセルテキスト（「状態」列, #1105）も旧一覧のものなので破棄する。残すと
        // 安定 ID の再利用で遷移先の無関係な行へ古い状態が出る（#1121 と同じ失敗の型）。
        state.cell_overrides.clear();
        // 旧一覧のサムネイルも無効。退避で HBITMAP を解放する（#534）。チップのもの（#1435）も
        // 同じ安定 ID 空間なので、残すと遷移先の無関係な項目に旧一覧の絵が出る。
        state.thumbnails.clear();
        state.tip_thumbs.clear();
        state.tip_requested.forget();
        state.tree.last_selected_node = None;
        // 新規一覧はモデルが既定（Name 昇順）。トグル基準もリセットする（#540 経路B P2）。
        state.sort.requested = None;
        // 新規一覧では即時フィルターの選択バックアップも破棄する（#642）。
        state.filter_sel_backup = None;
        // 旧一覧の hover 行は無効（次の WM_MOUSEMOVE で追従し直す）。インフォチップ（#896）も
        // 旧一覧の項目を指しているため畳む。hover は index キーなので、フェード（#682）も
        // 途中で止めて捨てる——残すと新しい一覧の**別の項目**が薄く光りながら消える。
        state.hover.fade.clear();
        stop_hover_fade(self.handle, state);
        cancel_info_tip(self.handle, state);
        // 一覧が入れ替わった＝スプリング遷移（#902）の遷移先が届いた。ここで初めて再武装する
        // （遷移が非同期なので、古い一覧の上で連続発火させないためのガード）。スプリング以外の
        // 経路で来た `set_model` でも戻して構わない——`spring_disarmed` が立つのはスプリング発火
        // 直後だけで、そこから一覧が入れ替わったなら再武装してよい状況にほかならない。
        state.dnd.spring_disarmed = false;
        state.selection.reset();
        // 旧一覧のグループ見出しを指したままのキーボードフォーカス（#1292）も落とす。件数が同じ
        // 一覧へ差し替わると `focused` の範囲検証だけでは古い値が残り得る。
        state.focus_group = None;
        state.selection.set_count(count);
        // List モードは現行 ListView と同じく一覧反映時に先頭行へ選択・フォーカスを作る
        // （pane_controller の set_selected_item(index_to_select) 相当）。
        // Tree モードは既定選択を作らない。ツリーの選択は sync_tree_with_current_path が
        // 「現在パスのノード」を選択して与える。既定で先頭ルート（ユーザーフォルダー等）を選ぶと、
        // クラウド展開等の構造変更時にその無関係なノードへ選択が残って見える (#503 実機指摘 #10)。
        if count > 0 && state.mode != ViewMode::Tree {
            state.selection.select_single(0);
        }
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
        sync_model_layout(state);
        state.selection.set_count(count);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// インラインリネーム（#899）を表示順 `index` の行で開始する。開始できたら `true`。
    /// 範囲外・`..` では `false` を返し、呼び出し側はダイアログへフォールバックする。
    /// `initial` は行の表示名の代わりに使う初期テキスト（#2414）。
    pub fn begin_inline_rename(&self, index: usize, initial: Option<&str>) -> bool {
        // 呼び出し側が実名を渡した＝実名で編集する一覧（Shell 一覧, #2414）。根の行
        // （パス末尾が無い）は親が編集を始めない（`start_inline_rename_at`）ので、ここへは来ない。
        inline_edit::begin(self.handle, index, initial, initial.is_some())
    }

    /// インラインリネーム（#1050）をノードハンドル `node` の行で開始する。開始できたら `true`。
    /// 折り畳まれていて可視でないノード・ツリーモード以外では `false`。
    pub fn begin_inline_rename_node(&self, node: usize) -> bool {
        let Some(index) = ({
            let Some(state) = (unsafe { state_mut(self.handle) }) else {
                return false;
            };
            if state.mode != ViewMode::Tree {
                return false;
            }
            state
                .model
                .as_deref()
                .and_then(|m| m.as_tree())
                .and_then(|t| t.visible_index_of(node))
        }) else {
            return false;
        };
        inline_edit::begin(self.handle, index, None, false)
    }

    /// インラインリネームが確定した `(表示 index, 新しい名前)` を取り出す（取り出すとクリア）。
    /// ツリーの確定は表示 index では返らない（[`Self::take_pending_rename_node`] を使う）。
    pub fn take_pending_rename(&self) -> Option<(usize, String)> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending(state)
    }

    /// `Tab` / `Shift+Tab` で続けて編集したい隣の行の**表示 index** を取り出す（取り出すと
    /// クリア、#1453）。`ILVN_RENAME_COMMIT` 受信時に確定内容と対で引き取り、呼び出し側が
    /// その場で名前と実体パスへ解決する。
    pub fn take_pending_advance(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending_advance(state)
    }

    /// スプリング遷移（#902）の遷移先の表示インデックスを取り出す（取り出すとクリア）。
    /// `ILVN_SPRING_NAVIGATE` 受信時に呼ぶ。
    pub fn take_pending_spring(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::take_pending_spring(state)
    }

    /// 中クリックされた行の**表示 index** を取り出す（取り出すとクリア、#1418）。
    /// `ILVN_MIDDLE_CLICK` 受信時に List/Grid のビューへ呼ぶ。ツリーモードでは常に `None`
    /// （あちらが保持しているのはノードハンドルで、表示 index として読むと別物になる）。
    pub fn take_pending_middle_click(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode == ViewMode::Tree {
            return None;
        }
        state.pending_middle_click.take()
    }

    /// インフォチップ用に生成してほしいサムネイルの `(表示 index, 安定 ID)` を取り出す（取り出すと
    /// クリア、#1435）。`ILVN_TIP_THUMBNAIL_WANTED` 受信時に呼ぶ。
    pub fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_tip_thumb.take()
    }

    /// インフォチップ用のサムネイル生成（#1435）の結果を受け取る。`thumb` が `None` なら
    /// 「作れなかった」として覚え、同じ項目では頼み直さない。最後に頼んだ項目でなければ
    /// （頼んだ後に一覧が差し替わった・その項目が変わった）捨てる。
    ///
    /// 今その項目のチップが出ていれば、絵を添えて同じアンカーで出し直す（チップが大きくなる
    /// ので位置は測り直す）。畳まれた後に届いたものはキャッシュに入れるだけで、次に止まったとき
    /// 最初から絵付きで出る。
    pub fn apply_tip_thumbnail(
        &self,
        source_id: usize,
        thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            // ビュー破棄後: thumb はここで drop され HBITMAP が解放される。
            return;
        };
        if !state.tip_requested.accept(source_id) {
            return;
        }
        state.tip_thumbs.insert(source_id, thumb);
        let Some(shown) = state
            .tip_shown
            .as_ref()
            .filter(|s| s.source_id == source_id)
        else {
            return;
        };
        let (content, anchor) = (shown.content.clone(), shown.anchor);
        let Some(Some(image)) = state.tip_thumbs.get(source_id) else {
            return;
        };
        let owner = unsafe { GetAncestor(self.handle, GA_ROOT) };
        let (palette, dpi) = (state.tip_palette, state.dpi);
        state
            .info_tip
            .show(owner, &content, Some(image), palette, dpi, anchor);
        // 自動消灯は出し直しから数え直す。消灯の直前に届くと、絵付きのチップが一瞬で消える。
        unsafe {
            SetTimer(
                Some(self.handle),
                INFOTIP_AUTOPOP_TIMER_ID,
                INFOTIP_AUTOPOP_MS,
                None,
            );
        }
    }

    /// 中クリックされたツリーノードのハンドルを取り出す（取り出すとクリア、#1418）。
    /// `ILVN_MIDDLE_CLICK` 受信時にツリーのビューへ呼ぶ。List/Grid では常に `None`。
    pub fn take_pending_middle_click_node(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        state.pending_middle_click.take()
    }

    /// 修飾キー付きで左クリックされたツリーノードと、その意図を取り出す（取り出すとクリア、
    /// #1468）。`ILVN_TREE_MODIFIER_CLICK` 受信時に呼ぶ。ツリー以外では常に `None`。
    pub fn take_pending_modifier_click_node(&self) -> Option<(usize, ModifierClickAction)> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        state.pending_modifier_click.take()
    }

    /// ツリーのインラインリネームが確定した `(ノードハンドル, 新しい名前)` を取り出す
    /// （取り出すとクリア、#1050）。
    pub fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending_node(state)
    }

    /// テーマ（DPI・ダーク/ライト・フォント・言語）を再適用する。
    pub fn apply_theme(&self, theme: &Theme) {
        // 編集中の EDIT は現在のフォント・配色を握っている。作り直す前に畳む（#899）。
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let dpi = current_dpi(self.handle);
        let is_dark = theme.get_current_mode() == ThemeMode::Dark;

        // フォントは幾何より先に差し替える（#1624）。グリッドのセル高・ラベル枠は行高から
        // 導くので、旧フォントの行高で metrics を作ると新しいフォントと 1 世代ずれる。
        // `LabelLayout` を作り直すことで中間省略のキャッシュ（#1625）も同時に空になる
        // ——旧フォントで詰めた文字列を新フォントで描くと、`DT_END_ELLIPSIS` が拡張子を食う。
        // フォントの生成に失敗したときは差し替えないので、キャッシュもそのままで正しい。
        if let Ok(font) = create_font(theme, dpi) {
            let old = std::mem::replace(&mut state.font, font);
            unsafe {
                let _ = DeleteObject(old.into());
            }
            state.label = label_layout::LabelLayout::for_font(state.font);
        }

        // 件数・スクロール量・ビューポート高を保ったまま新しい DPI でレイアウトを作り直す。
        // 検索結果の「場所」列（#653）の有無は現在の表示状態を維持する。
        let count = state.model.as_ref().map_or(0, |m| m.count());
        let mut metrics = build_metrics_for(
            state.mode,
            dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        // 列幅の上書き（#834）は 96dpi 論理 px。新 DPI で換算し直して維持する。
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, dpi);
        let mut layouter = Layouter::new(metrics.clone());
        layouter.set_item_count(count);
        layouter.set_group_layout(state.model.as_deref().and_then(group_layout_of));
        layouter.set_viewport_height(state.viewport_height);
        layouter.set_scroll_offset(state.layouter.scroll_offset());

        install_metrics(state, metrics, Some(layouter));
        // DPI が変わったら、旧 DPI の実ピクセルで生成したサムネイルは新しい枠と合わない（#883）。
        // 枠だけ大きくなって旧ビットマップが拡大表示され続けるのを避けるため破棄する。サイズ段の
        // 変更時と同じ扱いで、新しい実ピクセルでの再投入は呼び出し側（`LayoutController::
        // apply_theme_all`）が `dpi_changed` を見て再 seed する。
        if state.dpi != dpi {
            let _ = state.thumbnails.clear();
            // チップの要求サイズ（#1435）も DPI 換算なので同じく作り直させる。生成待ちの旧 DPI の
            // 結果も受け取らない（受け取るとキャッシュに戻り、拡大しないので小さいまま出続ける）。
            state.tip_thumbs.clear();
            state.tip_requested.forget();
        }
        state.dpi = dpi;
        state.palette = Palette::from_tokens(theme.colors());
        // 交互行色（#1430）も同じ 1 か所で取り直す。設定変更（`Theme` ごと作り直される）と
        // ハイコントラスト切替（`refresh_colors` が `high_contrast` を読み直す）のどちらも
        // `apply_theme` を通るので、片方だけ古い状態が残らない。
        state.alternating_fill = theme.alternating_row_fill();
        // 表示中のチップは旧配色・旧 DPI のまま残るため畳む（次の hover で作り直す）。
        state.tip_palette = TipPalette::from_tokens(theme.colors());
        cancel_info_tip(self.handle, state);
        // ツリーモードは名前列をクライアント幅へ追従させる（DPI 変更で列幅が変わるため）。
        sync_tree_column_width(state);
        // グリッドモードはセル寸法・列数を新 DPI/幅で作り直す（#535）。
        sync_grid_layout(state);

        apply_window_dark_mode(self.handle, is_dark);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// 非アクティブペインの減光量を設定する（#1429）。`alpha` は中身の上へ被せる地色ベールの
    /// 不透明度で、0 は減光しない。値が変わったときだけ再描画する（配る側は状態が動かなくても
    /// 呼ぶため、毎回無効化すると 2 ペインぶんの全面再描画がナビゲーションのたびに走る）。
    pub fn set_inactive_dim(&self, alpha: u8) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.inactive_dim == alpha {
            return;
        }
        state.inactive_dim = alpha;
        self.invalidate();
    }

    /// インクリメンタルサーチの一致範囲ハイライトに使う照合器を設定する（#1469）。`None` は
    /// ハイライトしない。`marked_only` はマークサーチ中（#2293 M2）かどうかで、真のときは
    /// 未チェック行の一致箇所を塗らない。前と同じ照合器（`Arc::ptr_eq`、`None` 同士も含む）
    /// かつ `marked_only` も等しいなら no-op——配る側（[`SearchController::sync_highlight`]）は
    /// 状態が動かなくても全ビューへ毎回呼ぶため、ここで弾かないと検索中の全再描画のたびに
    /// 全ビューが無効化される。
    ///
    /// [`SearchController::sync_highlight`]: crate::presentation::windows::window_state::SearchController::sync_highlight
    pub fn set_search_highlight(
        &self,
        matcher: Option<
            std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>,
        >,
        marked_only: bool,
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let matcher_unchanged = match (&state.search_highlight, &matcher) {
            (None, None) => true,
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        };
        if matcher_unchanged && state.search_highlight_marked_only == marked_only {
            return;
        }
        state.search_highlight = matcher;
        state.search_highlight_marked_only = marked_only;
        self.invalidate();
    }

    /// 現在の表示モード（#535）。ビュー未初期化なら `None`。
    pub fn view_mode(&self) -> Option<ViewMode> {
        unsafe { state_mut(self.handle) }.map(|s| s.mode)
    }

    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。
    ///
    /// 生成時（`ItemListView::new`）と同じ [`accessible::apply_accessible_name`] を通す。名前は
    /// 表示モードで変わる（一覧かフォルダーツリーか）ので、**そのときのモードから引き直す**
    /// ——生成時のモードを覚えて使うと、List ⇄ Grid ⇄ Tree の切り替え後に古い名前を載せる。
    pub fn apply_accessible_name(&self) {
        if let Some(mode) = self.view_mode() {
            accessible::apply_accessible_name(self.handle, mode);
        }
    }

    /// コンテンツペインの表示モードを List ⇄ Grid で切り替える（#535）。
    ///
    /// Tree モード（左ペイン）は別種のビューのため対象外（呼ばれても無視）。件数・ビューポート高・
    /// 選択・チェック・解決済みアイコン/サムネイルは保持し、スクロールは先頭へ戻す（幾何単位が
    /// モード間で異なり px 位置の保存が無意味なため）。列定義・セル寸法を作り直し再描画する。
    /// 生成ゲート（`thumbnails_enabled`）の ON/OFF と再投入は呼び出し側（PaneController）が行う。
    pub fn set_view_mode(&self, mode: ViewMode) {
        let _ = apply_display_geometry(self.handle, Some(mode), None);
    }

    /// 現在のグリッドアイコンサイズ段（#883）。ビュー未初期化なら `None`。Grid モード以外でも
    /// 保持している値を返す（詳細表示中も「次にグリッドにしたときのサイズ」として意味を持つ）。
    pub fn icon_size(&self) -> Option<IconSize> {
        unsafe { state_mut(self.handle) }.map(|s| s.icon_size)
    }

    /// このビューが現在レイアウトに使っている DPI。ビュー未初期化なら `None`。
    /// 論理 px の設定値（アイコンサイズ段など）を実ピクセルへ換算する呼び出し側が使う（#883）。
    pub fn dpi(&self) -> Option<u32> {
        unsafe { state_mut(self.handle) }.map(|s| s.dpi)
    }

    /// グリッドのアイコンサイズ段を設定する（#883）。同じ段なら no-op。
    ///
    /// セル幾何を作り直して再描画する。**サムネイル LRU キャッシュは破棄する**（枠の一辺が変われば
    /// キャッシュ済みビットマップは要求サイズと合わず、拡大すると滲むため）。破棄した安定 ID は
    /// 戻り値で返すので、呼び出し側は解決層で未解決へ戻し、新しいサイズで再投入する。
    #[must_use = "破棄した安定 ID は roles_updater で未解決へ戻す必要がある"]
    pub fn set_icon_size(&self, size: IconSize) -> Vec<usize> {
        apply_display_geometry(self.handle, None, Some(size))
    }

    /// Ctrl+ホイールで確定した新しい表示段（表示モード＋アイコンサイズ）を取り出す（#883）。
    /// 一度取ると `None` に戻る。親（`listview_notify_handler`）が `ILVN_ICON_SIZE_CHANGED`
    /// 受信時に呼び、config へ保存してサムネイルを再投入する。
    pub fn take_pending_icon_size(&self) -> Option<(ViewMode, IconSize)> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.pending_icon_size.take())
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
        state.tree.pending_expand.take()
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
    /// 以後もこのノードの子を並べ替えない（セクション見出し直下の固定配置用。
    /// ピン留め #657 / クラウド #656 / WSL #658）。
    pub fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_impl(node, children, true)
    }

    fn set_children_impl(&self, node: usize, children: Vec<FileItem>, ordered: bool) -> Vec<usize> {
        // 子の取り付けで下の行の表示 index がずれる。編集中のインラインリネーム（#1050）は
        // 畳む（放っておくと EDIT が無関係な行の上に浮いたまま残る）。遅延ロードは非同期
        // 完了で届くため、編集中に別ノードの populate が着地する経路が実在する。
        inline_edit::cancel(self.handle);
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
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        handles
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

/// `hwnd` が本ビューのウィンドウクラス（[`CLASS_NAME`]）か。
///
/// ビューの外から受け取った `HWND` の `GWLP_USERDATA` を [`ViewState`] として読む前に使う。
/// 破棄済みの `HWND` は値が別のウィンドウへ再利用され得るため、クラスを確かめずに読むと
/// 別クラスが同じ場所に置いた状態（`TabState` 等）を `ViewState` と誤って解釈する。
fn is_item_list_view(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    // クラス名の定義元は `CLASS_NAME` の 1 箇所。リテラルを二重に持たない。
    let expected = unsafe { CLASS_NAME.as_wide() };
    expected == &buf[..len as usize]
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
/// わたるため、個々のハンドラーへ通知を書き足すのではなく、出口 1 箇所で差分を見る。
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = unsafe { dispatch(hwnd, msg, wparam, lparam) };
    unsafe { notify_command_target_if_changed(hwnd) };
    // 支援技術への通知（#802 / #1223）。`notify_command_target_if_changed` と同じく、変化させた側に
    // 通知を覚えさせず、毎メッセージ後に現在値を導出して前回と比べる。ビュー外からの変更
    // （`set_model` 等）も再描画を伴うため、続く `WM_PAINT` でここに乗る。
    // 差分は 1 度だけ採り、MSAA（WinEvent）と UIA の両方へ配る（2 度採ると 2 度目は空になる）。
    let a11y = accessible::pending_events(hwnd);
    if a11y.any() {
        accessible::notify_changes(hwnd, &a11y);
        uia::notify_changes(hwnd, &a11y);
    }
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
        // インフォチップ（#896）は「マウスが行の上で止まっている」間だけのもの。ユーザーが
        // 何か操作した合図（クリック・キー入力・スクロール・フォーカス喪失・リサイズ・離脱）は
        // すべてここで一括して畳む。行の移動そのものは apply_hot が扱う。
        if matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONDBLCLK
                | WM_MBUTTONUP
                | WM_KEYDOWN
                | WM_MOUSEWHEEL
                | WM_VSCROLL
                | WM_KILLFOCUS
                | WM_CONTEXTMENU
                | WM_SIZE
                | WM_MOUSELEAVE
        ) && let Some(state) = state_mut(hwnd)
        {
            cancel_info_tip(hwnd, state);
        }
        // グループ見出しのキーボードフォーカス（#1292）へ**入れるのはキーボードだけ**。
        // マウスを押した時点で必ず外し、以降は選択のカレント行がフォーカスに戻る。個々の
        // クリック処理（行選択・見出しトグル・ラバーバンド・D&D）へ散らすと入口を足すたびに漏れる。
        //
        // **外したらここで再描画も要求する。** 後続の処理が必ず invalidate するとは限らない
        // ——行に当たらない右クリックは `DefWindowProcW` へ抜けるだけ、右ドラッグ候補は capture を
        // 取って早期 return する。状態だけ先に外れると、画面に旧見出しのフォーカス枠が残る。
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
        ) && let Some(state) = state_mut(hwnd)
            && group_focus::clear(state)
        {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // 支援技術からの問い合わせ（#802）。クライアント領域の中身（行）を公開するのは
            // `OBJID_CLIENT` だけで、ウィンドウ枠（`OBJID_WINDOW`）やキャレット等は既定の
            // 標準オブジェクトに任せる。
            // 支援技術からの問い合わせ。MSAA（#802）と UIA ネイティブ（#1223）は併存し、
            // クライアントが要求した object id で振り分ける。
            WM_GETOBJECT if lparam.0 as i32 == OBJID_CLIENT.0 => {
                accessible::on_get_object(hwnd, wparam)
            }
            WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
                uia::on_get_object(hwnd, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1), // 全面を WM_PAINT で塗るのでちらつき防止に何もしない
            WM_PAINT => {
                if let Some(state) = state_mut(hwnd) {
                    // 常時オートフィット（#1829）のデバウンスを張る唯一の場所。印を立てる側
                    // （`sync_model_layout` / `relabel_headers`）は `hwnd` を持たないうえ、
                    // 内容や列が変わった経路は必ず無効化してここへ来る。非表示の間は来ないが、
                    // 印は残るので現れたときに合う。
                    autofit::arm_if_dirty(hwnd, state);
                    // 一致マーカー（#2294）の一致集合を今の状態へ合わせる。変わっていれば帯を
                    // 無効化するので、`BeginPaint` より前（更新領域が確定する前）に呼ぶ。
                    scroll_markers::refresh(hwnd, state);
                    renderer::paint(hwnd, state);
                } else {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            // インラインリネーム（#899）の EDIT 背景・文字色。EDIT は自前描画しないため、
            // ダーク/ライトの追随はこのブラシと文字色で行う。
            //
            // 地は `Palette::bg` ではなく [`inline_edit::ground`]（#1430）。EDIT は文字を不透明
            // 背景で描くので、行矩形を実際に塗るのは**ブラシではなくここの `SetBkColor`** で、
            // ここだけ地色のままにすると交互行色の帯の行で編集枠の中だけ白く抜ける。
            WM_CTLCOLOREDIT => {
                let colors = state_mut(hwnd).and_then(|s| {
                    inline_edit::brush(s).map(|b| (b, s.palette.text, inline_edit::ground(s)))
                });
                match colors {
                    Some((brush, text, bg)) => {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        SetTextColor(hdc, text);
                        windows::Win32::Graphics::Gdi::SetBkColor(hdc, bg);
                        LRESULT(brush.0 as isize)
                    }
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            // インラインリネームの終了要求（EDIT のサブクラスがポストする）。
            ILVM_INLINE_FINISH => {
                inline_edit::finish(hwnd, wparam.0 != 0, lparam.0 as i32);
                LRESULT(0)
            }
            m if m == ILVM_NAV_EDGE => {
                // 見出しフォーカス（#1292）が残ったままだと、その下の行移動へ渡らない
                // （WM_KEYDOWN の「扱わないキーは見出しを外してから通常処理へ」と同じ扱い）。
                group_focus::drop_focus(hwnd);
                let (to_end, extend) = decode_nav_edge(wparam);
                if let Some(state) = state_mut(hwnd) {
                    input::handle_edge_nav(hwnd, state, to_end, extend);
                }
                // 借用を手放してから WM_KEYDOWN と同じ後処理を通す。
                notify_after_key_nav(hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(state) = state_mut(hwnd) {
                    let width = (lparam.0 & 0xFFFF) as i32;
                    let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    // 幅が変われば常時オートフィット（#1829）の答えも変わる。**クライアント幅は
                    // 列幅の上限**（`autofit::fitted_width` → `clamp_width`）なので、狭いペインで
                    // 上限に張り付いた列は広げても省略されたまま、広いペインで決めた列は狭めると
                    // 画面外へはみ出したままになる。内容も列構成も変わらないので、ここで印を
                    // 立てないとその一覧を見ているあいだ二度と合わない。
                    let width_changed = width != state.client_width;
                    if width_changed {
                        autofit::mark_dirty(state);
                    }
                    state.viewport_height = height;
                    state.client_width = width;
                    state.layouter.set_viewport_height(height);
                    // 幅が変われば、収まる列も変わる（#1422）。広げれば隠れていた列が戻る。
                    if width_changed {
                        refresh_auto_hide(state);
                    }
                    // ツリーモードは名前列をクライアント幅へ追従させる。
                    sync_tree_column_width(state);
                    // グリッドモードは幅が変わると列数が変わるため反映する（#535）。
                    sync_grid_layout(state);
                    update_scrollbar(hwnd, state);
                }
                // 編集中のインラインリネーム（#899）を新しい行位置へ追従させる。
                inline_edit::reposition(hwnd);
                // 全面を無効化する（#1967）。クラススタイルは `CS_DBLCLKS` のみで、親のレイアウトも
                // `DeferWindowPos` で新たに露出した帯しか無効化しないため、**拡大前のクライアント
                // 矩形ぶんの画素はそのまま保持される**。そしてその画素の「正しい姿」は変わっている
                // ——`set_viewport_height` の `clamp_scroll` でスクロール位置が丸まり、
                // `sync_tree_column_width` で名前列の幅＝ラベルの中間省略も変わる。締めなければ
                // 次に何かが全面を無効化するまで古い描画が残る（アイコンの非同期解決などは項目単位の
                // 無効化しかしないので、部分的に上書きされてさらに読みにくくなる）。
                //
                // 保持された領域だけに絞る最適化は入れない。このビューの他のミューテーターは全て
                // 全面無効化で締めており、`paint` 側が `GetUpdateRgn` で更新領域に絞って描く。
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                // リサイズで可視範囲が変わる。スクロールではないので scrolling は触らない。
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_VSCROLL => {
                if let Some(state) = state_mut(hwnd) {
                    handle_vscroll(hwnd, state, (wparam.0 & 0xFFFF) as u32);
                }
                inline_edit::reposition(hwnd);
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            // Ctrl+ホイールは表示段の変更（#883・Explorer 準拠）で、スクロールはしない。
            // ガードでツリーを外しているのは、段を持たないツリーで Ctrl を押しているだけで
            // スクロールが死なないようにするため（外すと下の通常アームへ落ちて従来どおり動く）。
            WM_MOUSEWHEEL
                if wparam.0 & MK_CONTROL_BIT != 0
                    && state_mut(hwnd).is_some_and(|s| s.mode != ViewMode::Tree) =>
            {
                let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                if shift_display_ladder(hwnd, wheel_delta) {
                    // 段が実際に動いたときだけ親へ通知する（両端でさらに回しても no-op）。
                    // 借用は `shift_display_ladder` 内で閉じており、ここでは保持していない。
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_ICON_SIZE_CHANGED);
                }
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
                    let prev_offset = state.layouter.scroll_offset();
                    state
                        .layouter
                        .set_scroll_offset(prev_offset + wheel_offset_delta(wheel_delta, row_h));
                    sync_scroll_pos_scrolled(hwnd, state, prev_offset);
                }
                inline_edit::reposition(hwnd);
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SCROLL_END_TIMER_ID => {
                on_scroll_end(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == AUTOSCROLL_TIMER_ID => {
                // 端ホバーの自動スクロールはラバーバンド（#838）と D&D（#590）が同じタイマーを
                // 使う（同時には起きない）。進行中のほうが処理する。
                if !rubber_band::on_autoscroll_tick(hwnd) {
                    dnd::on_autoscroll_tick(hwnd);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SPRING_TIMER_ID => {
                dnd::on_spring_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == INFOTIP_TIMER_ID => {
                // hover 滞留が閾値を超えた（#896）。
                show_info_tip(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                // hover のフェードを 1 コマ進める（#682）。
                on_hover_fade_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == INFOTIP_AUTOPOP_TIMER_ID => {
                if let Some(state) = state_mut(hwnd) {
                    cancel_info_tip(hwnd, state);
                }
                LRESULT(0)
            }
            // 常時オートフィット（#1829）。内容・列構成の変化が静まったので全列を合わせ直す。
            WM_TIMER if wparam.0 == AUTOFIT_TIMER_ID => {
                autofit::run_pending(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                // 列リサイズ（#834）進行中はヘッダー境界ドラッグに追従する（最優先）。
                if state_mut(hwnd).is_some_and(|s| s.columns.resize.is_some()) {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    update_column_resize(hwnd, x);
                    LRESULT(0)
                }
                // 内部 D&D（#587）進行中のみドラッグ追従。それ以外は既定処理。
                else if state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    dnd::on_drag_move(hwnd, wparam.0);
                    LRESULT(0)
                }
                // ラバーバンド（#838）進行中は矩形を伸ばす。hover 追跡はしない（選択中のため）。
                else if state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    rubber_band::on_mouse_move(hwnd, x, y);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.gesture.is_some()) {
                    // マウスジェスチャ（#1436）の追跡中は方向列を積む。hover 追跡はしない。
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    gesture::on_move(hwnd, x, y);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.dnd.rdrag.is_some()) {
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
                // カーソルがビューを離れたら hover を消す（#731）。フェード（#682）でも
                // 「離れる」は行から行への移動と同じ扱いで、直前の行が退場していく。
                if let Some(state) = state_mut(hwnd) {
                    state.hover.mouse_tracking = false;
                    set_hover_target(hwnd, state, None);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // 列リサイズ（#834）を確定し、親へ列幅保存を通知する。
                if state_mut(hwnd).is_some_and(|s| s.columns.resize.is_some()) {
                    if finish_column_resize(hwnd) {
                        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COLUMN_RESIZED);
                    }
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    dnd::finish_drag(hwnd, wparam.0);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    // ラバーバンド（#838）を確定する。選択はそのまま残す。離した位置は最後の
                    // 矩形として反映されるため、ここで渡す。
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    rubber_band::finish(hwnd, x, y);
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
                    state.dnd.rdrag = None;
                    state.columns.resize = None;
                    // マウスジェスチャ（#1436）の追跡も捨てる（離す前に奪われた＝実行しない）。
                    gesture::cancel(state);
                }
                dnd::cancel_drag(hwnd);
                // ラバーバンド（#838）も中断し、開始時点の選択へ戻す。
                rubber_band::cancel(hwnd);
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
                // 自動スクロール・スプリングタイマーを止め、ハイライトを消す（対象から離脱・ドロップ確定）。
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
                if let Some(state) = state_mut(hwnd) {
                    state.dnd.autoscroll_dir = 0;
                    state.dnd.spring_target = None;
                    // ビューから離脱したので再武装を戻す（遷移先の一覧が届かないまま離れた場合に
                    // このビューへ戻ってきてもスプリングが死んだままにならないようにする, #902）。
                    state.dnd.spring_disarmed = false;
                    if state.dnd.drop_highlight != DropHighlight::None {
                        state.dnd.drop_highlight = DropHighlight::None;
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
                // 前の押下の控え（#1737）は、この押下がダブルクリックの 1 打目でなければ用済み。
                // 控え直すのは下の `handle_click` の直前だけ。
                if let Some(state) = state_mut(hwnd) {
                    state.pre_modifier_click = None;
                }
                // 列ヘッダー境界のグリップを掴んだら列リサイズを開始する（#834）。ソート判定より
                // 先に見て、境界上ではソートせずリサイズを優先する。
                if let Some(col) = state_mut(hwnd).and_then(|s| resize_target_at(s, x, y)) {
                    begin_column_resize(hwnd, col, x);
                    return LRESULT(0);
                }
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                // 列ヘッダー上のクリックはソート要求（#540 Phase 2）。トグルを計算して保留に立て、
                // 借用を手放してから親へ通知する。行のクリック処理（選択変更・D&D）には進めない。
                if header_click_to_pending_sort(hwnd, x, y, ctrl) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // グループ見出し行のクリックは折りたたみ/展開（#880）。見出し行は「行の無い余白」
                // ではないので、ラバーバンド（#838）の開始判定より先に捌かないと、見出しから
                // ドラッグしたときに矩形選択が始まってしまう。
                if view_ops::toggle_group_header_at(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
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
                        //
                        // **ピン留めセクションの行だけは例外**（#1899）。あちらで掴むのは登録
                        // レコードであって参照先の実体ではないので、`C:\` やクラウドサービスの
                        // ルートをピン留めしていると「ピンにできるのに並べ替えだけできない」
                        // 行ができてしまう。除外は「掴めるようにする」ところまでで、転送元に
                        // なれないことは変えない——下の分岐で OLE ドラッグ（`CF_HDROP`）を作らず
                        // 手動内部 D&D へ直行させるので、セクションの外へ落としても既存の門番
                        // （ルートは #1164 / 合成コンテナはソースが組めない）が止める。
                        let pinned_row = dnd::grabbed_pinned_row(hwnd);
                        let is_undraggable = state_mut(hwnd).is_some_and(|s| {
                            s.model
                                .as_deref()
                                .and_then(|m| m.item_at(grabbed))
                                .is_some_and(|it| blocks_drag_start(&it.path, pinned_row))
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
                        //
                        // **転送元になれないピン行は OLE を試さない**（#1899）。ここで
                        // `CF_HDROP` を作ると、ドライブルートのピンが「`C:\` のドラッグ」として
                        // 外へ出ていく——別ボリュームへ落とせばドライブ丸ごとのコピーになる。
                        // 手動内部 D&D なら宛先の解決が並べ替えか既存の門番かに閉じる。
                        let record_only = state_mut(hwnd).is_some_and(|s| {
                            s.model
                                .as_deref()
                                .and_then(|m| m.item_at(grabbed))
                                .is_some_and(|it| record_only_drag(&it.path, pinned_row))
                        });
                        if record_only || !dnd::try_begin_external_drag(hwnd, false) {
                            dnd::begin_drag(hwnd, grabbed);
                        }
                        return LRESULT(0);
                    }
                }
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                let shift = wparam.0 & MK_SHIFT_BIT != 0;
                // ツリーの修飾キークリック（#1468）: `Alt` = 新規タブ、`Ctrl` = もう一方のペイン。
                // 選択（＝ナビゲート）は動かさず、対象ノードだけ親へ渡す——中クリック（#1418）と
                // 同じ規約で、ハイライトを動かさずに何度でも送れる。
                //
                // **ここは D&D の分岐より後**でなければならない。`Ctrl+ドラッグ` はシェル標準の
                // 「コピー」修飾で、上の `DragDetect` が閾値超えを拾って外部/内部 D&D へ入る。
                // 判定を前へ出すと、ツリーからの `Ctrl+ドラッグ` が「もう一方のペインで開く」に
                // 化けてコピーが始められなくなる。ここへ落ちてくるのは**閾値未満で離された**
                // ＝クリックだったときだけ。
                //
                // `Alt` は `wparam` に載らない（`MK_*` は Ctrl/Shift/ボタンのみ）ので
                // `GetKeyState` で読む。判定そのものは [`modifier_click_action`] が持ち、
                // ここは押下状態を渡すだけにしてある。
                if state_mut(hwnd).is_some_and(|s| s.mode == ViewMode::Tree) {
                    let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    if let Some(action) = modifier_click_action(ctrl, alt) {
                        let hit = state_mut(hwnd).and_then(|s| {
                            let index = s.layouter.hit_test(x, y)?;
                            let node = s
                                .model
                                .as_deref()
                                .and_then(|m| m.as_tree())
                                .and_then(|t| t.node_at_visible(index))?;
                            s.pending_modifier_click = Some((node, action));
                            Some(())
                        });
                        if hit.is_some() {
                            notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_MODIFIER_CLICK);
                            return LRESULT(0);
                        }
                        // 行に当たらない（余白）ときは通知を送らず、通常の余白クリックへ落とす。
                    }
                }
                // ラバーバンド（#838）: 行の無い余白で押されたら、内部 D&D と同じく `DragDetect` で
                // 閾値超えの移動を待つ。超えたら矩形選択、超えないまま離されたら下の
                // `handle_click`（＝余白クリックで選択解除）へ落とす。
                if state_mut(hwnd).is_some_and(|s| rubber_band::can_start(s, x, y)) {
                    let mut pt = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut pt);
                    if DragDetect(hwnd, pt).as_bool() {
                        rubber_band::begin(hwnd, x, y, ctrl);
                        return LRESULT(0);
                    }
                }
                if let Some(state) = state_mut(hwnd) {
                    // 修飾クリックはチェックまで書き換える（#600）。この修飾の組にダブルクリックの
                    // 割り当てがあるなら、2 打目でコマンドへ進んだときに戻せるよう控えておく
                    // （#1737）。割り当てが無ければ 2 打目は従来どおりの活性化なので控えない。
                    if state.mode != ViewMode::Tree && (ctrl || shift) {
                        let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                        let mods = binding::Modifiers { ctrl, shift, alt };
                        if binding::double_click_command(mods).is_some() {
                            state.pre_modifier_click = Some((
                                state.selection.snapshot(),
                                state.selection.structure_epoch(),
                            ));
                        }
                    }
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
                // インラインリネーム（#899）中にアプリが非アクティブ化され、復帰でフォーカスが
                // 一覧へ戻された場合は EDIT へ引き渡す（そのままだとキー入力が一覧のコマンドとして
                // 食われる）。委譲したらここで終わり。
                if inline_edit::refocus_if_parked(hwnd) {
                    return LRESULT(0);
                }
                // ネイティブ ListView の NM_SETFOCUS 相当。親がアクティブペイン切替に使う。
                // 即時フィルター中（#642）で可視のフォーカス行が無ければ先頭可視行を選ぶ
                // （フィルター前のフォーカス行が隠れているケースの起点作り）。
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
            // 中クリック（#1418）。行の上で離されたら、その行を「バックグラウンドの新規タブで
            // 開く」対象として親へ渡す。
            //
            // 押下ではなく**離した側**で決める（左ボタンのクローズ・タブバーの中クリックと同じ
            // 規約）。フォーカスは移さない——見えている場所が変わらない操作なので、手元だけが
            // 飛ぶのを避ける。行に当たらなければ通知ごと送らず `DefWindowProcW` へ通す。
            //
            // モード分岐はここ 1 か所。ツリーは表示 index をノードハンドルまで解決してから置く
            // （親が引く `item_map` の鍵がノードで、表示 index では引けない）。
            WM_MBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let hit = state_mut(hwnd).and_then(|s| {
                    let index = s.layouter.hit_test(x, y)?;
                    let target = if s.mode == ViewMode::Tree {
                        s.model
                            .as_deref()
                            .and_then(|m| m.as_tree())
                            .and_then(|t| t.node_at_visible(index))?
                    } else {
                        index
                    };
                    s.pending_middle_click = Some(target);
                    Some(())
                });
                if hit.is_some() {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_MIDDLE_CLICK);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // **ダブルクリック（`WM_RBUTTONDBLCLK`）も押下として同じに扱う**（#1436）。クラスに
            // `CS_DBLCLKS` が付いている（ツリーのダブルクリック展開のため）ので、ジェスチャを続けて
            // 素早く描くと 2 回目の押下はこちらで届く。既定処理へ流すと追跡が始まらず、離した位置で
            // 右クリックメニューが開いてしまう。
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                let _ = SetFocus(Some(hwnd));
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // 右ボタンドラッグ（#590）: ドラッグ候補行で押されたら保留状態にして移動を待つ
                // （DragDetect は左ボタン専用のため自前で閾値検出する）。閾値未満のまま離されたら
                // 通常の右クリック（コンテキストメニュー）へ落とす（WM_RBUTTONUP で処理）。
                //
                // マウスジェスチャ（#1436）が有効なら、ドラッグ候補でない押下（と、`on_items =
                // "gesture"` のときは候補行の押下も）はジェスチャの追跡へ回す。1 画も成立せずに
                // 離されたら、ここで分かれなかった場合と同じ右クリックへ落とす（`gesture::finish`）。
                // 振り分けの規則は `gesture::route_press` の 1 か所。
                let grabbed = state_mut(hwnd).and_then(|s| dnd::drag_candidate_index(s, x, y));
                let mut start = POINT { x, y };
                let _ = ClientToScreen(hwnd, &mut start);
                let route = gesture::route_press_from_config(grabbed.is_some());
                if let Some(grabbed) = grabbed {
                    if route == gesture::Press::Gesture {
                        gesture::arm(hwnd, start, Some(grabbed));
                        return LRESULT(0);
                    }
                    if let Some(state) = state_mut(hwnd) {
                        state.dnd.rdrag = Some((start, grabbed));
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
                if route == gesture::Press::Gesture {
                    gesture::arm(hwnd, start, None);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_RBUTTONUP => {
                // マウスジェスチャ（#1436）の追跡中なら、それを終わらせる。1 画も成立していなければ
                // 通常の右クリック（下の右ドラッグ保留と同じく押下点でメニュー）。
                if let Some(release) = gesture::finish(hwnd) {
                    match release {
                        gesture::Release::Command(id) => gesture::run_command(hwnd, id),
                        gesture::Release::Unassigned => {}
                        gesture::Release::Click { start, grabbed } => {
                            open_context_menu_at_press(hwnd, start, grabbed);
                        }
                    }
                    return LRESULT(0);
                }
                // 右ボタンドラッグの保留が閾値未満のまま離された＝通常の右クリック。キャプチャを解放し、
                // 押下行を単独選択してコンテキストメニュー（WM_CONTEXTMENU）を手動発火する
                // （保留中はキャプチャで WM_RBUTTONUP を受けており、DefWindowProc では出ないため）。
                //
                // **`WM_CONTEXTMENU` へ載せるのは押下点（`start`）で、解放位置ではない**（#1742
                // レビュー P2）。選択するのは押下行（`grabbed`）なので、解放位置を載せると
                // 受け手が再ヒットテストしたときに**選択と別のノードを指す**——行境界の近くで
                // 押して閾値未満だけ動かして離すと、メニューの中身（ユーザーコマンドの対象・
                // ピン留め判定）は解放位置の行、`IDM_TAB_OPEN_IN_NEW_TAB` のような選択で動く
                // コマンドは押下行、と**同じメニューの中で対象が分裂する**。解放位置が余白なら
                // ツリーではメニューごと出なくなる。押下点と選択を同じ行に揃えておけば、
                // ヒットテストし直しても必ず同じノードに着く。
                let pending = state_mut(hwnd).and_then(|s| s.dnd.rdrag.take());
                if let Some((start, grabbed)) = pending {
                    let _ = ReleaseCapture();
                    open_context_menu_at_press(hwnd, start, Some(grabbed));
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDBLCLK => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // 列境界のダブルクリックは、その列のオートフィット（#1499）。**ソート判定より
                // 前**に置く——境界も列ヘッダー帯の内側なので、後ろに置くと下の
                // `header_click_to_pending_sort` が先に食い、境界を叩いたつもりが並べ替えになる
                // （#1499 以前の実挙動）。`WM_LBUTTONDOWN` 側でリサイズ開始をソートより先に
                // 見ているのと同じ順序を、ダブルクリックでも保つということ。
                if let Some(col) = state_mut(hwnd)
                    .and_then(|s| resize_target_at(s, x, y).and_then(|i| column_id_at(s, i)))
                    && autofit::autofit(hwnd, autofit::Target::One(col))
                {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COLUMN_RESIZED);
                    return LRESULT(0);
                }
                // 列ヘッダー上のダブルクリック（同一列の素早い再クリック）は活性化（ファイルを開く）
                // ではなくソートトグルとして扱う。これで高速/低速の再クリックが同じ挙動になる（#540 P2）。
                // Ctrl+ダブルクリック（素早い Ctrl+再クリック）も `WM_LBUTTONDOWN` と同じ副キー操作。
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                if header_click_to_pending_sort(hwnd, x, y, ctrl) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // グループ見出し行の再クリックも折りたたみ/展開として扱う（#880）。ここを
                // 落とすと、素早い 2 連打の 2 打目が `WM_LBUTTONDBLCLK` として届く。見出し行は
                // `hit_test` が `None`（見出しはアイテムではない）なので下の判定では「一覧の
                // 余白」に見え、設定が on なら見出しを連打しただけで親フォルダーへ飛ぶ（#1506。
                // #880 当時は `notify_activated` がヒットテストに関係なくフォーカス行を活性化
                // していたため、`..` が開くという別の形で同じ事故になっていた）。列ヘッダーの
                // ソート（直上）と同じく、高速/低速の再クリックを同じ挙動に揃える。
                if view_ops::toggle_group_header_at(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
                    return LRESULT(0);
                }
                // コンテンツペイン（List/Grid, #535）のダブルクリックは、行の上なら活性化、
                // 余白なら「上へ」（#1506）を親へ通知する。**修飾キー（Ctrl/Shift/Alt）が押されて
                // いて `[navigation.double_click]` に割り当てがあれば、活性化の代わりにそのコマンド
                // を実行する（#1737）**。1 打目の `WM_LBUTTONDOWN` で Ctrl は選択トグル・Shift は
                // 範囲選択がチェックまで書き換えているため、対象を揃え直す（規則は
                // `ItemListController::on_modifier_dblclick_command`）。Enter（VK_RETURN）経路・UIA Invoke はここを通らないので対象外。
                // 振り分けは `input::dblclick_action` が 1 か所で決め、ここは結果を運ぶだけ。
                //
                // 通知の送出は `ViewState` の借用を手放した後（親ハンドラーが再借用する）。
                // 判定を先に済ませておくのは、下の `handle_dblclick` が**ツリーでは**展開に
                // 伴って表示 index を動かすため——今は index を運ばないので結果は変わらないが、
                // 「判定はクリック時点の状態で行う」という順序をここで固定しておく。
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                let shift = wparam.0 & MK_SHIFT_BIT != 0;
                let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let mods = binding::Modifiers { ctrl, shift, alt };
                let action = state_mut(hwnd).and_then(|s| {
                    input::dblclick_action(
                        s.mode,
                        input::in_column_header(s, y),
                        s.layouter.hit_test(x, y),
                        mods,
                        binding::double_click_command,
                    )
                });
                if let Some(state) = state_mut(hwnd) {
                    input::handle_dblclick(hwnd, state, x, y);
                }
                notify_expand_if_pending(hwnd);
                notify_tree_expansion_changed_if_pending(hwnd);
                notify_tree_select_if_changed(hwnd);
                notify_viewport_changed(hwnd);
                match action {
                    Some(input::DblClickAction::Notify(code)) => {
                        notify_parent(hwnd, ctrl_id_of(hwnd), code);
                    }
                    Some(input::DblClickAction::Command { index, id }) => {
                        // 1 打目が書き換えた選択・チェックを控えへ戻してから、行を単独ハイライト
                        // する（`on_modifier_dblclick_command`）。選択変更の親通知
                        // （`ILVN_COMMAND_TARGET_CHANGED`）は `wnd_proc` 出口の
                        // `notify_command_target_if_changed` が差分を見て送る——投函した
                        // `WM_COMMAND` より先に届くので、コマンドは揃え直した対象で走る。
                        if let Some(state) = state_mut(hwnd) {
                            let epoch = state.selection.structure_epoch();
                            let before = state
                                .pre_modifier_click
                                .take()
                                .filter(|(_, e)| *e == epoch)
                                .map(|(snapshot, _)| snapshot);
                            let _ = ItemListController::on_modifier_dblclick_command(
                                &mut state.selection,
                                before.as_ref(),
                                index,
                            );
                        }
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                        gesture::run_command(hwnd, id);
                    }
                    None => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                // 内部 D&D（#587）中の Esc はドラッグを中断する。
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    let _ = ReleaseCapture();
                    dnd::cancel_drag(hwnd);
                    return LRESULT(0);
                }
                // ラバーバンド（#838）中の Esc も同様に中断し、開始時点の選択へ戻す。
                // `ReleaseCapture` が誘発する `WM_CAPTURECHANGED` 経由の再入は no-op。
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    let _ = ReleaseCapture();
                    rubber_band::cancel(hwnd);
                    return LRESULT(0);
                }
                // グループ見出し（#1292）のキー操作。見出しにフォーカスがある間は Enter / Space も
                // 見出しのトグルへ回すため、行の活性化（VK_RETURN）より前に判定する。扱わないキーは
                // ここで見出しフォーカスを外し、通常処理へ落ちる。
                if group_focus::handle_keydown(hwnd, vk) {
                    notify_viewport_changed(hwnd);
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
                // ←/→（#1482）。ビューは事実を送るだけで、親が設定とペインを見て使う。
                // 借用は判定だけで手放してから通知する（親ハンドラーが再借用するため）。
                let side_arrow = state_mut(hwnd).and_then(|state| {
                    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    input::side_arrow_notification(
                        vk,
                        state.mode,
                        state.layouter.group_layout().is_some(),
                        shift,
                        ctrl,
                    )
                });
                if let Some(code) = side_arrow {
                    notify_parent(hwnd, ctrl_id_of(hwnd), code);
                    return LRESULT(0);
                }
                if let Some(state) = state_mut(hwnd) {
                    input::handle_keydown(hwnd, state, vk);
                }
                notify_after_key_nav(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // `ViewState` がまだ生きているうちに UIA へ渡した木を切り離す（#1223）。
                // `GWLP_USERDATA` を 0 にした後だとプロバイダーからランタイム ID を引けず空振りする。
                uia::on_destroy(hwnd);
                let _ = KillTimer(Some(hwnd), SCROLL_END_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
                let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
                let _ = KillTimer(Some(hwnd), INFOTIP_AUTOPOP_TIMER_ID);
                let _ = KillTimer(Some(hwnd), HOVER_FADE_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOFIT_TIMER_ID);
                // 外部ドロップ（#588）の IDropTarget 登録を解除する（new_with_mode と対称）。
                let _ = windows::Win32::System::Ole::RevokeDragDrop(hwnd);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let mut state = Box::from_raw(ptr);
                    let _ = DeleteObject(state.font.into());
                    // 編集中に破棄された場合の EDIT 背景ブラシ（#899）。子ウィンドウ自体は
                    // 親の破棄で消えるが、GDI ブラシは明示解放しないとリークする。
                    if let Some(brush) = inline_edit::take_brush(&mut state) {
                        let _ = DeleteObject(brush.into());
                    }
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
    let prev_offset = state.layouter.scroll_offset();
    state.layouter.set_scroll_offset(new_pos);
    sync_scroll_pos_scrolled(hwnd, state, prev_offset);
}

/// 即時フィルター中（#642）にフォーカスが入った際、可視のフォーカス行が無ければ起点を作る。
///
/// フィルター前のフォーカス行が隠れると `current` が `None` になり、リストへフォーカスを移しても
/// 強調表示・矢印移動の起点が無くなる。可視の既存選択があればそこへフォーカスを寄せ、無ければ
/// 先頭の可視行（`..` は避ける）を単独選択してフォーカスする。フィルター無効時・既にフォーカス行が
/// あるとき・空一覧では何もしない（通常操作には干渉しない）。
///
/// ツリーの絞り込み（#1447）にも同じく効く（`TreeItemModel::is_filtered`）。選択は通知なしで
/// 置くので、ツリーでも移動は起きない。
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

/// 構造変更（子追加・展開・折り畳み・取り外し）後に、変更前の選択ノードを新しい表示 index へ
/// 追従させる。ツリーは index で選択を保持するため、子の挿入で index がズレると別ノードを
/// 選択してしまうのを防ぐ（ネイティブ TreeView の HTREEITEM 安定選択の代替）。
///
/// **不可視になった場合は据え置かない**（PR #1825 レビュー P2）。据え置くと、その index へ
/// 繰り上がってきた**別のノード**が選択された状態になる——範囲外なら `set_count` が落とすので、
/// 畳んだ結果ちょうど収まるときだけ静かに別ノードへ移り、`Shift+F10` や矢印の対象もそちらへ
/// 変わる。着地の決め方は [`TreeItemModel::selection_landing`] が持つ（最寄りの可視祖先）。
///
/// 折りたたみの経路はここへ全部集まる——▼ の glyph クリック（`on_tree_toggle` の
/// `select == false`）・`collapse_node`・`collapse_all_nodes`（#1752）・`reset_node_children`。
/// ここで直さないと、同じ規則を経路の数だけ書くことになる。
///
/// **着地したノードを `TreeUiState::last_selected_node` にも同期する**（PR #1825 再レビュー）。
/// ここはプログラム的な着地なので、[`ItemListView::select_node`] と同じく通知の基準を進めて
/// おく必要がある。置き去りにすると、glyph クリックの直後に同じ `WM_LBUTTONDOWN` の末尾で
/// 走る [`notify_tree_select_if_changed`] が、着地した祖先と古い記録の差を**ユーザーの選択
/// 変更**と読んで `ILVN_TREE_SELECTION_CHANGED` を送り、「選択（ナビ）を変えない」はずの
/// glyph クリックでアクティブペインがその祖先へ移動する（実機で確認）。
fn restore_selection_to_node(state: &mut ViewState, node: Option<usize>) {
    let Some(node) = node else {
        return;
    };
    let landing = state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.selection_landing(node));
    match landing {
        Some(landing) => {
            state.selection.select_single(landing.index);
            state.tree.last_selected_node = Some(landing.node);
        }
        // 可視の祖先が 1 つも無い（ルートごと消えた等）。古い index を残すくらいなら捨てる。
        None => {
            state.selection.clear_selection();
            state.tree.last_selected_node = None;
        }
    }
}

/// 項目 `index` の領域だけを `InvalidateRect` して部分再描画する（不可視なら Win32 がクリップ）。
/// アイコン解決反映（List の index キー / Tree の node キー）と hover のフェード（#682）で共用する。
///
/// 幾何は `renderer` の口（[`renderer::item_rect`] → [`renderer::item_extent_rect`]）から採る。
/// **塗る幅・判定する幅・無効化する幅を同じ式に揃えるため**で、ここだけ独自に持つと、帯の側の
/// 見た目が 1 行単位で変わったときに列より右が静かに更新されなくなる（#1933）。
fn invalidate_item(hwnd: HWND, state: &ViewState, index: usize) {
    let Some(invalid) = item_invalid_rect(
        state.mode,
        &state.layouter,
        state.metrics.header_height,
        index,
        state.alternating_fill,
        state.client_width,
    ) else {
        return;
    };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), Some(&invalid), false);
    }
}

/// 選択・フォーカスの変更（#1695）を無効化へ落とす。**表示が変わった項目の矩形だけ**を
/// `InvalidateRect` し、全面へ倒れているときだけクライアント全体を無効化する。
///
/// 項目の矩形へ余裕（`renderer::overlay_bleed`）は足さない。矩形の外へはみ出して描かれるのは
/// 隅バッジ（#887）だけで、**それは描く側の門番 `item_touches` が項目に余裕を足して判定する**
/// ため、隣の項目のバッジはこの矩形に掛かった時点で描き直される。両側で足すと、グリッドでは
/// 1 セルの無効化が周囲 8 セルを巻き込むぶんだけ無駄になる。選択の面・選択枠・フォーカス枠は
/// いずれも行/セル矩形の内側に収まる（`renderer::draw_rows` の `bg`）。
fn invalidate_changes(hwnd: HWND, state: &ViewState, changes: &ItemChanges) {
    match changes {
        ItemChanges::None => {}
        ItemChanges::Items(items) => {
            for &index in items {
                invalidate_item(hwnd, state, index);
            }
        }
        ItemChanges::Full => unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        },
    }
}

/// [`invalidate_item`] が渡す矩形。空（面積 0）になるなら `None`。
///
/// `InvalidateRect` から切り離してあるのは、**空矩形が黙って無視される**ため。幾何を間違えても
/// 症状は「再描画されない」だけで、エラーにもパニックにもならない。ここを純関数にしておけば
/// モードごとの矩形をテストで固定できる。
///
/// **幾何そのものは持たない。** 行かセルかは [`renderer::item_rect`]、幅は
/// [`renderer::item_extent_rect`] が決め、ここが足すのは**列ヘッダー下へのクランプと
/// `Rect` → `RECT` 変換だけ**。塗り（`renderer::draw_rows`）・門番（`renderer::item_touches`）と
/// 同じ式を通るので、交互行色（#1430）の帯のように列より右へ広がるものを敷いても、無効化だけが
/// 列の合計幅で止まることがない（#1933）。
///
/// クランプはモードで分けない。グリッドは列ヘッダーを出さない（`build_grid_metrics` の
/// `header_height` は常に 0）ので `max` は素通りし、仮に出すようになればクランプが要る側になる。
///
/// 受け取るのは**ビューの塗り色 `alternating_fill`**（設定オフとハイコントラストで `None`）で、
/// 帯を敷くモードかどうかの解決は中で [`renderer::view_stripe_color`] に任せる。呼び出し側が
/// 解決した色を受ける形にすると、`view_stripe_color` を通し忘れた呼び出し元が 1 つ増えただけで
/// **グリッドのセルがクライアント幅へ広がる**（1 セルの無効化がそのセル行全部を巻き込む）。
/// `renderer::item_touches` も自分の中で解決しており、判断の置き場所を揃えてある。
fn item_invalid_rect(
    mode: ViewMode,
    layouter: &Layouter,
    header_height: i32,
    index: usize,
    alternating_fill: Option<COLORREF>,
    client_width: i32,
) -> Option<RECT> {
    let rect = renderer::item_extent_rect(
        renderer::view_stripe_color(mode, alternating_fill),
        renderer::item_rect(mode, layouter, index)?,
        client_width,
    );
    // 列ヘッダーの下から始める（ヘッダーの下へ潜り込んだ行は隠れている）。
    let invalid = RECT {
        left: rect.x,
        top: rect.y.max(header_height),
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    };
    (invalid.bottom > invalid.top && invalid.right > invalid.left).then_some(invalid)
}

/// hover のフェードに関わっている項目（入場中・退場中）をまとめて部分再描画する（#682）。
fn invalidate_fading(hwnd: HWND, state: &ViewState, keys: [Option<usize>; 2]) {
    for index in keys.into_iter().flatten() {
        invalidate_item(hwnd, state, index);
    }
}

/// hover 対象を `hot` へ移し、フェードを開始（または即時反映）する（#682）。
///
/// 変化が無ければ何もしない。変化したら入場・退場の両方を部分再描画し、フェードするなら
/// コマ送りタイマーを張る。アニメーション無効・ハイコントラストでは 1 コマも回さず終端へ落とす。
fn set_hover_target(hwnd: HWND, state: &mut ViewState, hot: Option<usize>) {
    let before = state.hover.fade.keys();
    if !state.hover.fade.set_target(hot) {
        return;
    }
    if motion::fade_enabled(state.palette.high_contrast) {
        arm_hover_fade(hwnd, state);
    } else {
        state.hover.fade.snap();
        stop_hover_fade(hwnd, state);
    }
    invalidate_fading(hwnd, state, before);
    invalidate_fading(hwnd, state, state.hover.fade.keys());
}

/// フェードのコマ送りタイマーを張る（既に進行中なら何もしない）。
fn arm_hover_fade(hwnd: HWND, state: &mut ViewState) {
    if !state.hover.fade.is_animating() {
        stop_hover_fade(hwnd, state);
        return;
    }
    if state.hover.clock.is_running() {
        return;
    }
    state.hover.clock.start();
    unsafe {
        SetTimer(Some(hwnd), HOVER_FADE_TIMER_ID, motion::TICK_MS, None);
    }
}

/// フェードのコマ送りタイマーを落とす。収束したら必ず通り、CPU を焼き続けないようにする。
fn stop_hover_fade(hwnd: HWND, state: &mut ViewState) {
    if state.hover.clock.is_running() {
        state.hover.clock.stop();
        unsafe {
            let _ = KillTimer(Some(hwnd), HOVER_FADE_TIMER_ID);
        }
    }
}

/// フェードを 1 コマ進める（`WM_TIMER`）。収束したらタイマーを止める。
fn on_hover_fade_tick(hwnd: HWND) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let dt = state.hover.clock.elapsed_ms();
    let keys = state.hover.fade.keys();
    let animating = state.hover.fade.tick(dt);
    invalidate_fading(hwnd, state, keys);
    if !animating {
        stop_hover_fade(hwnd, state);
    }
}

/// カーソルがビューを離れたら `WM_MOUSELEAVE` を受け取れるよう `TrackMouseEvent` を購読する
/// （未購読時のみ）。hover を確実に消すための前提（#731）。
fn ensure_mouse_leave_tracked(hwnd: HWND, state: &mut ViewState) {
    if state.hover.mouse_tracking {
        return;
    }
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
        state.hover.mouse_tracking = true;
    }
}

/// hover 行を `hot` へ更新し、変化した行（旧・新）だけ部分再描画する（#731）。同一なら何もしない。
///
/// 行が変わったらインフォチップ（#896）を畳み、新しい行の上なら表示待ちタイマーを張り直す。
/// 同一行内でマウスが動いただけでは張り直さない（滞留判定が永久にリセットされないように）。
fn apply_hot(hwnd: HWND, state: &mut ViewState, hot: Option<usize>) {
    if hot == state.hover.fade.target() {
        return;
    }
    cancel_info_tip(hwnd, state);
    if hot.is_some() && matches!(state.mode, ViewMode::List | ViewMode::Grid) {
        unsafe {
            SetTimer(Some(hwnd), INFOTIP_TIMER_ID, INFOTIP_DELAY_MS, None);
        }
    }
    set_hover_target(hwnd, state, hot);
}

/// 右ボタンの押下を保留した（右ドラッグ #590 / マウスジェスチャ #1436）まま動かさずに離されたとき、
/// 通常の右クリックとしてコンテキストメニューを出す。キャプチャは呼び出し側が放しておく。
///
/// `grabbed`（押下行）があれば単独選択する。載せる座標は押下点 `start`（スクリーン座標。
/// 理由は `WM_RBUTTONUP` の #1742 の注記）。保留中はキャプチャで `WM_RBUTTONUP` を受けており
/// `DefWindowProc` では出ないので、`WM_CONTEXTMENU` を自分へ送る（既定処理で親へ上がる）。
fn open_context_menu_at_press(hwnd: HWND, start: POINT, grabbed: Option<usize>) {
    if let Some(grabbed) = grabbed {
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.selection.select_single(grabbed);
            let _ =
                unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
        }
        notify_tree_select_if_changed(hwnd);
    }
    unsafe {
        SendMessageW(
            hwnd,
            WM_CONTEXTMENU,
            Some(WPARAM(hwnd.0 as usize)),
            Some(LPARAM(dnd::pack_point(start.x, start.y))),
        );
    }
}

/// サムネイル（#1435）の到着を待っているインフォチップ。届いたときに同じ内容で出し直すために控える。
struct ShownTip {
    /// チップの項目の安定 ID。
    source_id: usize,
    content: InfoTipContent,
    /// 出したときのアンカー（スクリーン座標）。出し直しでチップが動かないよう同じ点を使う。
    anchor: POINT,
}

/// インフォチップ（#896）を畳み、表示待ち・自動消灯タイマーも止める。
fn cancel_info_tip(hwnd: HWND, state: &mut ViewState) {
    unsafe {
        let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
        let _ = KillTimer(Some(hwnd), INFOTIP_AUTOPOP_TIMER_ID);
    }
    state.info_tip.hide();
    state.tip_shown = None;
}

/// 表示待ちタイマーの発火。カーソル直下の行を測り直してインフォチップを出す（#896）。
///
/// タイマーを張ってから発火までの間にカーソルがビュー外へ出た／別の行へ移ったケースがあるため、
/// hover 行を信じずここで取り直して突き合わせる。
fn show_info_tip(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
    }
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    // マウスジェスチャ（#1436）の追跡中は軌跡チップが同じ窓を使っている。追跡中に一覧が
    // 更新されると hover の張り直しで表示待ちが起きうるので、ここで出さない。
    if state.gesture.is_some() {
        return;
    }
    let Some(index) = cursor_hot_index(hwnd, state) else {
        return;
    };
    if Some(index) != state.hover.fade.target() {
        return;
    }
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return;
    };
    let Some(content) = info_tip::build_content(&roles) else {
        return;
    };
    let mut anchor = POINT::default();
    if unsafe { GetCursorPos(&mut anchor) }.is_err() {
        return;
    }
    // 画像・動画ならサムネイルを添える（#1435）。手元にあれば最初から絵付きで、無ければ
    // テキストだけで出して親へ生成を頼む（届いたら `apply_tip_thumbnail` が出し直す）。
    let source_id = state.model.as_deref().and_then(|m| m.stable_id(index));
    let (image, request) = match source_id {
        Some(sid) => info_tip::plan_tip_image(
            info_tip::wants_thumbnail(&roles.name, roles.is_dir),
            state.tip_thumbs.get(sid),
        ),
        None => (None, false),
    };
    // ポップアップのオーナーはトップレベルウィンドウでなければならない（このビューは子窓）。
    let owner = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let (palette, dpi) = (state.tip_palette, state.dpi);
    state
        .info_tip
        .show(owner, &content, image, palette, dpi, anchor);
    unsafe {
        SetTimer(
            Some(hwnd),
            INFOTIP_AUTOPOP_TIMER_ID,
            INFOTIP_AUTOPOP_MS,
            None,
        );
    }
    let Some(sid) = source_id.filter(|_| request) else {
        return;
    };
    state.tip_shown = Some(ShownTip {
        source_id: sid,
        content,
        anchor,
    });
    state.pending_tip_thumb = Some((index, sid));
    state.tip_requested.ask(sid);
    // 親は同期で `take_pending_tip_thumbnail` を呼ぶ（`state` の借用はここまでで終わっている）。
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TIP_THUMBNAIL_WANTED);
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
    sync_scroll_pos_inner(hwnd, state, None, &ItemChanges::Full);
}

/// スクロールだけが変わった経路（ホイール／スクロールバー／端ホバーの自動スクロール）用（#1661）。
///
/// 既存画素を移動量ぶんずらし、露出した帯だけを無効化する。他に映すものがある経路は
/// [`sync_scroll_pos_changed`] を使う。
fn sync_scroll_pos_scrolled(hwnd: HWND, state: &mut ViewState, prev_offset: i32) {
    sync_scroll_pos_inner(hwnd, state, Some(prev_offset), &ItemChanges::None);
}

/// 選択・フォーカスの変更でスクロールも動いたコマ（#1695）。
///
/// 画素ずらし（#1661）に**変わった項目の無効化**を重ねる。#1661 はこの経路を全面のまま
/// 残していた——`apply_outcome` が変更の再描画を [`sync_scroll_pos`] の全面無効化へ委ねており、
/// 画素ずらしだけに替えると露出した帯の外にある変更（＝移動元の行のハイライト解除）が
/// 映らなくなるためで、`changes` が来るようになった今はその 2 つを重ねればよい。
fn sync_scroll_pos_changed(
    hwnd: HWND,
    state: &mut ViewState,
    prev_offset: i32,
    changes: &ItemChanges,
) {
    sync_scroll_pos_inner(hwnd, state, Some(prev_offset), changes);
}

/// [`sync_scroll_pos`] 系 3 経路の本体。`prev_offset` があれば画素ずらしを試し、ずらせたら
/// `changes` のぶんだけを、ずらせないなら全面を無効化する。
fn sync_scroll_pos_inner(
    hwnd: HWND,
    state: &mut ViewState,
    prev_offset: Option<i32>,
    changes: &ItemChanges,
) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        nPos: state.layouter.scroll_offset(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
    // **画素をずらすのは hover の追従より前**（#1661）。`apply_hot` は変化した項目だけを無効化
    // するが、その矩形は既にスクロール後の座標で採られている。後から `ScrollWindowEx` を呼ぶと
    // 更新領域まで**もう一度**ずらされ、hover の描き直しが 1 スクロールぶん外れた位置に出る。
    //
    // どのみち全面を描き直すコマではずらさない（ずらした画素をそのまま捨てるため）。これは
    // **速さのためだけの分岐**で、判定を誤っても下の全面無効化へ倒れる——「ずらしてよいか」の
    // 門番は `renderer::scroll_shift` 1 か所のままである（#1661）。
    let shifted = !matches!(changes, ItemChanges::Full)
        && prev_offset.is_some_and(|prev| renderer::scroll_pixels(hwnd, state, prev));
    if shifted {
        invalidate_changes(hwnd, state, changes);
    } else {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
    let hot = cursor_hot_index(hwnd, state);
    if hot.is_some() {
        ensure_mouse_leave_tracked(hwnd, state);
    }
    apply_hot(hwnd, state, hot);
}

// ============================================================
// 親への可視範囲通知（ロール解決の pause/resume/update_viewport 起動点）
// ============================================================
//
// いずれの関数も親への `SendMessage` の前に `ViewState` の借用を必ず手放す。親ハンドラーが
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

/// 現在の列定義における `index` 番目の列の安定 ID（#1499）。範囲外は `None`。
///
/// ヒットテストが返す**並び順 index を持ち回らない**ための変換点。index はメニューを開いている
/// 間や通知を跨いだ先で可視カラムが変われば別の列を指す（#1440）。
fn column_id_at(state: &ViewState, index: usize) -> Option<ColumnId> {
    state.metrics.columns.get(index).map(|spec| spec.column)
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
///
/// **ここの下限は列共通の [`COL_MIN_WIDTH`] で、実効の下限（[`col_min_width`]）とは別物**。
/// 保存値が壊れないための床であって、名前列の下限をここで再現はしない——名前列の固定分は
/// DPI 非スケールの `CELL_PADDING` を含むので論理 px へ戻すと 1px 落ちることがあり、それは
/// 復元時に `apply_width_overrides` が device px で拾い直す（#1911）。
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
        state.columns.resize = Some(ColResize {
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
    let Some(resize) = state.columns.resize else {
        return;
    };
    let Some(column) = column_id_at(state, resize.col_index) else {
        return; // 対象列が消えた（列構成の入れ替え）。
    };
    let min_w = col_min_width(column, state.dpi);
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
        let Some(resize) = state.columns.resize.take() else {
            return false;
        };
        if let Some(spec) = state.metrics.columns.get(resize.col_index) {
            let logical = logical_width(spec.width, state.dpi);
            state.columns.widths.insert(spec.column, logical);
            // 場所列（#653）は検索専用で幅を永続化しない。それ以外の列だけ、その 1 列だけを
            // pending に載せる（部分 upsert で未変更列のフォールバックを維持）。
            if spec.column != columns::LOCATION {
                let column = spec.column;
                stage_pending_widths(
                    state,
                    std::collections::BTreeMap::from([(column.as_str().to_string(), logical)]),
                );
            }
        }
    }
    unsafe {
        let _ = ReleaseCapture();
    }
    // 手を離した。ドラッグ中に見送っていた合わせ直し（#1829）をここで張り直す。次の描画を
    // 待たないのは、`WM_LBUTTONUP` の後に無効化が続くとは限らないため（カーソルが動かなければ
    // hover の再描画も来ない）。設定が off なら `arm_if_dirty` が何もしない。
    if let Some(state) = unsafe { state_mut(hwnd) } {
        autofit::arm_if_dirty(hwnd, state);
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
    if state.columns.resize.is_some() {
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

/// 利用者から見た現在のソート（[`ItemListView::current_sort`] の本体）。
///
/// 基準は「最後にユーザーが要求したソート」。背景ソート（#540 経路B）は完了までモデルの sort
/// 状態を更新しないため、モデルだけを見ると未完了の async 要求中に再クリックしても方向が
/// 切り替わらない（P2）。`requested` を優先し、無ければモデルの現在値を使う。
fn current_sort_of(state: &ViewState) -> SortSpec {
    state.sort.requested.unwrap_or_else(|| {
        state
            .model
            .as_deref()
            .map(|m| m.sort_spec())
            .unwrap_or_default()
    })
}

/// 親ウィンドウへ `WM_NOTIFY` でカスタム通知コードを送る。`ViewState` は触らない。
/// クライアント座標 `(x, y)` が列ヘッダー上なら、クリック列からソート要求を計算して
/// `state.sort.pending` に立て `true` を返す（#540 Phase 2）。同一列（主キー）の再クリックは昇順/降順を
/// トグルし（副キーは保つ）、別列は単一の昇順から始める。List モード（ヘッダー有り）以外・ヘッダー外なら `false`。
fn header_click_to_pending_sort(hwnd: HWND, x: i32, y: i32, ctrl: bool) -> bool {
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
    // ソート非対応の列（場所列 #653・状態列 #1105）はヘッダークリックを無視する。
    let Some(role) = columns::sort_role(spec.column) else {
        return false;
    };
    // Ctrl+クリック: 副キーの追加 / 昇降の巡回 / 解除（主キー列なら主の向き反転）。
    // 通常クリック: 主キー列なら向きだけ反転（副キーは保つ）、他の列ならその列の単一昇順（副キー消去）。
    let cur = current_sort_of(state);
    let (cur_role, cur_desc) = cur.primary();
    let spec = if ctrl {
        cur.toggled_secondary(role)
    } else if role == cur_role {
        cur.with_primary_descending(!cur_desc)
    } else {
        SortSpec::single(role, false)
    };
    state.sort.pending = Some(spec);
    // 次回のトグル基準として要求済みソートを記録する（async 完了前でも正しくトグルさせる）。
    state.sort.requested = Some(spec);
    true
}

/// その項目を copy/move の**転送元にできない**か（#656）。
///
/// - 実体（バイトストリーム）を持たない合成コンテナ（クラウドセクションのサービスルート・
///   SharePoint サイトノード・OneDrive プレースホルダー）
/// - ドライブルート（`C:\` 等。Explorer 同様コピー/移動不可）
///
/// `WM_LBUTTONDOWN` のドラッグ開始判定と、ピン行を OLE ドラッグに載せない判定（#1899）が
/// 共有する。**この 2 つは同じ条件でなければならない**——ずれると「掴めるのに `CF_HDROP` に
/// 載り、別ボリュームへ落とすとドライブ丸ごとコピーになる」行が生まれる。
fn undraggable_source(path: &std::path::Path) -> bool {
    crate::presentation::utils::is_synthetic_container_path(&path.to_string_lossy())
        || (path.is_absolute() && path.parent().is_none())
}

/// ドラッグ開始をここで打ち切るか（#656 / #1899）。
///
/// 転送元にできない項目は掴ませない。ただし**ピン留めセクションの行は例外**——あちらで掴むのは
/// 登録レコードであって参照先の実体ではないので、`C:\` やクラウドサービスのルートをピン留めして
/// いると「ピンにはできるのに並べ替えだけできない」行が残る。
fn blocks_drag_start(path: &std::path::Path, pinned_row: bool) -> bool {
    !pinned_row && undraggable_source(path)
}

/// そのドラッグを OLE（`CF_HDROP` / 仮想 `IDataObject`）に載せず、手動内部 D&D へ直行させるか
/// （#1899）。
///
/// [`blocks_drag_start`] で例外にしたピン行がこれに当たる。載せてしまうと、ドライブルートの
/// ピンが「`C:\` のドラッグ」として外へ出ていき、別ボリュームへ落とせばドライブ丸ごとの
/// コピーになる。手動内部 D&D なら、宛先の解決が並べ替えか既存の門番（ルートは #1164 /
/// 合成コンテナはソースが組めない）のどちらかに閉じる。
fn record_only_drag(path: &std::path::Path, pinned_row: bool) -> bool {
    pinned_row && undraggable_source(path)
}

fn notify_parent(hwnd: HWND, ctrl_id: i32, code: u32) -> LRESULT {
    let parent = match unsafe { GetParent(hwnd) } {
        Ok(p) => p,
        Err(_) => return LRESULT(0),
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
        )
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

/// フォーカス行の活性化（List / Grid のダブルクリック、または全モードの Enter）を親へ通知する。
fn notify_activated(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_ITEM_ACTIVATED);
}

/// Backspace 押下を親へ通知する。
fn notify_backspace(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_BACKSPACE);
}

/// ツリーモードで選択ノードがユーザー操作により変わったとき、親へ `ILVN_TREE_SELECTION_CHANGED`
/// を送る。`last_selected_node` との差分検出で重複通知を避ける。`ViewState` の借用を必ず手放して
/// から `notify_parent` する（親ハンドラーが `selected_node` 等で再借用するため）。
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
        if current_node.is_some() && current_node != state.tree.last_selected_node {
            state.tree.last_selected_node = current_node;
            true
        } else {
            false
        }
    };
    if changed {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_SELECTION_CHANGED);
    }
}

/// キーによる行移動の後処理（`WM_KEYDOWN` / `ILVM_NAV_EDGE` 共通）。`ViewState` の借用を
/// 手放した後で呼ぶこと（各 `notify_*` が再借用するため）。
fn notify_after_key_nav(hwnd: HWND) {
    // ツリー展開要求（遅延 populate）を親へ通知する。
    notify_expand_if_pending(hwnd);
    // 展開/折りたたみ状態が変わったらツリー監視の再追従を親へ通知する (#537)。
    notify_tree_expansion_changed_if_pending(hwnd);
    // 矢印キーでの選択ノード移動を親へ通知（ナビゲーション駆動）。
    notify_tree_select_if_changed(hwnd);
    // 矢印・PageUp/Down 等でスクロールし可視範囲が変わり得るため通知。
    notify_viewport_changed(hwnd);
}

/// `pending_expand` が立っていれば親へ `ILVN_EXPAND_NEEDED` を送る。`ViewState` の借用を
/// 必ず手放してから呼ぶこと（親ハンドラーが `take_pending_expand` / `set_children` で再借用するため）。
fn notify_expand_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.tree.pending_expand.is_none() {
            return;
        }
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_EXPAND_NEEDED);
}

/// `pending_expansion_changed` が立っていれば親へ `ILVN_TREE_EXPANSION_CHANGED` を送る (#537)。
/// `ViewState` の借用を必ず手放してから呼ぶこと（親ハンドラーが reconcile で再借用するため）。
fn notify_tree_expansion_changed_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.tree.pending_expansion_changed {
            return;
        }
        state.tree.pending_expansion_changed = false;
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
impl ItemListView {
    /// 交互行色（#1430）でこのビューが敷く帯の色。`None` は敷かない。
    ///
    /// **配る口を持たない設計の検査点。** 値は `Theme` が運び、`new` と `apply_theme` の
    /// 2 か所で取り込む。そのどちらが欠けても実機では静かに壊れる（新しいタブだけ帯が
    /// 出ない／設定を変えても再起動まで変わらない）ので、読み出しだけ試験用に開ける。
    fn alternating_fill_for_test(&self) -> Option<COLORREF> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.alternating_fill)
    }

    /// 常時オートフィット（#1829）の合わせ直しの印が立っているか。
    ///
    /// **印を立てる 3 か所を個別に守るための検査点。** 内容の変化は
    /// `always_autofit_widens_the_name_column_and_never_persists_it` が入口から幅で見られるが、
    /// ヘッダーラベルの作り直し（ロケール切替）と非同期セルの着地（#1105）は、幅が動くとは
    /// 限らない（同じラベル・短い状態文字列）ので外から見えない。印の有無なら、公開 API を
    /// 叩いた結果として観測できる。
    fn autofit_dirty_for_test(&self) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.columns.autofit_dirty)
    }

    /// 印を落とす（試験用）。「この操作で初めて立った」ことを言うための下ごしらえ。
    fn clear_autofit_dirty_for_test(&self) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.columns.autofit_dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2238: 支援技術の選択要求を断るのは、複数選択できないモード（ツリー）だけ。
    ///
    /// MSAA / UIA の入口はモードを自分で見ず [`ViewMode::accepts_accessible_select`] を呼ぶ。
    /// ここでモードの分岐が崩れると（一覧でも断る／ツリーでも素通す）、両方の入口がそろって
    /// 公開した契約（`MULTISELECTABLE` / `CanSelectMultiple`）から外れる。
    #[test]
    fn accessible_select_is_refused_only_where_selection_is_single() {
        let mut sel = SelectionManager::new();
        sel.set_count(10);
        sel.select_single(2);
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert!(mode.selects_multiple(), "{mode:?}");
            for req in [
                AccessibleSelect::Add,
                AccessibleSelect::Extend,
                AccessibleSelect::ExtendAdd,
            ] {
                assert!(
                    mode.accepts_accessible_select(&sel, 5, req),
                    "{mode:?} {req:?}"
                );
            }
        }
        assert!(!ViewMode::Tree.selects_multiple());
        for req in [
            AccessibleSelect::Add,
            AccessibleSelect::Extend,
            AccessibleSelect::ExtendAdd,
        ] {
            assert!(
                !ViewMode::Tree.accepts_accessible_select(&sel, 5, req),
                "{req:?}"
            );
        }
        assert!(ViewMode::Tree.accepts_accessible_select(&sel, 5, AccessibleSelect::Take));
    }

    /// #2294: スクロールマーカーの色トークンが `Palette` へ写っていること。
    #[test]
    fn palette_carries_search_marker_fill_from_tokens() {
        let tokens = ColorTokens::default();
        let palette = Palette::from_tokens(&tokens);
        assert_eq!(palette.search_marker_fill, tokens.search_marker_fill);
    }

    /// #1430: 帯の色を `Theme` から取り込む 2 経路（生成・テーマ再適用）が両方とも生きている。
    ///
    /// この機能は #1429 の `set_inactive_dim` のような「配る口」を持たず、`ItemListView::new` と
    /// `apply_theme` が**どちらも `&Theme` から取る**ことだけで全経路を覆う設計にしてある。
    /// 裏返すと、片方の代入が消えてもコンパイルは通り、他のテストも緑のままになる:
    ///
    /// - `new` 側が消える → **新しく作ったタブだけ帯が出ない**（#1429 が
    ///   `PaneManager::apply_inactive_dim` の doc で認めている穴と同じ形）
    /// - `apply_theme` 側が消える → **設定で切り替えても再起動するまで変わらない**
    ///
    /// どちらも「設計の主張」そのものなので、ここで両方を潰しておく。
    #[test]
    fn the_stripe_color_is_taken_from_the_theme_at_creation_and_on_reapply() {
        use crate::domain::config::ThemeConfig;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let theme_with = |on: bool| {
            Theme::new(&Some(ThemeConfig {
                alternating_rows: on,
                // 実機のテーマ解決（`ThemeMode::System`）に依存しないよう色を固定する。
                // ハイコントラストの開発機では `alternating_row_fill` が `None` を返すので、
                // その場合はこのテスト自体を飛ばす（下の early return）。
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#123456".into()),
                ..Default::default()
            }))
        };

        let on = theme_with(true);
        let Some(expected) = on.alternating_row_fill() else {
            // ハイコントラスト表示中の開発機。敷かないのが正しい挙動で、それは
            // `high_contrast_never_stripes_even_when_a_color_is_pinned` が別に固定している。
            return;
        };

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

        let view = ItemListView::new(host, 1, &on).expect("一覧ビューを作れない");
        assert_eq!(
            view.alternating_fill_for_test(),
            Some(expected),
            "生成時に `Theme` から取り込んでいない（新しいタブだけ帯が出ない）"
        );

        view.apply_theme(&theme_with(false));
        assert_eq!(
            view.alternating_fill_for_test(),
            None,
            "テーマ再適用でオフを取り込んでいない（設定で切っても消えない）"
        );

        view.apply_theme(&on);
        assert_eq!(
            view.alternating_fill_for_test(),
            Some(expected),
            "テーマ再適用でオンを取り込んでいない（設定で入れても再起動まで出ない）"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// `WM_SIZE` はクライアント全面を無効化する（#1967）。
    ///
    /// **`Layouter` 側のテストではこれを守れない。** `set_viewport_height` が
    /// `clamp_scroll` でスクロール位置を動かすことは「なぜ無効化が要るか」の前提でしか
    /// なく、`WM_SIZE` の腕から `InvalidateRect` を落としても緑のまま通る。守るには
    /// 実ウィンドウへメッセージを送って更新領域を読むしかないので、
    /// `the_stripe_color_is_taken_from_the_theme_at_creation_and_on_reapply` と同じ形で
    /// `WS_POPUP` のホストを立てる。
    ///
    /// 落ちたときの症状は #1967 そのもの——クラススタイルは `CS_DBLCLKS` のみ、親の
    /// 配置は `DeferWindowPos` で露出した帯しか無効化しないので、拡大前のクライアント
    /// 矩形ぶんの画素が「丸められる前のスクロール位置・狭かった頃の名前列」のまま残る。
    #[test]
    fn resizing_invalidates_the_whole_client_area() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WS_CLIPCHILDREN,
            WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // **可視でなければ測れない。** 非表示のウィンドウは更新領域を溜めないので
                // （`InvalidateRect` を直に呼んでも `GetUpdateRect` は空を返す、実測）、
                // `WS_VISIBLE` を付けたうえで全モニターの外へ置く。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                // ビューは 800x600 で作られる。ホストを小さくすると更新領域が親の
                // 可視領域で切られ、「全面が汚れたか」を測れなくなる。
                1000,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        // 生成時の無効化を捨てて更新領域を空にする。ここが空でないと、`WM_SIZE` が
        // 何もしなくても「汚れている」と読めてしまう。
        unsafe {
            let _ = ValidateRect(Some(view.handle), None);
        }
        let mut before = RECT::default();
        let dirty_before =
            unsafe { GetUpdateRect(view.handle, Some(&mut before), false) }.as_bool();
        // 幅・高さは lparam から読まれる（実際の窓は広げない）。無効化されるのは
        // `InvalidateRect(.., None, ..)` なのでクライアント全面。
        let lparam = LPARAM(((300i32 << 16) | 500i32) as isize);
        unsafe {
            SendMessageW(view.handle, WM_SIZE, Some(WPARAM(0)), Some(lparam));
        }

        let mut update = RECT::default();
        let dirty = unsafe { GetUpdateRect(view.handle, Some(&mut update), false) }.as_bool();
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(view.handle, &mut client);
            let _ = DestroyWindow(host);
        }

        assert!(
            !dirty_before,
            "前提が崩れている: 更新領域を空にできていない"
        );
        assert!(
            dirty,
            "`WM_SIZE` が再描画を要求していない（拡大前のクライアント矩形ぶんの画素が残る、#1967）"
        );
        assert_eq!(
            (update.left, update.top, update.right, update.bottom),
            (client.left, client.top, client.right, client.bottom),
            "更新領域がクライアント全面でない（保持された画素の一部が残る、#1967）"
        );
    }

    /// `svg_icon_cache` のキーが `(res_id, tint)` の対であること（#1771）。
    ///
    /// res_id だけをキーにすると、色違いを焼いたとき 2 色目が 1 色目のキャッシュを引いて
    /// 別タグが同じ絵になる——これがこの Issue の核心の失敗モード。
    #[test]
    fn svg_icon_cache_is_keyed_by_tint() {
        use crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID;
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

        let plain = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, None);
        let red = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x00B3_261E));
        let blue = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x001A_5FB4));
        let red2 = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x00B3_261E));

        assert!(
            plain >= 0,
            "SVG リソースを焼けていない（テストバイナリにリソースが入っていないと全部 -1 で一致し、このテストが無内容になる）"
        );
        assert_ne!(
            red, blue,
            "色違いが同じ iIcon を引いている＝キャッシュキーに色が入っていない"
        );
        assert_ne!(red, plain);
        assert_eq!(red2, red, "同じ色は再ラスタライズせずキャッシュを返すこと");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 永続キャッシュ（#1415）から復元したセルは `stale` で載り、その後にその場で測った値が
    /// 同じセルへ届くと `stale` が落ちる（薄い表示が消える）。実ビューの `cell_overrides` で見る
    /// ——モックは実測とキャッシュを別ハンドルに分けて控えるだけなので、「上書きで印が落ちる」は
    /// ここでしか縛れない。
    #[test]
    fn fresh_measurement_replaces_stale_display() {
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
        let cell = |view: &ItemListView| {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.cell_overrides.get(&(3, columns::SIZE)).cloned())
        };

        view.apply_cached_cell_text(3, columns::SIZE, "≈12,345".to_string());
        let cached = cell(&view);

        view.apply_resolved_cell_text(3, columns::SIZE, "12,400".to_string());
        let fresh = cell(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            cached,
            Some(CellOverride {
                text: "≈12,345".to_string(),
                stale: true,
            }),
            "キャッシュ由来の値は stale で載るべき"
        );
        assert_eq!(
            fresh,
            Some(CellOverride {
                text: "12,400".to_string(),
                stale: false,
            }),
            "その場で測った値が届いたら stale は落ちるべき"
        );
    }

    /// ソートコマンド（#1480）が記録した要求が、実ビューのヘッダーの昇降トグルの基準になる。
    ///
    /// 背景ソート（#540 経路B）の完了前はモデルが古い並びのままなので、モデルの「名前・昇順」を
    /// 基準にすると、要求済みの「名前・降順」から名前列を押しても降順のまま（トグルしない）。
    /// 記録はモデルより優先され、新しい一覧（`set_model`）で既定へ戻る。モックでは測れない
    /// （モックは `current_sort` を自前で書き直している）ので実ビューで固定する。
    #[test]
    fn requested_sort_is_the_header_toggle_base_until_a_new_listing() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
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
        let listing = || {
            FileItemModel::new(vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\a.txt"),
                FileType::File,
                0,
                None,
                0,
            )])
        };
        view.set_model(Box::new(listing()));

        view.note_requested_sort(SortSpec::single(SortRole::Name, true));
        let recorded = view.current_sort();
        let model = view.model_sort();
        // 名前列（左端）のヘッダーを押す。トグル基準は記録した「名前・降順」。
        let name_x = unsafe { state_mut(view.handle) }
            .map(|s| {
                let index = s
                    .metrics
                    .columns
                    .iter()
                    .position(|c| c.column == columns::NAME)
                    .expect("名前列");
                (0..600)
                    .find(|x| s.layouter.hit_test_column(*x) == Some(index))
                    .expect("名前列のヘッダー位置")
            })
            .expect("view state");
        let header_hit = header_click_to_pending_sort(view.handle, name_x, 1, false);
        let toggled = view.take_pending_sort();

        view.set_model(Box::new(listing()));
        let after_new_listing = view.current_sort();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            recorded,
            SortSpec::single(SortRole::Name, true),
            "記録はモデルより優先"
        );
        assert_eq!(
            model,
            Some(SortSpec::single(SortRole::Name, false)),
            "モデルは未変更（前提）"
        );
        assert!(header_hit, "名前列のヘッダーを押せている（前提）");
        assert_eq!(
            toggled,
            Some(SortSpec::single(SortRole::Name, false)),
            "要求済みの降順から昇順へトグルする"
        );
        assert_eq!(
            after_new_listing,
            SortSpec::single(SortRole::Name, false),
            "新しい一覧では記録を捨てて既定へ戻る"
        );
    }

    /// `current` を要求済みソートとして記録した実ビューで、`column` のヘッダーをクリック（`ctrl` が
    /// 真なら Ctrl+クリック）し、
    /// 確定した保留中のソート要求を返す（ヘッダーに当たらなければ `None`）。
    fn header_click_result(
        current: SortSpec,
        column: columns::ColumnId,
        ctrl: bool,
    ) -> Option<SortSpec> {
        header_click_result_with_columns(current, column, ctrl, None)
    }

    /// [`header_click_result`] の可視列指定版。既定で出ない列（メタデータ列, #1385）のヘッダーを
    /// 押すときは、先に可視集合へ入れておく。
    fn header_click_result_with_columns(
        current: SortSpec,
        column: columns::ColumnId,
        ctrl: bool,
        visible: Option<Vec<columns::ColumnId>>,
    ) -> Option<SortSpec> {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        // 列の自動非表示（#1422、既定オン）を切っておく。ビューの幅が狭いと優先度の低い列
        // （種類など）が隠れ、押したい列のヘッダーがそもそも無くなる（#2381 と #2382 の
        // 同時マージで main が赤になった原因）。
        let _auto_hide = auto_hide::AutoHideGuard::set(false);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1200,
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
        view.set_model(Box::new(FileItemModel::new(vec![FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        )])));
        if visible.is_some() {
            view.set_visible_columns(visible);
        }
        view.note_requested_sort(current);
        let x = unsafe { state_mut(view.handle) }
            .map(|s| {
                let index = s
                    .metrics
                    .columns
                    .iter()
                    .position(|c| c.column == column)
                    .expect("対象の列");
                (0..1200)
                    .find(|x| s.layouter.hit_test_column(*x) == Some(index))
                    .expect("列のヘッダー位置")
            })
            .expect("view state");
        let hit = header_click_to_pending_sort(view.handle, x, 1, ctrl);
        let pending = view.take_pending_sort();
        let recorded = view.current_sort();
        unsafe {
            let _ = DestroyWindow(host);
        }
        assert!(hit, "ヘッダーを押せている（前提）");
        assert_eq!(
            pending,
            Some(recorded),
            "要求は次のトグル基準へも記録される"
        );
        pending
    }

    /// Ctrl+他の列は副キーとして昇順で追加し、主キーは変えない。
    #[test]
    fn ctrl_header_click_appends_secondary_key() {
        let current = SortSpec::single(SortRole::Type, true);
        let pending = header_click_result(current, columns::SIZE, true);
        assert_eq!(
            pending.map(|p| (p.primary(), p.secondary().to_vec())),
            Some(((SortRole::Type, true), vec![(SortRole::Size, false)])),
            "主キーは不変、副キーとしてサイズ昇順が足される"
        );
    }

    /// Ctrl+副キー列は 昇順→降順→解除 と巡回する。
    #[test]
    fn ctrl_header_click_on_secondary_cycles_and_removes() {
        let asc = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        let desc = header_click_result(asc, columns::SIZE, true).expect("要求");
        assert_eq!(desc.secondary(), &[(SortRole::Size, true)]);
        let removed = header_click_result(desc, columns::SIZE, true).expect("要求");
        assert_eq!(removed, SortSpec::single(SortRole::Type, false));
    }

    /// Ctrl+主キー列は主の昇降だけを反転し、副キーを保つ。
    #[test]
    fn ctrl_header_click_on_primary_flips_keeping_secondaries() {
        let current = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        let pending = header_click_result(current, columns::TYPE, true).expect("要求");
        assert_eq!(pending, current.with_primary_descending(true));
        assert_eq!(pending.secondary(), &[(SortRole::Size, false)]);
    }

    /// メタデータ列（#1385）のヘッダーを押すと、その列のメタデータロールの昇順が要求され（通常
    /// クリック）、Ctrl+クリックでは副キーとして加わる。`request_sort` へ届くのは `sort_role` が
    /// `Some` の列だけなので、列の定義が `None` に戻ると押しても何も起きなくなる。
    #[test]
    fn metadata_column_header_click_requests_the_metadata_sort() {
        use crate::domain::item_metadata::MetadataField;
        let title = SortRole::Metadata(MetadataField::Title);
        let visible = || Some(vec![columns::NAME, columns::TITLE]);

        let plain = header_click_result_with_columns(
            SortSpec::single(SortRole::Name, false),
            columns::TITLE,
            false,
            visible(),
        );
        assert_eq!(plain, Some(SortSpec::single(title, false)));

        let ctrl = header_click_result_with_columns(
            SortSpec::single(SortRole::Name, false),
            columns::TITLE,
            true,
            visible(),
        );
        assert_eq!(
            ctrl.map(|p| (p.primary(), p.secondary().to_vec())),
            Some(((SortRole::Name, false), vec![(title, false)])),
            "Ctrl+クリックは副キーとして加わる"
        );
    }

    /// 主キー列の通常クリックは主の昇降だけを反転し、副キーを保つ。
    #[test]
    fn plain_header_click_on_primary_keeps_secondaries() {
        let current =
            SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::ModifiedTime);
        let pending = header_click_result(current, columns::TYPE, false);
        assert_eq!(
            pending,
            Some(current.with_primary_descending(true)),
            "副キー（更新日時・昇順）を保ったまま主キーが降順になる"
        );
        assert_eq!(pending.map(|p| p.secondary().len()), Some(1));
    }

    /// 主キーでない列の通常クリックは、その列の単一昇順になる（副キーは消える）。
    #[test]
    fn plain_header_click_on_other_column_clears_secondaries() {
        let current =
            SortSpec::single(SortRole::Type, true).toggled_secondary(SortRole::ModifiedTime);
        let pending = header_click_result(current, columns::SIZE, false);
        assert_eq!(pending, Some(SortSpec::single(SortRole::Size, false)));
    }

    /// メタデータのグループ化（#2570）で、走査結果が見出しだけを変えたとき（行の並びは同じ）は
    /// 編集中のインラインリネームを畳まない。行が動いたときは従来どおり畳む。
    ///
    /// 落ちる条件: 見出しだけの変化を「行が動いた」として扱う——走査待ちの間に始めた改名の入力が
    /// 黙って捨てられる（PR#2576 レビュー P2）。
    #[test]
    fn metadata_regroup_without_row_moves_keeps_the_inline_rename() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::item_metadata::{ItemMetadata, MetadataField};
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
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
        let file = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                FileType::File,
                1,
                None,
                0,
            )
        };
        let model = FileItemModel::new(vec![file("a.txt"), file("b.txt")]);
        let a = model.source_id_of("a.txt").expect("a.txt");
        let b = model.source_id_of("b.txt").expect("b.txt");
        view.set_model(Box::new(model));
        view.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        let artist = |name: &str| {
            Some(Arc::new(ItemMetadata {
                artists: vec![name.to_string()],
                ..Default::default()
            }))
        };
        let editing = |view: &ItemListView| {
            unsafe { state_mut(view.handle) }.is_some_and(|s| inline_edit::is_editing(s))
        };

        let began = view.begin_inline_rename(0, None);
        let before = editing(&view);
        // 全件が「値なし」→「Bob」。並び（a, b）は同じで見出しだけが変わる。
        let layout_only = view.apply_item_metadata(&[(a, artist("Bob")), (b, artist("Bob"))]);
        let after_layout = editing(&view);
        // b を「Alice」にすると b が前のグループへ移り、行が動く。
        let rows_moved = view.apply_item_metadata(&[(b, artist("Alice"))]);
        let after_rows = editing(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(began && before, "前提: 改名の編集が始まっている");
        assert!(!layout_only, "見出しだけの変化は「行が動いた」ではない");
        assert!(after_layout, "見出しだけの変化では改名を畳まない");
        assert!(rows_moved, "行が動いたら true");
        assert!(!after_rows, "行が動いたら改名を畳む");
    }

    /// メタデータ条件の即時フィルターで、走査完了により現れた行のマークが失われない（#2572）。
    /// `apply_view_change` が「変更前に不可視だった backup 側のチェック」を再マップへ足さないと、
    /// 現れた a・c が未チェックのままになり、フィルター解除の合流からも落ちて全件チェックに戻らない。
    #[test]
    fn metadata_filter_reveal_keeps_marks() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::item_metadata::ItemMetadata;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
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
        let file = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                FileType::File,
                1,
                None,
                0,
            )
        };
        let model = FileItemModel::new(vec![file("a.jpg"), file("b.jpg"), file("c.jpg")]);
        let a = model.source_id_of("a.jpg").expect("a");
        let b = model.source_id_of("b.jpg").expect("b");
        let c = model.source_id_of("c.jpg").expect("c");
        view.set_model(Box::new(model));
        let width = |w: u32| {
            Some(std::sync::Arc::new(ItemMetadata {
                width: Some(w),
                ..Default::default()
            }))
        };
        // フィルターの無い状態で全件をチェックしておく。
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            for i in 0..3 {
                state.selection.set_checked(i, true);
            }
        }
        let checked_ids = |view: &ItemListView| -> Vec<usize> {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            let m = state.model.as_deref().expect("モデル");
            let mut ids: Vec<usize> = state
                .selection
                .checked_indices()
                .into_iter()
                .filter_map(|i| m.stable_id(i))
                .collect();
            ids.sort_unstable();
            ids
        };

        // 全件未走査 → 条件に合う行が無く、全件が隠れる。
        view.set_filter(Some("width:>100"));
        let hidden_all = checked_ids(&view);
        // 走査完了: a(200)・c(300) が現れる。現れた行はチェック済みでなければならない。
        view.apply_item_metadata(&[(a, width(200)), (b, width(50)), (c, width(300))]);
        let revealed = checked_ids(&view);
        // 解除すると、隠れていた b も含めて全件がチェック済みに戻る。
        view.set_filter(None);
        let restored = checked_ids(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        let mut ac = vec![a, c];
        ac.sort_unstable();
        let mut abc = vec![a, b, c];
        abc.sort_unstable();
        assert!(hidden_all.is_empty(), "前提: 全件が隠れている");
        assert_eq!(revealed, ac, "現れた行のチェックが失われた");
        assert_eq!(restored, abc, "解除後に全件のチェックへ戻らない");
    }

    /// 背景 stat（#2327）で陳腐化が分かった行だけ、キャッシュ由来（stale）の上書きと比較キーを
    /// 外す。その場で測った（fresh）行には触らない。
    #[test]
    fn discard_cached_sizes_keeps_a_fresh_measurement() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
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

        let model = FileItemModel::new(vec![
            FileItem::new(
                "adir".to_string(),
                PathBuf::from(r"C:\adir"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "bdir".to_string(),
                PathBuf::from(r"C:\bdir"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ]);
        let stale_id = model.source_id_of("adir").expect("adir があるはず");
        let fresh_id = model.source_id_of("bdir").expect("bdir があるはず");
        view.set_model(Box::new(model));
        view.set_sort(SortSpec::single(SortRole::Size, false));

        // adir はキャッシュ由来（薄い表示）、bdir はその場で測った値。両方に比較キーを載せる。
        view.apply_cached_cell_text(stale_id, columns::SIZE, "≈900".to_string());
        view.apply_measured_sizes(&[(stale_id, 900)]);
        view.apply_resolved_cell_text(fresh_id, columns::SIZE, "300".to_string());
        view.apply_measured_sizes(&[(fresh_id, 300)]);

        // 比較キーが効いて bdir（300）が adir（900）より前へ来ている。
        assert_eq!(
            view.stable_id(0),
            Some(fresh_id),
            "計算値どおり bdir が先に来ているはず"
        );
        assert_eq!(view.stable_id(1), Some(stale_id));

        view.discard_cached_sizes(&[stale_id, fresh_id]);

        let overrides = |view: &ItemListView, id: usize| {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.cell_overrides.get(&(id, columns::SIZE)).cloned())
        };
        let stale_override = overrides(&view, stale_id);
        let fresh_override = overrides(&view, fresh_id);
        // 比較キーを外すと adir は再び 0 バイト扱いに戻り、bdir（300）より前へ来る。
        let first = view.stable_id(0);
        let second = view.stable_id(1);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(stale_override, None, "キャッシュ由来の上書きは外れるはず");
        assert_eq!(
            fresh_override,
            Some(CellOverride {
                text: "300".to_string(),
                stale: false,
            }),
            "その場で測った上書きは残るはず"
        );
        assert_eq!(
            first,
            Some(stale_id),
            "比較キーが外れた adir が 0 バイト扱いで先頭へ戻るはず"
        );
        assert_eq!(second, Some(fresh_id));
    }

    /// 走査を本体だけに絞る目印。テスト自身が探している綴りを含むので、ここから後ろは見ない。
    /// 連結して組むのは、この定数の値そのものが本体側の目印と一致してしまうのを避けるため。
    const TEST_MOD: &str = concat!("mod", " tests {");

    /// このビューを構成する全ソースを、コメントを落とした行の集合として返す（#1829）。
    ///
    /// **`include_str!` で数え上げない。** 対象を書き並べる形だと、走査器の穴はいつも
    /// 「少なく拾う側」へ倒れる——`ColumnState` の各フィールドは親モジュールの private なので
    /// `item_list_view/` 配下の**どのファイルからでも**代入でき、一覧に載せ忘れたファイルへ
    /// 1 行足すだけで下の 2 本を迂回できてしまう。ディレクトリを読めば、後から足したファイルも
    /// 自動的に対象に入る。
    fn view_sources() -> Vec<(String, Vec<String>)> {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/presentation/itemviews");
        let mut files = vec![root.join("item_list_view.rs")];
        let mut dirs = vec![root.join("item_list_view")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("ビューのソースを読めない") {
                let path = entry.expect("ソースの列挙に失敗").path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(
            files.len() >= 16,
            "走査対象が {} 件しか無い。ディレクトリの読み取りが壊れている",
            files.len()
        );
        files
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let src = std::fs::read_to_string(&path).expect("ソースを読めない");
                // テスト自身が同じ綴りを含むので、テストモジュールより前だけを見る。
                // コメントも落とす（文言だけで通ると、実装を写し戻しても緑のままになる）。
                let code = src
                    .split(TEST_MOD)
                    .next()
                    .unwrap_or("")
                    .lines()
                    .filter(|line| {
                        let t = line.trim_start();
                        !t.starts_with("//") && !t.starts_with("///")
                    })
                    .map(str::to_owned)
                    .collect();
                (name, code)
            })
            .collect()
    }

    /// `needle` を含む行が、ビューのソース全体で `expected` 行だけであること（#1829）。
    fn assert_single_writer(needle: &str, expected_in: &str, message: &str) {
        let mut found: Vec<String> = Vec::new();
        for (name, code) in view_sources() {
            for line in code.iter().filter(|line| line.contains(needle)) {
                found.push(format!("{name}: {}", line.trim()));
            }
        }
        assert_eq!(
            found.len(),
            1,
            "`{needle}` を書いている場所が 1 つでない（{expected_in} の中だけのはず）。{message}
{found:#?}"
        );
        assert!(
            found[0].starts_with(expected_in),
            "`{needle}` を書いているのが {expected_in} ではない。{message}
{found:#?}"
        );
    }

    /// 列定義の据え付け口が 1 つであること（#1829）。
    ///
    /// 常時オートフィットは「列が変わったら合わせ直す」を **合流点 1 か所**で拾う設計にして
    /// ある。以前は「ヘッダーラベルを作る → `layouter` へ渡す → `metrics` へ代入」の 4 行が
    /// 6 か所へ写されており、そのうち 1 か所で印を立て忘れても**コンパイルは通り他のテストも
    /// 緑のまま**、実機では「可視カラムを切り替えたときだけ合っていない列が残る」形で出る
    /// （#1105 のゲート追随と同じ穴）。写しが復活したらここで赤くする。
    #[test]
    fn the_column_metrics_have_a_single_install_point() {
        assert_single_writer(
            "state.metrics = ",
            "item_list_view.rs",
            "列を作り直す経路が合わせ直しの印（`install_metrics`）を通らなくなる",
        );
        assert_single_writer(
            "state.headers = ",
            "item_list_view.rs",
            "ヘッダーラベルは列幅の下限を決めるので、`relabel_headers` を通らないとロケール切替で合わせ直しが漏れる",
        );
    }

    /// 列幅が config へ向かう口が 1 つであること（#1829）。
    ///
    /// 常時オートフィット中は幅を保存しない、という規則は [`stage_pending_widths`] だけが
    /// 持っている。`pending_widths` へ直に代入する経路が増えると、その経路の幅だけが
    /// `ViewProperties.column_widths` へ漏れ、設定を off に戻した利用者に身に覚えのない幅が
    /// 残る。落ちても**コンパイルは通り、off のテストは全部緑のまま**なので走査で縛る。
    #[test]
    fn column_widths_reach_the_config_through_one_gate() {
        // `take()` は読み出しなので数に入らない。
        assert_single_writer(
            "columns.pending_widths = ",
            "item_list_view.rs",
            "その経路の幅だけが `stage_pending_widths` の門番を素通りして config へ漏れる",
        );
    }

    /// 合わせ直しの印を立てる 3 か所が、それぞれ生きていること（#1829）。
    ///
    /// 幅で見られるのは内容の変化だけ（`always_autofit_widens_...`）。残る 2 つ——ヘッダー
    /// ラベルの作り直しと非同期セルの着地——は**幅が動くとは限らない**（ロケールを変えなければ
    /// ラベルは同じ、「状態」列の値は短い）ので、外から見える結果では守れない。**どちらの
    /// `mark_dirty` を消しても既存テストは全部緑のまま**になるため、印そのものを観測する。
    ///
    /// 実機での症状: 前者は「言語を切り替えるとヘッダーが変わったのに列幅が古いまま」、
    /// 後者は「クラウドの状態が解決しても『状態』列の幅が合わない」。
    #[test]
    fn every_kind_of_change_marks_the_autofit_dirty() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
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
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let item = FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        );
        view.set_model(Box::new(FileItemModel::new(vec![item])));

        // 1. 内容の変化（`sync_model_layout`）。
        let after_model = view.autofit_dirty_for_test();

        // 2. ヘッダーラベルの作り直し（`relabel_headers`）。ロケール切替がここを通る。
        view.clear_autofit_dirty_for_test();
        view.update_column_headers();
        let after_relabel = view.autofit_dirty_for_test();

        // 3. 非同期セルの着地（`apply_resolved_cell_text`、#1105）。`sync_model_layout` を
        //    通らない唯一の内容変化。
        view.clear_autofit_dirty_for_test();
        let stable_id = view.stable_id(0).expect("行が無い");
        view.apply_resolved_cell_text(
            stable_id,
            crate::presentation::itemviews::columns::STATUS,
            "同期済み".to_string(),
        );
        let after_cell = view.autofit_dirty_for_test();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(
            after_model,
            "モデルの差し替えで印が立たない（`sync_model_layout` の `mark_dirty` が消えている）"
        );
        assert!(
            after_relabel,
            "ヘッダーラベルの作り直しで印が立たない（`relabel_headers` の `mark_dirty` が消えている）。             ラベルは列幅の下限なので、言語を切り替えても幅が古いままになる"
        );
        assert!(
            after_cell,
            "非同期セルの着地で印が立たない（`apply_resolved_cell_text` の `mark_dirty` が消えている）。             「状態」列（#1105）が解決しても幅が合わない"
        );
    }

    /// 列の自動非表示（#1422）を実物のビューで固定する。純関数（`auto_hide::effective_columns`）の
    /// 規則ではなく、**配線**——`WM_SIZE` の判定し直し・ドラッグ中の見送り・`Layouter` ごと
    /// 差し替える経路での列の入れ直し・設定の切替——を守る。
    ///
    /// 描画は `state.metrics.columns`、当たり判定は `state.layouter` の列を見るので、両者の
    /// 合計幅が一致することも毎回表明する（`install_metrics` の `Some(layouter)` 枝で絞った列を
    /// 入れ直し忘れると、見えない列の上でクリックが当たる）。
    #[test]
    fn auto_hide_follows_the_client_width_through_the_view() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
            WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = auto_hide::AutoHideGuard::set(true);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let hwnd = view.handle;
        let resize = |width: i32| unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, width, 600, SWP_NOZORDER);
        };
        // 見えている列と、描画側・当たり判定側の合計幅。
        let shown = || {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let ids: Vec<ColumnId> = state.metrics.columns.iter().map(|c| c.column).collect();
            let painted: i32 = state.metrics.columns.iter().map(|c| c.width).sum();
            assert_eq!(
                state.layouter.total_columns_width(),
                painted,
                "当たり判定の列が描画の列と食い違う"
            );
            ids
        };

        resize(4000);
        assert_eq!(shown(), default_visible_columns(), "広ければ全列");
        let (name_w, modified_w, frame) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            // 窓幅とクライアント幅の差（縦スクロールバー等）。判定はクライアント幅で行う。
            let frame = 4000 - state.client_width;
            let w = |id| {
                state
                    .metrics
                    .columns
                    .iter()
                    .find(|c| c.column == id)
                    .map(|c| c.width)
                    .expect("列が無い")
            };
            (w(columns::NAME), w(columns::MODIFIED), frame)
        };
        // 名前と更新日時だけが入る幅。種類 → サイズの順に外れる。
        let narrow = name_w + modified_w + 1 + frame;
        let kept = vec![columns::NAME, columns::MODIFIED];

        resize(narrow);
        assert_eq!(shown(), kept, "狭めると優先度の低い列から外れる");
        resize(4000);
        assert_eq!(shown(), default_visible_columns(), "広げれば戻る");

        // ドラッグ中は判定しない（`ColResize` は並び順 index で列を持つ）。
        resize(narrow);
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.columns.resize = Some(ColResize {
                col_index: 0,
                start_x: 0,
                orig_width: name_w,
            });
        }
        resize(4000);
        assert_eq!(shown(), kept, "ドラッグ中は列を増減しない");
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.columns.resize = None;
        }

        // `Layouter` ごと差し替える経路（表示モード切替）でも絞った列が入る。
        resize(narrow);
        let _ = apply_display_geometry(hwnd, Some(ViewMode::Grid), None);
        let _ = apply_display_geometry(hwnd, Some(ViewMode::List), None);
        assert_eq!(
            shown(),
            kept,
            "表示モードを往復しても狭いままなら外れたまま"
        );

        // 設定を切れば、狭いままでも全列へ戻る。
        set_auto_hide_columns_enabled(false);
        view.refresh_column_layout();
        assert_eq!(shown(), default_visible_columns(), "無効なら外さない");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 全列オートフィットで列が縮み、空いた幅へ隠れていた列が戻ったら、**戻った列も測る**
    /// （#1422・PR#2381 レビュー P2）。測らないと、戻った列は既定幅のまま省略され、その幅で
    /// 非表示の判定もされない。
    ///
    /// 新しく作ったビューは幅の上書きを持たないので、「見えている全列に上書きがある」＝
    /// 「見えている全列を測った」と読める。
    #[test]
    fn fitting_all_columns_also_fits_the_columns_it_brings_back() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
            WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = auto_hide::AutoHideGuard::set(true);
        // 保存へ渡す幅は常時オートフィットが off のときだけ載る（`stage_pending_widths`）。
        let _fit = autofit::AutoFitGuard::set(false);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let hwnd = view.handle;
        let resize = |width: i32| unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, width, 600, SWP_NOZORDER);
        };
        // 名前もサイズも短い 1 件。内容へ合わせると両列とも既定幅より大きく縮む。
        view.set_model(Box::new(FileItemModel::new(vec![FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        )])));

        resize(4000);
        let (full, frame) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let full: i32 = state.metrics.columns.iter().map(|c| c.width).sum();
            (full, 4000 - state.client_width)
        };
        // 既定幅では 1px 足りず、最も先に外れる種類列だけが隠れる幅。
        resize(full - 1 + frame);
        let ids = |state: &ViewState| -> Vec<ColumnId> {
            state.metrics.columns.iter().map(|c| c.column).collect()
        };
        {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            assert!(
                !ids(state).contains(&columns::TYPE),
                "前提が崩れている: 種類列が隠れていない"
            );
        }

        assert!(view.autofit_all_columns(), "オートフィットできない");

        let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
        assert!(
            ids(state).contains(&columns::TYPE),
            "前提が崩れている: 縮めても種類列が戻らない"
        );
        let unmeasured: Vec<ColumnId> = ids(state)
            .into_iter()
            .filter(|c| !state.columns.widths.contains_key(c))
            .collect();
        assert!(
            unmeasured.is_empty(),
            "戻ってきた列が測られていない: {unmeasured:?}"
        );
        let pending = state.columns.pending_widths.clone().unwrap_or_default();
        // 1 回目に測った列（名前）と、戻ってきて 2 回目に測った列（種類）の両方が保存へ渡る。
        // pending は上書きなので、回ごとに渡すと最後の回の列しか残らない。
        for column in [columns::NAME, columns::TYPE] {
            assert!(
                pending.contains_key(column.as_str()),
                "{} の幅が保存へ渡らない: {pending:?}",
                column.as_str()
            );
        }
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 右ボタンの押下の振り分け（#1436）を実物のビューへ送って固定する。
    ///
    /// 既定設定では**行の上は右ドラッグの保留**（#590）、余白はジェスチャの追跡。ダブルクリック
    /// （`CS_DBLCLKS` の下で素早く押し直した 2 回目）も押下と同じに扱う。追跡中の
    /// `WM_MOUSEMOVE` はメッセージの座標で方向を積む。
    #[test]
    fn right_press_routes_rows_to_drag_and_blank_to_gesture() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::mouse_gesture::Gesture;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SendMessageW, SetWindowPos,
            WINDOW_EX_STYLE, WM_CAPTURECHANGED, WS_CLIPCHILDREN, WS_POPUP,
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
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        unsafe {
            let _ = SetWindowPos(view.handle, None, 0, 0, 800, 600, SWP_NOZORDER);
        }
        let item = FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        );
        view.set_model(Box::new(FileItemModel::new(vec![item])));

        let hwnd = view.handle;
        let pack = |x: i32, y: i32| LPARAM(dnd::pack_point(x, y));
        // ドラッグ候補の点（行の上）と、行にもヘッダーにも当たらない余白の点を探す。
        let (row_pt, blank_pt) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let row = (0..600)
                .step_by(2)
                .flat_map(|y| (0..400).step_by(10).map(move |x| (x, y)))
                .find(|&(x, y)| dnd::drag_candidate_index(state, x, y).is_some())
                .expect("行の上の点が見つからない");
            let blank = (300, 560);
            assert!(
                state.layouter.hit_test(blank.0, blank.1).is_none(),
                "前提が崩れている: 余白のつもりの点が行に当たる"
            );
            (row, blank)
        };
        let routed = |msg: u32, (x, y): (i32, i32)| -> (bool, bool) {
            unsafe {
                SendMessageW(hwnd, msg, Some(WPARAM(0)), Some(pack(x, y)));
            }
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let r = (state.gesture.is_some(), state.dnd.rdrag.is_some());
            unsafe {
                SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            }
            r
        };

        let on_row = routed(WM_RBUTTONDOWN, row_pt);
        let on_blank = routed(WM_RBUTTONDOWN, blank_pt);
        let dbl_on_blank = routed(WM_RBUTTONDBLCLK, blank_pt);

        // 余白で押して左へ 1 画ぶん動かすと、`L` が積まれる。
        unsafe {
            SendMessageW(
                hwnd,
                WM_RBUTTONDOWN,
                Some(WPARAM(0)),
                Some(pack(blank_pt.0, blank_pt.1)),
            );
            SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                Some(WPARAM(0)),
                Some(pack(blank_pt.0 - 100, blank_pt.1)),
            );
        }
        let traced = unsafe { state_mut(hwnd) }
            .and_then(|s| s.gesture.as_ref().map(|p| p.gesture_for_test().clone()));
        unsafe {
            SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            on_row,
            (false, true),
            "既定設定で行の上の右押下が右ドラッグの保留に入らない（右ドラッグのコピー/移動が死ぬ）"
        );
        assert_eq!(
            on_blank,
            (true, false),
            "余白の右押下でジェスチャが始まらない"
        );
        assert_eq!(
            dbl_on_blank,
            (true, false),
            "素早い押し直し（WM_RBUTTONDBLCLK）でジェスチャが始まらない（離した位置でメニューが開く）"
        );
        assert_eq!(
            traced,
            Some(Gesture::parse("L").unwrap()),
            "WM_MOUSEMOVE の座標で方向が積まれない"
        );
    }

    /// 予約済みのタイマーは、列ドラッグの最中には合わせ直さない（PR#1983 レビュー P2）。
    ///
    /// `arm_if_dirty` が抑えるのは**新しい予約**だけで、張ってから 150ms 以内に境界を掴むと
    /// 予約済みのタイマーがドラッグの最中に起きる。そこで全列の幅が入れ替わると、次の
    /// `WM_MOUSEMOVE` は掴んだ列だけを `resize.orig_width` 基準で書き戻すので、避けたはずの
    /// 「見た目だけ跳ねる」がそのまま起きる。**手を離したら見送ったぶんが張り直される**ことも
    /// 併せて見る（見送るだけだと、カーソルが動かないかぎり二度と合わない）。
    #[test]
    fn a_pending_autofit_waits_until_the_column_drag_ends() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = autofit::AutoFitGuard::set(true);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1400,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let long = "とても長いファイル名のサンプル_0123456789_0123456789.txt";
        let items: Vec<FileItem> = [long, "a.txt"]
            .iter()
            .map(|name| {
                FileItem::new(
                    (*name).to_string(),
                    std::path::PathBuf::from(name),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));

        let name_width = || -> i32 {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.metrics.columns.first().map(|c| c.width))
                .expect("名前列が無い")
        };
        let before = name_width();

        // タイマーが起きる前に境界を掴む（＝予約済みのまま `resize` が立つ）。
        begin_column_resize(view.handle, 0, before);
        autofit::run_pending(view.handle);
        let during_drag = name_width();
        let still_dirty = view.autofit_dirty_for_test();

        // 手を離すと張り直され、そこで初めて合う。
        let armed_after_drag = finish_column_resize(view.handle);
        let rearmed = unsafe { KillTimer(Some(view.handle), AUTOFIT_TIMER_ID) }.is_ok();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            during_drag, before,
            "ドラッグ中にタイマーが合わせ直した（掴んでいる列が次の WM_MOUSEMOVE で書き戻され、幅が跳ねる）"
        );
        assert!(
            still_dirty,
            "見送ったのに印まで落としている（手を離しても合わせ直しが来ない）"
        );
        assert!(
            armed_after_drag,
            "前提が崩れている: リサイズを確定できていない"
        );
        assert!(
            rearmed,
            "手を離しても合わせ直しのタイマーが張り直されていない（カーソルが動かないかぎり合わないまま）"
        );
    }

    /// 常時オートフィット（#1829）を入口から通す。
    ///
    /// **`WM_TIMER` を自分で送ってはいけない。** 送ると `run_pending` が無条件に走るので、
    /// 印と実行を繋ぐ `WM_PAINT` の張り出し（`arm_if_dirty`）を消しても緑のまま通る（実測。
    /// 最初に書いたこの形はその変異を生かした）。実ウィンドウを立てて「モデルを入れる →
    /// 描く」まで送り、**あとは本物のタイマーが起きるのをメッセージループを回して待つ**。
    ///
    /// off 側は待てない（何も起きないことを待つと締切ぶん必ず眠る）ので、`KillTimer` が失敗する
    /// ＝**タイマーがそもそも張られていない**ことを直接見る。
    ///
    /// 併せて **on の間は幅を保存しない**ことも見る（`take_pending_column_widths` が `None`）。
    /// ここが落ちると、開いたフォルダーの数だけ内容幅が config へ溜まる。
    #[test]
    fn always_autofit_widens_the_name_column_and_never_persists_it() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::{PCWSTR, w};

        // 名前列の既定幅にはとても収まらない、長い名前を 1 件だけ混ぜる。
        let long = "とても長いファイル名のサンプル_0123456789_0123456789_0123456789.txt";
        let items: Vec<FileItem> = ["a.txt", long, "b.txt"]
            .iter()
            .map(|name| {
                FileItem::new(
                    (*name).to_string(),
                    std::path::PathBuf::from(name),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // 幅の上限はクライアント幅なので、名前列が伸びられる広さを与える。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                1400,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let name_width = |view: &ItemListView| -> i32 {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.metrics.columns.first().map(|c| c.width))
                .expect("名前列が無い")
        };
        // 一覧を入れて 1 度描かせる。ここまでが「利用者の操作で起きること」で、あとは
        // ビュー自身が張ったタイマーの仕事。
        let drive = |view: &ItemListView| {
            view.set_model(Box::new(FileItemModel::new(items.clone())));
            unsafe {
                SendMessageW(view.handle, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        };
        // 幅が動くまでメッセージを回して待つ。`WM_TIMER` は待ち行列が空になって初めて作られる
        // ので、回すこと自体が待ちになる。締切は共通の `wait::until` に預ける——自前の秒数を
        // 置くと、負荷で追い出されただけの回も「張られていない」と同じ形で落ちる（#1689）。
        let pump_until_widened = |view: &ItemListView, from: i32| -> i32 {
            crate::tests::wait::until(
                || {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    name_width(view) != from
                },
                "常時オートフィットの合わせ直し（#1829）",
            );
            name_width(view)
        };

        let theme = Theme::new(&None);

        // off: タイマーがそもそも張られず、幅も動かない。
        let (default_width, off_armed, off_after) = {
            let _guard = autofit::AutoFitGuard::set(false);
            let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
            let before = name_width(&view);
            drive(&view);
            // 張られていれば消せる＝`Ok`、張られていなければ `Err`。
            let armed = unsafe { KillTimer(Some(view.handle), AUTOFIT_TIMER_ID) }.is_ok();
            (before, armed, name_width(&view))
        };

        // on: 本物のタイマーで名前列が内容へ広がり、かつ保存へは載らない。
        let (on_after, pending) = {
            let _guard = autofit::AutoFitGuard::set(true);
            let view = ItemListView::new(host, 2, &theme).expect("一覧ビューを作れない");
            drive(&view);
            let after = pump_until_widened(&view, default_width);
            (after, view.take_pending_column_widths())
        };

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(
            !off_armed,
            "設定 off なのに合わせ直しのタイマーが張られている（#1829 はオプトイン）"
        );
        assert_eq!(
            off_after, default_width,
            "設定 off なのに列幅が動いた（#1829 はオプトイン）"
        );
        assert!(
            on_after > default_width,
            "設定 on でも名前列が内容へ広がっていない（既定 {default_width} → {on_after}）。             印（`sync_model_layout`）・張り出し（`WM_PAINT` の `arm_if_dirty`）・実行             （`WM_TIMER`）のどれかが切れている"
        );
        assert!(
            pending.is_none(),
            "常時オートフィットの幅が保存へ載っている（#1829）。開いたフォルダーの数だけ             `ViewProperties.column_widths` へ内容幅が溜まる: {pending:?}"
        );
    }

    /// 本番の送り手 [`ItemListView::post_nav_edge`] で `ILVM_NAV_EDGE` を投函し、この
    /// スレッドのキューから汲み出して配送する。`wparam` を直書きして `SendMessageW` すると
    /// 送り手のエンコード（to_end / extend の bit 割り付け）がテストを通らない。
    fn post_nav_edge_and_pump(view: &ItemListView, to_end: bool, extend: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };
        view.post_nav_edge(to_end, extend);
        let mut msg = MSG::default();
        let mut delivered = 0;
        unsafe {
            while PeekMessageW(
                &mut msg,
                Some(view.handle),
                ILVM_NAV_EDGE,
                ILVM_NAV_EDGE,
                PM_REMOVE,
            )
            .as_bool()
            {
                DispatchMessageW(&msg);
                delivered += 1;
            }
        }
        assert_eq!(delivered, 1, "投函した ILVM_NAV_EDGE が 1 通届いていない");
    }

    /// `(to_end, extend)` の 4 通りが `wparam` を往復して元に戻る（送り手と受け口の bit の
    /// 割り付けが食い違うと、`Ctrl+End` が範囲選択になる・`Ctrl+Shift+End` がマークを付けない）。
    #[test]
    fn nav_edge_wparam_round_trips() {
        for to_end in [false, true] {
            for extend in [false, true] {
                assert_eq!(
                    decode_nav_edge(encode_nav_edge(to_end, extend)),
                    (to_end, extend)
                );
            }
        }
        assert_ne!(
            encode_nav_edge(true, false),
            encode_nav_edge(false, true),
            "to_end と extend が同じ bit に載っている"
        );
    }

    /// `ILVM_NAV_EDGE`（#1390）が実キー押下（`WM_KEYDOWN` の Home/End）と同じ
    /// `input::apply_nav` を通り、行き先の計算とチェック連動（Shift 相当の `extend`）が
    /// 一致することを確かめる。
    #[test]
    fn edge_nav_message_moves_focus_and_extends_checks() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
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
        let items: Vec<FileItem> = (0..50)
            .map(|i| {
                FileItem::new(
                    format!("item{i}.txt"),
                    std::path::PathBuf::from(format!("item{i}.txt")),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));

        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.select_single(25);
        }

        // extend=false（to_end=false）: フォーカスだけ先頭へ動き、チェックには触れない。
        post_nav_edge_and_pump(&view, false, false);
        let focus_after_home =
            unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current());
        assert_eq!(focus_after_home, Some(0), "先頭へ移動していない");
        let checked_after_home = unsafe { state_mut(view.handle) }
            .map(|s| s.selection.checked_indices())
            .unwrap_or_default();
        assert!(
            checked_after_home.is_empty(),
            "extend=false なのにチェックが付いた: {checked_after_home:?}"
        );

        // 3 と 5 を事前チェックしてから、25 起点で末尾へ Shift 拡張（to_end=true, extend=true）。
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.set_checked(3, true);
            state.selection.set_checked(5, true);
            state.selection.select_single(25);
        }
        post_nav_edge_and_pump(&view, true, true);
        let focus_after_end = unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current());
        assert_eq!(focus_after_end, Some(49), "末尾へ移動していない");
        let checked_after_end: std::collections::BTreeSet<usize> =
            unsafe { state_mut(view.handle) }
                .map(|s| s.selection.checked_indices().into_iter().collect())
                .unwrap_or_default();
        for i in 25..=49 {
            assert!(
                checked_after_end.contains(&i),
                "範囲拡張（25..=49）でチェックが連動していない: {i}"
            );
        }
        for i in [3usize, 5] {
            assert!(
                checked_after_end.contains(&i),
                "範囲外の既存チェックが消えた: {i}"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// ツリーは単独選択なので、`extend`（`Ctrl+Shift+End`）でも範囲選択・チェックをせず
    /// 末尾へ移るだけ（#1390）。`handle_edge_nav` のツリー分岐を外して `apply_nav` へ流すと
    /// 範囲とチェックが付いて落ちる。
    #[test]
    fn edge_nav_in_tree_mode_ignores_extend() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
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
        let view = ItemListView::new_tree(host, 1, &theme).expect("ツリービューを作れない");
        let items: Vec<FileItem> = (0..10)
            .map(|i| {
                FileItem::new(
                    format!("dir{i}"),
                    std::path::PathBuf::from(format!("dir{i}")),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.select_single(3);
        }

        post_nav_edge_and_pump(&view, true, true);

        let (current, selected, checked) = unsafe { state_mut(view.handle) }
            .map(|s| {
                (
                    s.selection.current(),
                    s.selection.selected_indices(),
                    s.selection.checked_indices(),
                )
            })
            .expect("ビューの状態が無い");
        assert_eq!(current, Some(9), "末尾のノードへ移動していない");
        assert_eq!(selected, vec![9], "ツリーで範囲選択された");
        assert!(checked.is_empty(), "ツリーでチェックが付いた: {checked:?}");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 端ループ（#1482）の配線テスト用に、ホスト窓とビューを作る。
    fn wrap_test_view(names: &[&str], mode: Option<ViewMode>, group: bool) -> (HWND, ItemListView) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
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
        if let Some(mode) = mode {
            view.set_view_mode(mode);
        }
        let items: Vec<FileItem> = names
            .iter()
            .map(|n| {
                FileItem::new(
                    n.to_string(),
                    std::path::PathBuf::from(n),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        let mut model = FileItemModel::new(items);
        if group {
            // 頭文字バケット（#880）。名前の頭文字ごとに 1 グループ。
            model.set_group_role(Some(SortRole::Name));
        }
        view.set_model(Box::new(model));
        (host, view)
    }

    /// 実キー経路（`WM_KEYDOWN`）でキーを 1 打する。
    ///
    /// 受け手（`input::handle_keydown` / `group_focus::handle_keydown`）は本物の
    /// `GetKeyState(VK_SHIFT)` を読む。スレッドが生まれた瞬間に机上で押されていた修飾キーを
    /// 引き継ぐと ↑↓ が範囲選択になり端で回らないので、送る直前に下ろす（#2690）。
    fn press(view: &ItemListView, vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) {
        unsafe {
            crate::presentation::key_state_test_support::release_modifier_keys();
            SendMessageW(
                view.handle,
                WM_KEYDOWN,
                Some(WPARAM(vk.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    /// 実キー経路で Shift+キーを 1 打する（修飾キーは Shift だけが立った状態で送る）。
    fn press_with_shift(
        view: &ItemListView,
        vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
    ) {
        unsafe {
            crate::presentation::key_state_test_support::hold_shift();
            SendMessageW(
                view.handle,
                WM_KEYDOWN,
                Some(WPARAM(vk.0 as usize)),
                Some(LPARAM(0)),
            );
            crate::presentation::key_state_test_support::release_modifier_keys();
        }
    }

    fn current_of(view: &ItemListView) -> Option<usize> {
        unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current())
    }

    /// 詳細表示（グループ無し）で、実キーの ↑↓ が端で回る（有効時）／止まる（無効時）。
    /// `apply_nav` の `wrap_target` 呼び出しや `handle_keydown` の `wrap` 引数の配線を外すと落ちる。
    /// Shift+↑ が回らないことは `real_shift_up_does_not_wrap_at_the_edge_in_details_view` で固定する。
    #[test]
    fn real_up_down_keys_wrap_at_the_edges_in_details_view() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];

        {
            let _guard = input::CursorWrapGuard::set(true);
            let (host, view) = wrap_test_view(&names, None, false);
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(0);
            press(&view, VK_UP);
            assert_eq!(
                current_of(&view),
                Some(4),
                "wrap 有効: 先頭の ↑ が末尾へ回らない"
            );
            press(&view, VK_DOWN);
            assert_eq!(
                current_of(&view),
                Some(0),
                "wrap 有効: 末尾の ↓ が先頭へ回らない"
            );
            press(&view, VK_DOWN);
            assert_eq!(current_of(&view), Some(1), "途中の ↓ が 1 行進まない");
            unsafe {
                let _ = DestroyWindow(host);
            }
        }
        {
            let _guard = input::CursorWrapGuard::set(false);
            let (host, view) = wrap_test_view(&names, None, false);
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(0);
            press(&view, VK_UP);
            assert_eq!(current_of(&view), Some(0), "wrap 無効: 先頭の ↑ で動いた");
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(4);
            press(&view, VK_DOWN);
            assert_eq!(current_of(&view), Some(4), "wrap 無効: 末尾の ↓ で動いた");
            unsafe {
                let _ = DestroyWindow(host);
            }
        }
    }

    /// 詳細表示で、端ループが有効でも実キーの Shift+↑ / Shift+↓ は端で回らない（範囲選択のまま
    /// 端に留まる）。`input::handle_keydown` が
    /// `GetKeyState(VK_SHIFT)` を読まずに `false` を渡すと落ちる（`wrap_target` の純関数テストでは
    /// 届かない配線）。
    #[test]
    fn real_shift_up_does_not_wrap_at_the_edge_in_details_view() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(&["a.txt", "b.txt", "c.txt"], None, false);
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press_with_shift(&view, VK_UP);
        assert_eq!(current_of(&view), Some(0), "先頭の Shift+↑ が末尾へ回った");
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(2);
        press_with_shift(&view, VK_DOWN);
        assert_eq!(current_of(&view), Some(2), "末尾の Shift+↓ が先頭へ回った");
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// グループ表示のグリッドで、先頭アイテムの ↑ は見出しへ乗り（アイテムへは回らない）、
    /// 見出しからのさらなる ↑ で末尾アイテムへ回り、末尾の ↓ で先頭アイテムへ回る。
    /// `apply_nav` で grid_group 分岐と `wrap_target` の順を入れ替える・`grid_group_nav` の
    /// 端で回さない・`group_focus::handle_keydown` の `wrap_keep` を外す、のどれでも落ちる。
    #[test]
    fn real_up_down_keys_wrap_through_headers_in_grouped_grid() {
        use crate::presentation::itemviews::item_list_view::group_focus::{FocusSpot, spot};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(
            &["a1.txt", "a2.txt", "b1.txt", "b2.txt"],
            Some(ViewMode::Grid),
            true,
        );
        let focus_spot =
            |view: &ItemListView| spot(unsafe { state_mut(view.handle) }.expect("状態"));
        assert!(
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .layouter
                .group_layout()
                .is_some(),
            "前提: グループ表示になっていない"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);

        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "先頭アイテムの ↑ は先頭の見出しへ乗る（アイテムへ回らない）"
        );
        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(3),
            "見出し上の ↑ が末尾アイテムへ回らない"
        );
        press(&view, VK_DOWN);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(0),
            "末尾アイテムの ↓ が先頭アイテムへ回らない"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// グループ表示のグリッドで、端ループが有効でも実キーの Shift+↑ / Shift+↓ は回らない。
    /// アイテム上のキーは `input::handle_keydown`（`grid_group_nav`）が、見出し上のキーは
    /// `group_focus::handle_keydown`（`wrap_keep`）が Shift を読む。前者が `false` を渡すと先頭の
    /// Shift+↑ が見出しへ乗り、後者が `false` を渡すと見出し上の Shift+↑ が末尾へ回って落ちる。
    #[test]
    fn real_shift_up_down_keys_do_not_wrap_in_grouped_grid() {
        use crate::presentation::itemviews::item_list_view::group_focus::{FocusSpot, spot};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(
            &["a1.txt", "a2.txt", "b1.txt", "b2.txt"],
            Some(ViewMode::Grid),
            true,
        );
        let focus_spot =
            |view: &ItemListView| spot(unsafe { state_mut(view.handle) }.expect("状態"));
        assert!(
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .layouter
                .group_layout()
                .is_some(),
            "前提: グループ表示になっていない"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press_with_shift(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(0),
            "先頭アイテムの Shift+↑ が見出しへ乗った／回った"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(3);
        press_with_shift(&view, VK_DOWN);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(3),
            "末尾アイテムの Shift+↓ が先頭へ回った"
        );
        // 見出しへは先頭アイテムから Shift 無しの ↑ で乗る（見出しのフォーカスは
        // `select_single` では外れないので、見出し上の確認は最後に置く）。
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "前提: 見出しへ乗る"
        );
        press_with_shift(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "見出し上の Shift+↑ が末尾アイテムへ回った"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// ドラッグ開始の門番（#656）が拒む種類と、ピン行の例外（#1899）。
    ///
    /// ドライブルートとクラウドサービスのルートは**ピン留めできる**（`is_real_location` が
    /// 弾くのはセクション見出しだけ）。この 2 つを転送元の禁止条件のまま扱うと、
    /// `WM_LBUTTONDOWN` が `try_begin_external_drag` へ到達せず「ピンにはできるのに並べ替え
    /// だけできない行」が残る——並べ替えの実装が全部正しくても、入口が無い（PR#1903 レビュー
    /// P2）。
    ///
    /// 例外にするのは**掴めるようにするところまで**で、転送元になれないことは変えない。
    /// 呼び出し側は同じ述語をもう一度引いて、真なら OLE ドラッグ（`CF_HDROP`）を作らず手動
    /// 内部 D&D へ直行させる——載せてしまうと、ドライブルートのピンが「`C:\` のドラッグ」と
    /// して外へ出て、別ボリュームへ落とすとドライブ丸ごとのコピーになる。
    #[test]
    fn drive_and_service_roots_are_undraggable_sources_but_still_grabbable_as_pins() {
        use std::path::Path;

        // ここに書くのは**ツリーのピンノードが実際に持つ `FileItem.path`**（`add_pin_to_tree` が
        // 載せる `VirtualPath::to_path_buf()`）で、正規 URL ではない。その差が効く——GD / Box は
        // `to_path_buf()` が**セグメントの ID だけ**を返す（`virtual_path.rs` の `GoogleDrive` /
        // `Box` 分岐）ので、サービスルートをピン留めしても `root` / `0` という相対パスになり、
        // 合成コンテナともドライブルートとも判定されず**元から掴めていた**。掴めなかったのは
        // ドライブルートと、疑似パスを `Physical` で持つ SharePoint / OneDrive のルート・
        // サイト・プレースホルダーだけ。
        //
        // (パス, 転送元にできないか, 通常行で掴めないか, ピン行で掴めないか, ピン行で OLE を
        //  避けるか, 説明)。期待値は式から導かず 1 つずつ書く。
        let cases: &[(&str, bool, bool, bool, bool, &str)] = &[
            ("C:\\", true, true, false, true, "ドライブルート"),
            (
                "sharepoint-root://",
                true,
                true,
                false,
                true,
                "SharePoint のサービスルート（合成コンテナ）",
            ),
            (
                "onedrive-personal://",
                true,
                true,
                false,
                true,
                "OneDrive のプレースホルダー（合成コンテナ）",
            ),
            (
                "root",
                false,
                false,
                false,
                false,
                "Google Drive のルート（ID へ潰れるので元から掴めていた）",
            ),
            (
                "C:\\Users\\foo",
                false,
                false,
                false,
                false,
                "実フォルダー（ピンでも従来どおり OLE ドラッグ）",
            ),
            (
                "C:\\Users\\foo\\a.txt",
                false,
                false,
                false,
                false,
                "実ファイル",
            ),
        ];

        for (path, undraggable, blocked_plain, blocked_pin, record_only, why) in cases {
            let p = Path::new(path);
            assert_eq!(
                undraggable_source(p),
                *undraggable,
                "転送元にできないか: {why}"
            );
            assert_eq!(
                blocks_drag_start(p, false),
                *blocked_plain,
                "通常行のドラッグ開始を止めるか: {why}"
            );
            assert_eq!(
                blocks_drag_start(p, true),
                *blocked_pin,
                "ピン行のドラッグ開始を止めるか: {why}"
            );
            assert_eq!(
                record_only_drag(p, true),
                *record_only,
                "ピン行で OLE を避けるか: {why}"
            );
            // 通常行は今までどおり OLE を試す（ピン行の例外がここへ漏れていない）。
            assert!(!record_only_drag(p, false), "通常行は OLE を試す: {why}");
        }
    }

    /// 無効化のテストで使うクライアント幅。**列の合計幅より広い**値にしてあり、その差が
    /// 交互行色（#1430）の帯が列より右へ露出する幅＝#1933 で揃えた差になる。
    const CLIENT_WIDTH: i32 = 900;

    /// 交互行色（#1430）の帯の色。値そのものには意味が無く、`Some` かどうかだけを見る。
    const STRIPE: COLORREF = COLORREF(0x0000_0010);

    /// 詳細表示の `Layouter`（列 4 本・行高 20・ヘッダー 24）。
    fn detail_layouter() -> Layouter {
        let mut l = Layouter::new(build_metrics(96, false, None));
        l.set_item_count(50);
        l.set_viewport_height(224);
        l
    }

    /// テスト用のラベル行高（96 DPI・タイプランプ Body 14px の実測値）。
    ///
    /// 幾何の算術だけを見るテストは実フォントに依存させず、この値を明示して渡す。**実測と
    /// 描画の一致**（この高さの枠に単一行のラベルが収まること）は実フォントを使う
    /// `renderer::tests` 側が守る。
    const TEST_LABEL_LINE_HEIGHT: i32 = 19;

    /// グリッド表示の `Layouter`（列を持たない。セル幾何は `GridMetrics` が担う）。
    fn grid_layouter() -> Layouter {
        let mut l = Layouter::new(build_grid_metrics(
            96,
            IconSize::default(),
            TEST_LABEL_LINE_HEIGHT,
        ));
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(grid_metrics(
            96,
            IconSize::default(),
            TEST_LABEL_LINE_HEIGHT,
        ));
        l.set_item_count(50);
        l.set_viewport_width(400);
        l.set_viewport_height(400);
        l
    }

    #[test]
    fn the_invalid_rect_of_a_row_spans_every_column() {
        let l = detail_layouter();
        let r = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, None, CLIENT_WIDTH)
            .expect("行 1 は可視");
        assert_eq!(r.left, 0);
        assert_eq!(r.right, l.total_columns_width(), "全列を覆うこと");
        assert_eq!(r.top, HEADER_HEIGHT + ROW_HEIGHT);
        assert_eq!(r.bottom, HEADER_HEIGHT + ROW_HEIGHT * 2);
    }

    /// #1933: 交互行色（#1430）の帯はクライアント幅いっぱいなので、**無効化もその幅**。
    ///
    /// 塗る幅（`renderer::draw_rows`）・判定する幅（`renderer::item_touches`）と同じ
    /// `renderer::item_extent_rect` を通すことでこれが揃う。ここだけ列の合計幅で止めると、
    /// 帯の側の見た目が 1 行単位で変わるもの（行ごとのタグ色帯・罫線）を足したときに
    /// **列より右だけが静かに更新されなくなる**——`InvalidateRect` は狭い矩形を黙って受ける。
    #[test]
    fn a_striped_row_is_invalidated_across_the_client_width() {
        let l = detail_layouter();
        assert!(
            l.total_columns_width() < CLIENT_WIDTH,
            "列の合計幅がクライアントより狭い前提（この差が #1933 の穴）"
        );

        let striped = item_invalid_rect(
            ViewMode::List,
            &l,
            HEADER_HEIGHT,
            1,
            Some(STRIPE),
            CLIENT_WIDTH,
        )
        .expect("行 1 は可視");
        assert_eq!(striped.left, 0);
        assert_eq!(striped.right, CLIENT_WIDTH, "帯と同じ幅で無効化すること");
        assert_eq!(
            (striped.top, striped.bottom),
            (HEADER_HEIGHT + ROW_HEIGHT, HEADER_HEIGHT + ROW_HEIGHT * 2),
            "縦は動かさない"
        );

        // 帯オフ（オプトインの既定）では #1430 以前の幾何のまま。
        let plain = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, None, CLIENT_WIDTH)
            .expect("行 1 は可視");
        assert_eq!(plain.right, l.total_columns_width(), "帯オフで広げている");

        // 横スクロールぶんで列がクライアントより広いときは狭めない。
        let narrow = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, Some(STRIPE), 10)
            .expect("行 1 は可視");
        assert_eq!(narrow.right, l.total_columns_width(), "列より狭めている");

        // ツリーは帯を敷かないモード（`renderer::view_stripe_color`）。塗り色が立っていても
        // 広げない——判断は `item_invalid_rect` の中にあるので、ここで解決せずに渡して検査する。
        let tree = item_invalid_rect(
            ViewMode::Tree,
            &l,
            HEADER_HEIGHT,
            1,
            Some(STRIPE),
            CLIENT_WIDTH,
        )
        .expect("行 1 は可視");
        assert_eq!(tree.right, l.total_columns_width(), "ツリーで広げている");
    }

    /// #1933: グリッドは帯を敷かないので、**ビューの塗り色が立っていても**セルの幾何のまま。
    /// セルは隙間なく並ぶので、広げると 1 セルの無効化がその行のセル全部を巻き込む。
    ///
    /// 帯を敷くモードかの解決は `item_invalid_rect` の中（`renderer::view_stripe_color`）に
    /// あるので、ここは解決前の `alternating_fill` を素で渡して**この関数自身**を検査する。
    #[test]
    fn a_grid_cell_is_never_widened_to_the_client_width() {
        let l = grid_layouter();
        let cell = l.cell_rect(3).expect("セル 3 は可視");
        let r = item_invalid_rect(ViewMode::Grid, &l, 0, 3, Some(STRIPE), CLIENT_WIDTH)
            .expect("セル 3 は可視");
        assert_eq!(r.left, cell.x);
        assert_eq!(r.right, cell.x + cell.width);
        assert!(r.right < CLIENT_WIDTH, "セルはクライアント幅へ広げない");
    }

    #[test]
    fn the_invalid_rect_of_a_row_starts_below_the_column_header() {
        // 先頭行の上端はヘッダーの下端。ヘッダーの下へ潜り込んだぶんは隠れている。
        let l = detail_layouter();
        let r = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 0, None, CLIENT_WIDTH)
            .expect("行 0 は可視");
        assert_eq!(r.top, HEADER_HEIGHT);
    }

    /// グリッドの項目は行ではなくセル。**行の矩形を流用すると幅が 0 になり**、
    /// `InvalidateRect` は空矩形を黙って無視して再描画が起きない（#682 で発見）。
    #[test]
    fn the_invalid_rect_of_a_grid_cell_is_the_cell_not_the_row() {
        let l = grid_layouter();
        // 前提: 行の矩形は幅 0（列を 1 本も持たないため）。取り違えても None にはならない。
        assert_eq!(
            l.row_rect(3).expect("行モデルは位置を返し続ける").width,
            0,
            "この 0 が空矩形の正体"
        );

        let r =
            item_invalid_rect(ViewMode::Grid, &l, 0, 3, None, CLIENT_WIDTH).expect("セル 3 は可視");
        let cell = l.cell_rect(3).expect("セル 3 は可視");
        assert_eq!(r.left, cell.x);
        assert_eq!(r.right, cell.x + cell.width);
        assert_eq!(r.top, cell.y);
        assert_eq!(r.bottom, cell.y + cell.height);
        assert!(r.right > r.left, "面積を持つこと");
    }

    #[test]
    fn an_out_of_range_item_has_no_invalid_rect() {
        assert_eq!(
            item_invalid_rect(
                ViewMode::List,
                &detail_layouter(),
                HEADER_HEIGHT,
                999,
                None,
                CLIENT_WIDTH
            ),
            None
        );
        assert_eq!(
            item_invalid_rect(ViewMode::Grid, &grid_layouter(), 0, 999, None, CLIENT_WIDTH),
            None
        );
    }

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
        let name_w = columns::default_width(columns::NAME);
        assert_eq!(m96.columns[0].width, name_w);

        let m144 = build_metrics(144, false, None); // 150%
        assert_eq!(m144.row_height, ROW_HEIGHT * 144 / 96);
        assert_eq!(m144.columns[0].width, name_w * 144 / 96);
    }

    #[test]
    fn size_column_is_right_aligned() {
        let m = build_metrics(96, false, None);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert!(!m.columns[0].right_aligned);
        assert_eq!(m.columns[1].column, columns::SIZE);
        assert!(m.columns[1].right_aligned);
    }

    #[test]
    fn tree_metrics_have_no_header_and_single_name_column() {
        let m = build_tree_metrics(96);
        assert_eq!(m.header_height, 0);
        assert_eq!(m.row_height, ROW_HEIGHT);
        assert_eq!(m.indent_per_level, INDENT_PER_LEVEL);
        assert_eq!(m.columns.len(), 1);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert!(!m.columns[0].right_aligned);
    }

    #[test]
    fn build_metrics_for_selects_mode() {
        assert_eq!(
            build_metrics_for(
                ViewMode::List,
                96,
                false,
                None,
                IconSize::Medium,
                TEST_LABEL_LINE_HEIGHT
            )
            .columns
            .len(),
            4
        );
        assert_eq!(
            build_metrics_for(
                ViewMode::Tree,
                96,
                false,
                None,
                IconSize::Medium,
                TEST_LABEL_LINE_HEIGHT
            )
            .header_height,
            0
        );
    }

    /// 中サイズのセル寸法（枠 96・幅 120）と、その内訳（#883 / #1624）。
    ///
    /// 幅は #535 当時のハードコード値と一致する。高さはラベル 1 行ぶんを実測値から積むので
    /// 定数にはならない——余白の合計だけをここで固定し、余白定数を触ったときに既定の見た目が
    /// 黙って動くのを防ぐ。
    #[test]
    fn medium_icon_size_keeps_the_original_grid_cell_geometry() {
        assert_eq!(IconSize::Medium.thumb_px(), 96);
        assert_eq!(IconSize::Medium.cell_width(), 120);
        // 上 8 ＋ 枠 96 ＋ 間隔 4 ＋ ラベル 1 行 ＋ 下 6。
        assert_eq!(
            IconSize::Medium.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
            114 + TEST_LABEL_LINE_HEIGHT
        );
    }

    /// セル高がラベルの行高へ 1:1 で追随する（#1624）。
    ///
    /// ここが定数（旧 `GRID_LABEL_HEIGHT = 34`）に戻ると、タイプランプやユーザー指定フォントで
    /// 行高が変わったときに枠が足りず、ラベルが下端で縦に切られる。**行高を動かした差分が
    /// そのままセル高の差分になる**ことを見るので、「34 を 38 に書き換える」類の固定値化では
    /// 通らない。DPI 側は余白だけがスケールし、実測値（すでに実 px）は倍にならない。
    #[test]
    fn grid_cell_height_follows_the_measured_line_height() {
        for size in IconSize::ALL {
            let base = size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT);
            assert_eq!(
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT + 7),
                base + 7,
                "{size:?}: 行高の増分がセル高に乗っていない"
            );
            // 144 DPI: 余白と枠は 1.5 倍、ラベルは実測値そのまま。
            let padding_96 = base - TEST_LABEL_LINE_HEIGHT;
            assert_eq!(
                size.cell_height_px(144, 28),
                padding_96 * 3 / 2 + 28,
                "{size:?}: 実測の行高を DPI で二重にスケールしている"
            );
        }
    }

    /// `IconSize::ALL` と `Ladder::STEPS` が **全 variant を漏れなく**並べている（#883）。
    ///
    /// どちらも手書きの配列なので、段を足したときに片方だけ更新すると静かに壊れる:
    /// `ALL` から漏れた段は `from_config_str` が解決できず（設定に書いても既定へ落ちる）、
    /// `STEPS` から漏れた段は `shifted` の `position` が外れて**詳細段へ飛ぶ**。列挙漏れは
    /// コンパイルエラーにならないので、下の網羅 match を経由して検出する（#712 の型）。
    #[test]
    fn every_icon_size_variant_is_listed_in_all_and_in_the_ladder() {
        for size in IconSize::ALL {
            // variant が増えたらここがコンパイルエラーになり、配列の更新漏れに気付ける。
            let expected_ladder = match size {
                IconSize::Medium => Ladder::Grid(IconSize::Medium),
                IconSize::Large => Ladder::Grid(IconSize::Large),
                IconSize::ExtraLarge => Ladder::Grid(IconSize::ExtraLarge),
            };
            assert!(
                Ladder::STEPS.contains(&expected_ladder),
                "{size:?} が Ladder::STEPS に無い（shifted が詳細段へ飛ぶ）"
            );
        }
        assert_eq!(
            Ladder::STEPS.len(),
            IconSize::ALL.len() + 1,
            "梯子は詳細段 1 つ＋全アイコンサイズ段"
        );
        // 逆向き: STEPS のグリッド段はすべて ALL に居る。
        for step in Ladder::STEPS {
            if let Ladder::Grid(size) = step {
                assert!(
                    IconSize::ALL.contains(&size),
                    "{size:?} が IconSize::ALL に無い"
                );
            }
        }
    }

    /// 段が大きくなるほど枠もセルも単調に大きくなる（#883）。
    #[test]
    fn icon_size_steps_grow_monotonically() {
        let sizes: Vec<i32> = IconSize::ALL.iter().map(|s| s.thumb_px()).collect();
        assert_eq!(sizes, vec![96, 144, 192]);
        for pair in IconSize::ALL.windows(2) {
            assert!(pair[0].cell_width() < pair[1].cell_width(), "{pair:?}");
            assert!(
                pair[0].cell_height_px(96, TEST_LABEL_LINE_HEIGHT)
                    < pair[1].cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{pair:?}"
            );
        }
    }

    /// config 文字列との相互変換が全段で往復し、未知の値は `None`（#883）。
    /// 未知値を既定以外へ落とすと、設定ファイルの打ち間違いが黙って別サイズになる。
    #[test]
    fn icon_size_config_strings_round_trip_and_reject_unknown() {
        for size in IconSize::ALL {
            assert_eq!(IconSize::from_config_str(size.as_config_str()), Some(size));
        }
        for unknown in ["", "small", "MEDIUM", "extra large", "96"] {
            assert_eq!(IconSize::from_config_str(unknown), None, "{unknown}");
        }
    }

    /// Ctrl+ホイールの段は 詳細 → 中 → 大 → 特大 の一直線で、両端ではクランプする（#883）。
    /// 巡回させると、特大からもう一段回したつもりが詳細へ落ちる。
    #[test]
    fn display_ladder_walks_details_to_extra_large_and_clamps() {
        let start = Ladder::of(ViewMode::List, IconSize::Medium).expect("詳細は梯子に載る");
        assert_eq!(start, Ladder::Details);
        // 上へ 1 段ずつ。
        let up1 = start.shifted(1);
        let up2 = up1.shifted(1);
        let up3 = up2.shifted(1);
        assert_eq!(up1, Ladder::Grid(IconSize::Medium));
        assert_eq!(up2, Ladder::Grid(IconSize::Large));
        assert_eq!(up3, Ladder::Grid(IconSize::ExtraLarge));
        // 両端でクランプ（＝同じ段が返るので呼び出し側は no-op と判定できる）。
        assert_eq!(up3.shifted(1), up3);
        assert_eq!(Ladder::Details.shifted(-1), Ladder::Details);
        // 下りも同じ並びを逆に辿る。
        assert_eq!(up3.shifted(-1), up2);
        assert_eq!(up1.shifted(-1), Ladder::Details);
    }

    /// ツリー（左ペイン）は段を持たない（#883）。ここが `Some` だと、ツリー上の Ctrl+ホイールが
    /// コンテンツ用の表示モード切替を起こす。
    #[test]
    fn display_ladder_excludes_the_tree_mode() {
        assert_eq!(Ladder::of(ViewMode::Tree, IconSize::Large), None);
        assert_eq!(
            Ladder::of(ViewMode::Grid, IconSize::Large),
            Some(Ladder::Grid(IconSize::Large))
        );
    }

    /// 詳細段まで下げてもアイコンサイズは失われず、上げ直すと元の段へ戻る（#883）。
    /// ここで既定へ丸めると、特大で見ていたフォルダーが 1 往復で中サイズになる。
    #[test]
    fn dropping_to_details_keeps_the_previous_icon_size() {
        let at_xl = Ladder::Grid(IconSize::ExtraLarge);
        let details = at_xl.shifted(-3);
        assert_eq!(details, Ladder::Details);
        assert_eq!(
            details.icon_size(IconSize::ExtraLarge),
            IconSize::ExtraLarge
        );
        assert_eq!(details.view_mode(), ViewMode::List);
    }

    /// グリッドの `LayoutMetrics` / `GridMetrics` が段に追従する（#883）。幾何を作る 2 経路が
    /// 別々の段を見ると、セルの当たり判定と描画がずれる。
    #[test]
    fn grid_metrics_follow_the_icon_size() {
        for size in IconSize::ALL {
            let g = grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT);
            assert_eq!(g.cell_width, size.cell_width(), "{size:?}");
            assert_eq!(
                g.cell_height,
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{size:?}"
            );
            // 行高（ホイールのフォールバック用）はセル高に一致する。
            assert_eq!(
                build_grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT).row_height,
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{size:?}"
            );
            // ラベルの行高も 2 経路で同じ値を見る（片方だけ旧値を見ると当たり判定がずれる）。
            assert_eq!(
                grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT + 5).cell_height,
                g.cell_height + 5,
                "{size:?}: GridMetrics が行高に追随していない"
            );
        }
        // DPI スケールも段に比例する（200% で倍）。
        assert_eq!(
            grid_metrics(192, IconSize::Large, TEST_LABEL_LINE_HEIGHT).cell_width,
            IconSize::Large.cell_width() * 2
        );
    }

    #[test]
    fn build_metrics_appends_location_column_when_requested() {
        // 検索結果表示（#653）: 場所列を末尾（更新日時の後）に追加する。
        let m = build_metrics(96, true, None);
        assert_eq!(m.columns.len(), 5);
        assert_eq!(m.columns[3].column, columns::MODIFIED);
        assert_eq!(m.columns[4].column, columns::LOCATION);
        assert!(!m.columns[4].right_aligned);
        // 場所列なしは従来どおり 4 列。
        assert_eq!(build_metrics(96, false, None).columns.len(), 4);
    }

    #[test]
    fn build_metrics_filters_to_visible_columns() {
        // #836: 可視集合で基本列を取捨する。Name/Modified のみ指定 → 正準順で 2 列。
        let m = build_metrics(96, false, Some(&[columns::MODIFIED, columns::NAME]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, columns::NAME, "Name は先頭・正準順");
        assert_eq!(m.columns[1].column, columns::MODIFIED);
    }

    #[test]
    fn build_metrics_forces_name_column_even_if_omitted() {
        // Name を含まない集合でも Name は必須で残る（列ゼロを防ぐ）。
        let m = build_metrics(96, false, Some(&[columns::SIZE]));
        assert_eq!(m.columns[0].column, columns::NAME);
        assert_eq!(m.columns[1].column, columns::SIZE);
        assert_eq!(m.columns.len(), 2);
        // 空集合でも最低 Name 1 列。
        let empty = build_metrics(96, false, Some(&[]));
        assert_eq!(empty.columns.len(), 1);
        assert_eq!(empty.columns[0].column, columns::NAME);
    }

    #[test]
    fn build_metrics_visible_columns_keeps_location_when_searching() {
        // 可視集合（Name のみ）でも検索の場所列（#653）は別軸として末尾に付く。
        let m = build_metrics(96, true, Some(&[columns::NAME]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert_eq!(m.columns[1].column, columns::LOCATION);
    }

    #[test]
    fn normalize_visible_columns_dedups_and_orders() {
        // 重複除去・正準順・Location 除外・Name 必須。
        assert_eq!(
            normalize_visible_columns(Some(&[
                columns::MODIFIED,
                columns::MODIFIED,
                columns::NAME,
                columns::LOCATION,
            ])),
            vec![columns::NAME, columns::MODIFIED],
        );
    }

    /// 未設定（`None`）は既定表示の列であって「トグル可能な列すべて」ではない（#1105）。
    /// ここを取り違えると、既定非表示にしたはずの「状態」列が全フォルダーで出てしまい、
    /// 可視アイテムごとのシェル I/O が常時走る。
    #[test]
    fn normalize_visible_columns_defaults_exclude_status() {
        assert_eq!(normalize_visible_columns(None), default_visible_columns());
        assert!(!normalize_visible_columns(None).contains(&columns::STATUS));
        assert!(base_columns().contains(&columns::STATUS));
    }

    /// 既定非表示の列もユーザーが選べば正準順の位置に出る（#1105）。`None` の既定集合を
    /// 走査元に使うと、選んでも一生出てこない。
    #[test]
    fn normalize_visible_columns_accepts_non_default_columns() {
        assert_eq!(
            normalize_visible_columns(Some(&[columns::STATUS, columns::SIZE])),
            vec![columns::NAME, columns::SIZE, columns::STATUS],
        );
    }

    /// サイドテーブルに載せた値は列種別に関わらず勝つ（#1105 / #39）。「状態」列は解決値、
    /// サイズ列はフォルダーサイズ計算が求めた値で、どちらも行データからは出せない。
    #[test]
    fn effective_cell_text_prefers_the_side_table_for_any_column() {
        let roles = crate::application::item_model::ItemRoles {
            name: "sub".into(),
            size_text: " <dir>".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([
            (
                (7usize, columns::STATUS),
                CellOverride {
                    text: "オンライン時に使用可能".to_string(),
                    stale: false,
                },
            ),
            // フォルダーサイズ計算（#39）が求めた値。行データは ` <dir>` のままなので、
            // ここが行データ優先だと計算結果は一生表示されない。
            (
                (7usize, columns::SIZE),
                CellOverride {
                    text: "999".to_string(),
                    stale: false,
                },
            ),
        ]);
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::STATUS, &roles),
            "オンライン時に使用可能"
        );
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::SIZE, &roles),
            "999"
        );
    }

    /// 上書きが無い従来列は行データから引く（#39 で上書きを許した後も既定は変わらない）。
    /// 別の行（安定 ID 違い）の上書きに引きずられないことも押さえる。
    #[test]
    fn effective_cell_text_falls_back_to_row_data_without_an_override() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([(
            (7usize, columns::SIZE),
            CellOverride {
                text: "999".to_string(),
                stale: false,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, Some(8), columns::SIZE, &roles),
            "1,234",
            "別の行の上書きを引いてはならない"
        );
        assert_eq!(
            effective_cell_text(&HashMap::new(), Some(7), columns::SIZE, &roles),
            "1,234"
        );
    }

    /// 未解決（エントリ無し）と安定 ID を引けないビューは空セル（#1105）。仮の文字列を出すと
    /// 「同期していない」と読めてしまうため、解決前は無表示にする。
    #[test]
    fn effective_cell_text_is_blank_until_resolved() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            ..Default::default()
        };
        let empty: HashMap<(usize, ColumnId), CellOverride> = HashMap::new();
        assert_eq!(
            effective_cell_text(&empty, Some(7), columns::STATUS, &roles),
            ""
        );
        let overrides = HashMap::from([(
            (7usize, columns::STATUS),
            CellOverride {
                text: "x".to_string(),
                stale: false,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, None, columns::STATUS, &roles),
            ""
        );
    }

    /// キャッシュ由来（`stale: true`）の上書きも文字列としては普通に勝つ——`stale` は描画色
    /// だけに効き、`effective_cell_text` の返す文字列そのものは変えない。薄い色でも文字は
    /// 正しく見えないと意味が無い。
    #[test]
    fn effective_cell_text_returns_stale_text_normally() {
        let roles = crate::application::item_model::ItemRoles {
            name: "sub".into(),
            size_text: " <dir>".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([(
            (7usize, columns::SIZE),
            CellOverride {
                text: "≈999".to_string(),
                stale: true,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::SIZE, &roles),
            "≈999"
        );
        assert!(is_cell_override_stale(&overrides, Some(7), columns::SIZE));
        assert!(
            !is_cell_override_stale(&overrides, Some(7), columns::STATUS),
            "別の列は stale であってはならない"
        );
        assert!(
            !is_cell_override_stale(&HashMap::new(), Some(7), columns::SIZE),
            "上書きが無ければ stale ではない"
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
            (columns::NAME, 320),
            (columns::SIZE, 5), // 最小幅未満 → COL_MIN_WIDTH へクランプ
        ]);
        apply_width_overrides(&mut cols, &overrides, 144);
        assert_eq!(cols[0].width, 320 * 144 / 96); // name（論理320→device）
        assert_eq!(cols[1].width, COL_MIN_WIDTH * 144 / 96); // size クランプ後
        // 未指定列（type/modified）は既定のまま（DPI スケール済み・レジストリ既定幅）。
        assert_eq!(
            cols[2].width,
            columns::default_width(columns::TYPE) * 144 / 96
        );
        assert_eq!(
            cols[3].width,
            columns::default_width(columns::MODIFIED) * 144 / 96
        );
    }

    /// 名前列の下限は他の列より広く、保存値がそれを割っていれば引き上げる（#1911）。
    ///
    /// 名前列を [`COL_MIN_WIDTH`] まで縮めた config は**この修正より前に実際に保存できた**ので、
    /// 復元経路（`apply_saved_column_widths` → ここ）が入口として残る。
    #[test]
    fn apply_width_overrides_raises_the_name_column_to_its_own_minimum() {
        // 期待値は `col_min_width` から引かず**実測の内訳で書く**（引くと、下限の実装ごと
        // 壊れても等式が付いてきて緑のままになる）。96: 4+41+40 / 144: 4+55+60。
        for (dpi, expected) in [(96u32, 85), (144u32, 119)] {
            let mut cols = build_metrics(dpi, false, None).columns;
            let overrides = HashMap::from([(columns::NAME, COL_MIN_WIDTH), (columns::SIZE, 5)]);
            apply_width_overrides(&mut cols, &overrides, dpi);
            assert_eq!(
                cols[0].width, expected,
                "dpi={dpi}: 名前列が汎用の下限のまま残った"
            );
            // 他の列は従来どおり COL_MIN_WIDTH（名前列だけを特別扱いしている）。
            assert_eq!(cols[1].width, COL_MIN_WIDTH * dpi as i32 / 96);
        }
    }

    /// 列ごとの下限（#1911）。名前列だけが固定分＋最小テキスト幅ぶん広い。
    #[test]
    fn col_min_width_is_wider_for_the_name_column() {
        // 96 DPI: 4(padding) + 41(checkbox/icon まわりの固定分) + 40(最小テキスト幅)。
        assert_eq!(col_min_width(columns::NAME, 96), 85);
        assert_eq!(col_min_width(columns::SIZE, 96), COL_MIN_WIDTH);
        // 144 DPI: 固定分は DPI に比例しない CELL_PADDING を含むので単純な 1.5 倍にはならない。
        assert_eq!(col_min_width(columns::NAME, 144), 4 + 55 + 60);
        assert_eq!(col_min_width(columns::SIZE, 144), COL_MIN_WIDTH * 144 / 96);
        // どの列・どの DPI でも 1px 以上（`clamp_width` の min > max パニックを避ける前提）。
        for dpi in [96u32, 120, 144, 192] {
            for col in [columns::NAME, columns::SIZE, columns::MODIFIED] {
                assert!(col_min_width(col, dpi) >= 1, "col={col:?} dpi={dpi}");
            }
        }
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
        let name_w = columns::default_width(columns::NAME);
        let size_w = columns::default_width(columns::SIZE);
        assert_eq!(logical_width(name_w * 144 / 96, 144), name_w);
        assert_eq!(logical_width(size_w * 144 / 96, 144), size_w);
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
            icon: IconRef::default(),
            is_dir: false,
            level: 0,
            expandable: false,
            expanded: false,
            ..Default::default()
        };
        assert_eq!(cell_text(columns::NAME, &roles), "a.txt");
        assert_eq!(cell_text(columns::SIZE, &roles), "1,234");
        assert_eq!(cell_text(columns::TYPE, &roles), "TXT");
        assert_eq!(cell_text(columns::MODIFIED, &roles), "2026/05/30 12:00");
        assert_eq!(cell_text(columns::LOCATION, &roles), "reports\\2024");
    }

    /// #1987: 名前列だけ双方向制御文字を開く。他の列は素通り。
    ///
    /// 他の列まで通すと「場所」列（検索結果の相対パス）や非同期解決の値まで書き換わる。
    /// 反転の被害を受けるのは**拡張子を持つ名前**で、そこだけを狙って開く。
    #[test]
    fn only_the_name_column_opens_bidi_controls() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            location_text: "reports\u{202E}\\2024".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(columns::NAME, &roles), "photo<U+202E>gnp.exe");
        assert_eq!(
            cell_text(columns::LOCATION, &roles),
            "reports\u{202E}\\2024"
        );
    }

    /// #1987: 描く側（`draw_name_text` / グリッドのラベル）と測る側（`autofit`）が
    /// **同じ綴り**を見ていること。
    ///
    /// 両方とも [`display_name`] を通す形にしてあるが、`effective_cell_text` は列幅の
    /// オートフィットが 1 周して集める口でもある。ここが素の名前を返すと、開いたぶん広がった
    /// 文字列に列幅が足りず、名前の末尾——**本当の拡張子**——が `DT_END_ELLIPSIS` に食われる。
    #[test]
    fn the_width_measured_matches_the_name_drawn() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            ..Default::default()
        };
        let no_overrides = HashMap::new();
        let drawn = display_name(&roles);
        let measured = effective_cell_text(&no_overrides, Some(1), columns::NAME, &roles);
        assert_eq!(drawn, measured);
        assert!(drawn.len() > roles.name.len(), "開いたぶん長くなっていない");
    }

    /// #1987: 無害化するのは**表示だけ**で、`ItemRoles::name` はそのまま残る。
    ///
    /// ここが崩れると F2（`inline_edit` は `roles.name` を `EDIT` の初期値と
    /// `state.inline.original` にする）で開いた名前をそのまま確定した瞬間に、ファイルが
    /// `photo<U+202E>gnp.exe` という**実在しない綴りの別名**になる。
    #[test]
    fn display_name_never_writes_back_into_the_roles() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            ..Default::default()
        };
        let shown = display_name(&roles).into_owned();
        assert_ne!(shown, roles.name);
        assert_eq!(roles.name, "photo\u{202E}gnp.exe", "実名が書き換わっている");
    }

    /// #1987: グループ見出しも名前由来なので開く。
    ///
    /// 頭文字グループ（`SortRole::Name`）は制御文字が `is_alphanumeric` に当たらず記号
    /// バケット（ラベル無し）へ落ちるので出てこないが、**種別グループのラベルは拡張子
    /// そのもの**で、`a.tx\u{202E}t` のような名前がそのまま見出しへ届く。
    #[test]
    fn group_headers_open_bidi_controls() {
        let span = GroupSpan {
            key: crate::application::item_model::GroupKey {
                order: 1,
                text: String::new(),
            },
            label: "tx\u{202E}t".to_string(),
            total: 1,
            collapsed: false,
        };
        assert!(
            group_header_text(&span).starts_with("tx<U+202E>t"),
            "{}",
            group_header_text(&span)
        );
    }

    #[test]
    fn effective_icon_prefers_override() {
        let mut overrides = HashMap::new();
        let placeholder = IconRef::plain(7);
        // 未解決はモデルの仮アイコンを使う（仮アイコンはオーバーレイを持たない）。
        assert_eq!(effective_icon(&overrides, 3, placeholder), placeholder);
        // 解決済みは override を使う。シェルのオーバーレイ索引（#898）も一緒に運ばれる。
        let resolved = IconRef {
            index: 42,
            overlay: 2,
        };
        overrides.insert(3, resolved);
        assert_eq!(effective_icon(&overrides, 3, placeholder), resolved);
        // 別 index には影響しない。
        assert_eq!(effective_icon(&overrides, 4, placeholder), placeholder);
    }

    #[test]
    fn wheel_scrolls_up_on_positive_delta() {
        // 奥へ 1 ノッチ（+120）→ 上方向＝オフセット減。
        assert_eq!(wheel_offset_delta(120, 20), -(20 * WHEEL_ROWS_PER_NOTCH));
        // 手前へ 1 ノッチ（-120）→ 下方向＝オフセット増。
        assert_eq!(wheel_offset_delta(-120, 20), 20 * WHEEL_ROWS_PER_NOTCH);
    }

    /// ツリーの修飾キークリック（#1468）が「どこで開くか」へ落ちる対応。
    ///
    /// `wnd_proc` の中では測れない（メッセージを組み立ててウィンドウへ流す必要がある）ため、
    /// 押下状態 → 意図の写像だけを純関数として切り出してある。**両方向を測る**——`Ctrl` と
    /// `Alt` が入れ替わっていないこと、修飾キー無しで横取りしないこと、曖昧な組み合わせで
    /// どちらかに倒れないこと。
    #[test]
    fn modifier_click_maps_ctrl_to_the_other_pane_and_alt_to_a_new_tab() {
        assert_eq!(
            modifier_click_action(true, false),
            Some(ModifierClickAction::OtherPane),
            "Ctrl 単独はもう一方のペイン"
        );
        assert_eq!(
            modifier_click_action(false, true),
            Some(ModifierClickAction::BackgroundTab),
            "Alt 単独はバックグラウンドの新規タブ"
        );
    }

    /// 修飾キーが無い／曖昧なときは横取りしない。ここが `Some` になると、ただのクリックが
    /// ナビゲートせず選択も動かない（＝ツリーが反応しなくなる）。
    #[test]
    fn modifier_click_does_not_hijack_a_plain_or_ambiguous_click() {
        assert_eq!(modifier_click_action(false, false), None, "修飾キー無し");
        assert_eq!(
            modifier_click_action(true, true),
            None,
            "Ctrl と Alt の同時押しはどちらにも倒さない"
        );
    }

    /// #1978: `set_model` は**新しいモデル**で `Layouter` を組み直す。
    ///
    /// `Layouter` の件数とグループ構成は「描く行・スクロール範囲・当たり判定」の単一の材料で、
    /// [`sync_model_layout`] は引数ではなく `state.model` を読む。差し替えより前に同期すると
    /// 入るのは 1 世代前の件数で、`set_model` の中でそれを直す経路は無い——`WM_SIZE` も
    /// `update_scrollbar` も `ensure_visible` も件数を触らないので、次に誰かがモデルを触るまで
    /// 旧件数のまま残る。実アプリで数字が合って見えるのは**ストリーミング列挙（#533）に限った
    /// 偶然の収束**——同じ列挙で `set_model` が 2 回呼ばれ、2 回目（完了時）が 1 回目（初回
    /// バッチ）のモデル＝同じ件数を読むだけ。2 回目が無い単発の差し替え（非アクティブタブへの
    /// 反映など）では、読むのは**遷移元フォルダー**のモデルになる。
    ///
    /// **件数が増える向きを必ず測る。** 減る向き（100 → 3 件）は「多めに描こうとする」だけで
    /// 行が消えないため見落としやすいが、増える向き（3 → 50 件）では **50 件のうち 3 行しか
    /// 到達できない**（実測: `content_height` が 3 行ぶんの 90px のまま）。
    ///
    /// 実ウィンドウで測るのは、スクロール範囲が `update_scrollbar` → `SetScrollInfo` という
    /// 本番の経路を通ってはじめて外から読めるため。
    #[test]
    fn set_model_lays_out_the_new_model_not_the_previous_one() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetScrollInfo, SB_VERT, SCROLLINFO, SIF_RANGE,
            WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::{PCWSTR, w};

        let items = |n: usize| -> Vec<FileItem> {
            (0..n)
                .map(|i| {
                    FileItem::new(
                        format!("item{i:04}"),
                        PathBuf::from(format!(r"C:\item{i:04}")),
                        FileType::File,
                        0,
                        None,
                        0,
                    )
                })
                .collect()
        };

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // ビューは 800x600 で作られる。全モニターの外へ置いて実機の表示を邪魔しない。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                1000,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        // スクロール範囲（`update_scrollbar` が入れた `Layouter::content_height`）と可視範囲。
        let probe = || {
            let mut si = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE,
                ..Default::default()
            };
            let _ = unsafe { GetScrollInfo(view.handle, SB_VERT, &mut si) };
            (si.nMax, view.viewport_range().end)
        };

        // 1 行ぶんの高さ（DPI で変わる）。**`Layouter` ではなく `LayoutMetrics` から採る**——
        // 「1 件のモデルを入れて測る」と、旧モデル基準で組む実装では 0 になり、以降の比較が
        // すべて `0 == 0` で通ってしまう。
        let row_h = {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.metrics.row_height
        };

        view.set_model(Box::new(FileItemModel::new(items(100))));
        let (range_100, _) = probe();
        // 件数が減る向き。
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (range_3, visible_3) = probe();
        // 件数が増える向き（旧件数のままだと 3 行しか到達できない）。
        view.set_model(Box::new(FileItemModel::new(items(50))));
        let (range_50, visible_50) = probe();

        // **件数が同じでもグループ行構成（#880）は 1 世代ずれる。** 見出し行は可視 index 空間を
        // 変えるので、ここが旧モデル由来のままだと「クリックした行と選択される行が 1 つずれる」。
        // 行数の比較だけでは、件数を先に入れてグループ構成だけ後追いになる形を素通りさせる。
        let grouped = || {
            let mut model = FileItemModel::new(vec![
                FileItem::new(
                    "alpha.txt".to_string(),
                    PathBuf::from(r"C:\alpha.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
                FileItem::new(
                    "bravo.txt".to_string(),
                    PathBuf::from(r"C:\bravo.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
                FileItem::new(
                    "charlie.txt".to_string(),
                    PathBuf::from(r"C:\charlie.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
            ]);
            // 頭文字バケット（#880）なので 3 件が 3 グループへ分かれる＝見出し 3 行。
            model.set_group_role(Some(SortRole::Name));
            model
        };
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (flat_3, _) = probe();
        view.set_model(Box::new(grouped()));
        let (grouped_3, _) = probe();
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (flat_again, _) = probe();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(row_h > 0, "前提が崩れている: `LayoutMetrics` の行高が 0");
        assert_eq!(
            range_100,
            100 * row_h,
            "1 件目の一覧の件数が残っている（新しいモデルで組み直していない、#1978）"
        );
        assert_eq!(
            range_3,
            3 * row_h,
            "100 件ぶんのスクロール範囲が残っている（#1978）"
        );
        assert_eq!(
            visible_3, 3,
            "可視範囲が旧件数基準のまま＝当たり判定が実在しない行を返す（#1978）"
        );
        assert_eq!(
            range_50,
            50 * row_h,
            "3 件ぶんのスクロール範囲しか無い＝50 件のうち 3 行にしか到達できない（#1978）"
        );
        assert!(
            visible_50 > 3,
            "可視範囲が 3 件のままで、増えた行が 1 つも描かれない（#1978）: end={visible_50}"
        );
        assert_eq!(
            flat_3,
            3 * row_h,
            "前提が崩れている: グループ無しの 3 件が 3 行ぶんになっていない"
        );
        assert!(
            grouped_3 > flat_3,
            "グループ見出し 3 行が入っていない＝旧モデルの行構成のまま（#1978）: grouped={grouped_3} flat={flat_3}"
        );
        assert_eq!(
            flat_again, flat_3,
            "グループ無しへ戻したのに見出し行が残っている（#1978）"
        );
    }
}
