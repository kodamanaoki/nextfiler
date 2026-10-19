//! プレビュー描画ホスト（#795 Phase B）。
//!
//! 「解決済みのプレビュー内容（画像/テキスト/メタ）をホスト子ウィンドウへ描画する」ことだけを
//! 担う自己完結コンポーネント。内容の生成（WIC デコード等）は
//! [`crate::application::preview`] / [`crate::infrastructure::preview_resolver`] が非同期で行い、
//! ここへは UI スレッドが解決済みの [`PreviewContent`] を [`PreviewHost::set_content`] で渡す。
//!
//! サイドペイン（#796）が埋め込んで使う土台。呼び出し側から
//! 配置矩形（[`PreviewHost::set_bounds`]）と表示/非表示（[`PreviewHost::set_visible`]）を受け取り、
//! 自前の子ウィンドウ（`WM_PAINT`）で描画する（`toast_notification` と同じ所有ウィンドウ方式）。
//!
//! # 入力を受ける器としての側面（#1362）
//!
//! #1361 まで、このホストは `WM_PAINT` だけを持つ表示専用の窓だった。#1362 で本文内検索・
//! テキストの選択コピー・画像ズームを載せるにあたり、次の 3 つが加わっている。
//!
//! - **本文は読み取り専用の EDIT 子**（[`text_body`]）へ載せる。選択・`Ctrl+C`・スクロールは
//!   Win32 の実装をそのまま使い、自前の行レイアウトは持たない。矩形（ブロック）選択（#2003）は
//!   `text_body` がサブクラスで載せ、このホストは私有メッセージ（[`NFPV_CLEAR_BLOCK`] /
//!   [`NFPV_BLOCK_STEP`]）と [`PreviewHost::copy_text_selection`] でそれへ配線するだけ。矩形のコピーは `Ctrl+C` も
//!   右クリックも `IDM_PREVIEW_COPY_TEXT` のコマンド 1 本に合流する（失敗のトーストを
//!   1 か所で出すため。ホストは `WindowState` を持たないのでここからは出せない）。
//! - **検索の帯**（[`find_bar`]）がペイン下端に出る。照合そのものは [`search`] の純関数。
//! - **画像の倍率とパン**（[`image_view`]）をホストの状態として持ち、`WM_PAINT` は毎回そこから
//!   転送先矩形を引く。
//!
//! キーの振り分けは `KeyEventFilter` 側（`ActiveControl::Preview` / `PreviewFind`）で行い、
//! ここへは [`NFPV_OPEN_FIND`] などの私有メッセージで届く。ホストは `WindowState` を持たない
//! ので、検索は本文とこの窓の中だけで完結する。

use crate::application::preview::PreviewBitmap;
use crate::domain::config::SidePaneTab;
use crate::presentation::theme::ColorTokens;
use crate::presentation::theme::typography::TextStyle;
use std::sync::Once;

mod accessible;
pub mod block_selection;
pub mod find_bar;
pub mod handler_session;
pub mod image_view;
pub mod info_view;
pub mod orientation;
pub mod search;
pub mod text_body;

use find_bar::{FindBar, FindStatus};
use image_view::ImageView;
pub use info_view::{InfoTag, InfoTagSection, InfoView};
use orientation::Orientation;
use text_body::TextBody;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DIBSECTION, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER, DeleteDC,
    DeleteObject, EndPaint, FF_MODERN, FIXED_PITCH, FW_NORMAL, FillRect, FrameRect, GetObjectW,
    HALFTONE, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, IntersectClipRect, InvalidateRect,
    OUT_TT_PRECIS, PAINTSTRUCT, RGBQUAD, RestoreDC, SaveDC, SelectObject, SetBkColor, SetBkMode,
    SetStretchBltMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, OBJID_CLIENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE, GA_ROOT,
    GA_ROOTOWNER, GWLP_USERDATA, GetAncestor, GetClientRect, GetParent, GetWindowLongPtrW,
    IDC_ARROW, KillTimer, LoadCursorW, MSG, MoveWindow, PostMessageW, RegisterClassW, SW_HIDE,
    SW_SHOW, SendMessageW, SetTimer, SetWindowLongPtrW, ShowWindow, WHEEL_DELTA, WM_CAPTURECHANGED,
    WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETOBJECT,
    WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

/// 本文内検索の帯を開く（`/`）。`KeyEventFilter` の `PreviewKeyHandler` が送る。
pub const NFPV_OPEN_FIND: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x120;
/// 検索の帯を閉じて本文へフォーカスを戻す（`Esc`）。
pub const NFPV_CLOSE_FIND: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x121;
/// 次の候補へ（`Enter`）。
pub const NFPV_FIND_NEXT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x122;
/// 前の候補へ（`Shift+Enter`）。
pub const NFPV_FIND_PREV: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x123;
/// 語が変わったので照合し直す。`EN_CHANGE` を受けたホストが**自分へ投函する**（再入を切るため。
/// 直に処理すると `set_content` の `&mut HostState` と重なる）。
const NFPV_FIND_REQUERY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x124;
/// 本文をすべて選ぶ（`Ctrl+A`）。**読み取り専用の EDIT は `Ctrl+A` を実装していない**ため、
/// 既定処理に任せず `PreviewKeyHandler` から明示的に送る。
pub const NFPV_SELECT_ALL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x125;
/// 画像の向き・倍率を変える（#1488）。`wparam` に [`ImageOp`] を載せる。
///
/// キーのレーン（`PreviewKeyHandler`）はホストの `HWND` しか持たないのでこれを送り、
/// コマンドのレーンは [`PreviewHost::apply_image_op`] を直に呼ぶ。**どちらも
/// [`apply_image_op`] の 1 関数へ落ちる**（合流点をここ 1 つに保つ）。
pub const NFPV_IMAGE_OP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x126;
/// 矩形選択（#2003）を捨てる（`Esc`、帯が閉じている／無いときだけ）。
///
/// 矩形の**コピー**には私有メッセージを持たない。`Ctrl+C` はキーのレーンが
/// `IDM_PREVIEW_COPY_TEXT` の `WM_COMMAND` へ変えてメインウィンドウへ送り、右クリックと
/// 同じ `PreviewController::copy_text` に落とす——失敗を利用者に伝えるトーストはそちらに
/// しか出せない（ホストは `WindowState` を持たない）。
pub const NFPV_CLEAR_BLOCK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x127;
/// 矩形選択の対角をキーボードで 1 歩動かす（#2050、`Alt+Shift+矢印/Home/End`）。`wparam` に
/// [`block_selection::BlockStep`] を載せる。矩形が無ければキャレットを anchor にして始める。
/// テキストを映していないときは何もしない。
pub const NFPV_BLOCK_STEP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x128;
/// 詳細タブのタグのチップの選択を 1 歩動かす（#2611、`←` `→` `Home` `End`）。`wparam` に
/// [`info_view::ChipStep`] を載せる。
pub const NFPV_CHIP_STEP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12A;
/// 選んでいるチップを押す（#2611、`Enter`）。タグを開く／「＋」のポップアップ。マウスと同じ
/// `post_info_pane_chip` へ合流する。
pub const NFPV_CHIP_ACTIVATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12B;
/// 選んでいるチップの「×」を押す（#2611、`Delete`）。「×」の無いチップでは何もしない。
pub const NFPV_CHIP_REMOVE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12C;

/// 画像プレビューへ掛ける操作（#1488）。
///
/// 向きを変える 4 つと倍率を決める 2 つを 1 つの語彙にまとめてある。入口（キー・メニュー・
/// コマンドパレット）が増えても、増えるのはここへ値を渡す経路だけで、適用する側は
/// [`apply_image_op`] のままになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOp {
    /// 反時計回りへ 90 度。
    RotateLeft,
    /// 時計回りへ 90 度。
    RotateRight,
    /// 左右反転。
    FlipHorizontal,
    /// 上下反転。
    FlipVertical,
    /// 等倍（100%）で表示する。
    ActualSize,
    /// 枠へ収まるフィット表示へ戻す。
    Fit,
}

impl ImageOp {
    /// `wparam` へ載せる順（[`Self::from_wparam`] と対）。**並べ替えると私有メッセージの
    /// 意味が変わる**ので、足すときは末尾へ足す。
    const ALL: [ImageOp; 6] = [
        ImageOp::RotateLeft,
        ImageOp::RotateRight,
        ImageOp::FlipHorizontal,
        ImageOp::FlipVertical,
        ImageOp::ActualSize,
        ImageOp::Fit,
    ];

    /// [`NFPV_IMAGE_OP`] の `wparam` へ載せる。
    pub fn to_wparam(self) -> WPARAM {
        WPARAM(Self::ALL.iter().position(|&o| o == self).unwrap_or(0))
    }

    /// [`NFPV_IMAGE_OP`] の `wparam` から戻す。範囲外は `None`（知らない値では何もしない）。
    pub fn from_wparam(wparam: WPARAM) -> Option<Self> {
        Self::ALL.get(wparam.0).copied()
    }

    /// この操作が並べ替えた DIB を作り直すか（＝画像 1 枚ぶんの走査が走るか）。
    ///
    /// 呼び出し側（`PreviewController::image_op`）が砂時計を出すかの判断に使う。倍率だけの
    /// 操作は状態を 1 つ書き換えるだけなので偽。
    pub fn rebuilds_bitmap(self) -> bool {
        self.changes_orientation()
    }

    /// 向きを変える操作か（＝並べ替えた DIB を作り直す必要があるか）。
    ///
    /// 作り直しは画像 1 枚を 3 回走査するので、呼び出し側はこれを見て砂時計を出す
    /// （[`Self::rebuilds_bitmap`] は同じ判定の公開名）。
    fn changes_orientation(self) -> bool {
        matches!(
            self,
            ImageOp::RotateLeft
                | ImageOp::RotateRight
                | ImageOp::FlipHorizontal
                | ImageOp::FlipVertical
        )
    }
}

/// プレビューペイン内のフォーカス位置（#1362）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFocus {
    /// ホスト自身、または本文の EDIT。
    Body,
    /// 検索バーの入力欄（開いている間だけ）。
    Find,
}

/// [`PreviewHost::copy_text_selection`] の結果（#1362/#2003）。
///
/// 「載らなかった」を 2 つに分けるのは、呼び出し側（`PreviewController::copy_text`）が
/// 原因ごとに違う文言を出すため。コマンドは `enabled: always` なので、画像や PDF を映して
/// いる間にもコマンドパレットから届く——そこで「テキストを選択してください」と言われても
/// 選ぶテキストが無い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTextOutcome {
    /// クリップボードへ載った（矩形か線形のどちらか）。
    Copied,
    /// テキストを映していない（画像・PDF・メタ表示・ホスト未生成）。
    NotText,
    /// テキストは映しているが、矩形も線形も選択が無い。
    NoSelection,
    /// 矩形選択の中身をクリップボードへ載せるのに失敗した。
    Failed,
}

/// 本文の EDIT 子（[`text_body`]）のコントロール ID。
const ID_TEXT_BODY: i32 = 1;
/// 検索バーの入力欄（[`find_bar`]）のコントロール ID。
const ID_FIND_INPUT: i32 = 2;

/// 内容周りの余白（96 DPI 論理ピクセル）。
const PADDING: i32 = 12;
/// メタ表示のアイコン一辺（論理ピクセル）。
const META_ICON_SIZE: i32 = 48;

/// プレースホルダー描画の配色（`COLORREF` = 0x00BBGGRR）。
///
/// [`ColorTokens`] からの薄い導出ビュー。生成時に [`PreviewHost::create`] へ渡し、以降の変更は
/// `LayoutController::apply_theme_all` が [`PreviewHost::apply_theme`] へ配る（#1109）。
///
/// ハイコントラストでの特別扱いは持たない。ここには角丸・Mica・hover といった装飾も、色でしか
/// 区別できない多値（トーストの種別 4 色 #1108 のような）も無く、地／線／文字の 3 要素だけなので
/// トークンの素直な写しで成立する。
#[derive(Clone, Copy)]
pub struct PreviewColors {
    /// ペイン全体の地。
    pub bg: COLORREF,
    /// 本文テキスト（テキストプレビュー・メタのタイトル・詳細の値）。
    pub text: COLORREF,
    /// 補助テキスト（中央メッセージ・メタの情報行・詳細のラベル）。
    pub muted: COLORREF,
    /// 左端の区切り線と、詳細ストリップ上辺の区切り線。
    pub border: COLORREF,
    /// 検索で一致が無いことを示す文字色（#1362）。
    ///
    /// 件数（`3 / 17`）と同じ淡色にすると「0 件」を見落とすため、警告色を別に持つ。
    /// ハイコントラストでは系統色がすべて同じ値へ潰れるが、そこは**文言**（「見つかりません」）が
    /// 区別を担うので色に頼らない（#905）。
    pub warning: COLORREF,
    /// 暗色テーマか。
    ///
    /// 面と文字はここまでの 4 色で足りるが、**子コントロール（本文の EDIT・検索の入力欄）の
    /// スクロールバーと枠は `WM_CTLCOLOREDIT` では変えられない**——非クライアント側なので
    /// `SetWindowTheme` を明暗で切り替える必要がある（#1362）。色から明暗を推し量ると、
    /// ハイコントラストの白地/黒地で判定がぶれるので、導出元から明示的に運ぶ。
    pub dark: bool,
}

impl PreviewColors {
    /// カラートークンからプレビューの配色を導出する。
    ///
    /// `dark` は [`ColorTokens`] が持たない（トークンは色の集合で、モードは
    /// [`Theme`](crate::presentation::theme::Theme) 側の情報）ため、呼び出し側が現在の
    /// テーマモードから渡す。
    pub fn from_tokens(tokens: &ColorTokens, dark: bool) -> Self {
        Self {
            dark,
            // 一覧本体と同じコンテンツレイヤーの面。両者は下の `border` の 1px 線で分かれる。
            bg: tokens.layer_fill_default,
            text: tokens.text_primary,
            muted: tokens.text_secondary,
            // 線は `bg` と同じレイヤー色の上に引くので、地（base）へ合成した
            // `control_stroke_default` ではなくレイヤーへ合成したこちらを使う（面に沈まない）。
            border: tokens.control_stroke_on_layer,
            warning: tokens.system_fill_caution,
        }
    }
}

/// 描画ヘルパー間で持ち回す描画コンテキスト。配色と DPI は必ず対で要るため 1 つにまとめる
/// （個別に渡すと `draw_meta` が clippy の引数上限を超える）。
struct PaintCtx<'a> {
    colors: &'a PreviewColors,
    dpi: u32,
}

static PREVIEW_CLASS_ONCE: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("NextFilerPreviewHost");

/// ホストへ描画する解決済みプレビュー内容。i18n・整形は呼び出し側（コントローラー）が済ませ、
/// ここには表示可能な文字列/ハンドルだけを渡す（コンポーネントを i18n 非依存に保つ）。
pub enum PreviewContent {
    /// 中央に淡色で表示する短いメッセージ（未選択・読み込み中・エラー等）。
    Message(String),
    /// ネイティブデコード済み画像（所有 DIB）。アスペクト維持で中央に合成描画する。
    Image(Box<dyn PreviewBitmap>),
    /// テキスト/コード本文（デコード済み）。等幅で左上から描画する。
    Text(String),
    /// フォールバックのメタ表示。`icon_path` があればシステムアイコンを描く（ローカル実ファイルのみ）。
    Meta {
        icon_path: Option<std::path::PathBuf>,
        title: String,
        lines: Vec<String>,
    },
    /// OS の IPreviewHandler でホストする（PDF 等、#849）。`set_content` が専用のワーカー
    /// スレッドで COM ハンドラーを生成させ、**完了を待たずに** `loading` を出しておく（#1363）。
    /// 生成に失敗したら `fallback`、締切までに応答が無ければ `unresponsive_fallback` へ落とす。
    Handler {
        /// プレビューハンドラーの CLSID（`GUID` を `u128` で表現）。
        clsid: u128,
        /// ハンドラーへ渡す実ファイルパス（ローカルは元パス、仮想は一時ファイル）。
        file_path: std::path::PathBuf,
        /// 仮想ファイルの一時ディレクトリ guard。ワーカーへ渡し、ハンドラーを片付けた後に落ちる。
        tempdir: Option<tempfile::TempDir>,
        /// 生成を待つ間に出す文言。
        loading: String,
        /// ホスティング失敗時に表示するフォールバック内容（`Meta`）。
        fallback: Box<PreviewContent>,
        /// ハンドラーが応答しなかったときに表示するフォールバック内容（`Meta`、#1363）。
        unresponsive_fallback: Box<PreviewContent>,
    },
}

/// ワーカースレッドでホスト中の IPreviewHandler（PDF 等）への取っ手（#1363）。
///
/// ハンドラー本体と holder 窓はワーカーが所有し、ここは命令を投函するだけ。drop すると
/// ワーカーへ `Unload` を投函して holder を隠す（待たない）。
struct HostedHandler {
    session: handler_session::HandlerSession,
    /// 生成に失敗したときに出す内容。
    fallback: Option<Box<PreviewContent>>,
    /// 応答しなかったときに出す内容。
    unresponsive_fallback: Option<Box<PreviewContent>>,
    /// 生成が済んで holder を見せたか。見せる前は自前描画（「読み込み中」）を続ける。
    shown: bool,
}

/// 単一ファイル選択時に内容プレビューと併記する詳細情報（#796）。i18n 済みの文字列だけを持ち、
/// ホストは受け取ったラベル/値をそのまま二列描画する（コンポーネントを i18n 非依存に保つ）。
///
/// `Some` のとき、ホストは下部に固定高の詳細ストリップを確保し、上部の内容プレビューと
/// 区切り線で分けて描画する。複数選択ダイジェスト・フォルダー情報など詳細を持たない状態では
/// `None` にし、内容領域がペイン全体を使う。
pub struct PreviewDetails {
    /// 見出し（ファイル名）。1 行・末尾省略で描く。
    pub title: String,
    /// 情報行（ラベル, 値）の並び。種類/サイズ/更新日時/属性など。
    pub rows: Vec<(String, String)>,
}

/// DPI に追従する 2 本のフォント。所有と解放をこの型 1 つに閉じ込める（#1126）。
///
/// DPI 変更のたびに作り直すため、解放漏れがそのまま GDI リークになる。差し替えは
/// [`HostFonts::update_dpi`] が `*self = …` で行い、旧ハンドルの `DeleteObject` は
/// この型の `Drop` **1 箇所だけ**が担う（生成側に解放を書かない）。
struct HostFonts {
    /// テキスト描画用の等幅フォント。生成失敗時は `None`（システム既定にフォールバック）。
    mono: Option<HFONT>,
    /// 詳細情報の見出し/ラベル/値に使う UI フォント（#796）。生成失敗時は `None`。
    ui: Option<HFONT>,
    /// 選択中のタブ見出しに使う SemiBold の UI フォント（#1507）。生成失敗時は `None`
    /// （そのときも下線が選択を示す）。
    ui_bold: Option<HFONT>,
}

impl HostFonts {
    fn for_dpi(dpi: u32) -> Self {
        Self {
            mono: create_mono_font(dpi),
            ui: create_ui_font(dpi, TextStyle::Body),
            ui_bold: create_ui_font(dpi, TextStyle::BodyStrong),
        }
    }

    /// 新しい DPI で 2 本とも作り直す。旧ハンドルは差し替えで drop され解放される。
    fn update_dpi(&mut self, dpi: u32) {
        *self = Self::for_dpi(dpi);
    }
}

impl Drop for HostFonts {
    fn drop(&mut self) {
        for font in [self.mono.take(), self.ui.take(), self.ui_bold.take()]
            .into_iter()
            .flatten()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
}

/// `WM_CTLCOLOREDIT` が返す背景ブラシ（#1362）。
///
/// 返したブラシは EDIT が塗り終わるまで生きていなければならないので、`WM_CTLCOLOREDIT` の
/// 中で作って返す（＝解放できない）わけにはいかない。テーマごとに 1 本だけ持ち、差し替えは
/// `*self = …` で行って旧ハンドルの `DeleteObject` は [`Drop`] **1 箇所**に閉じる
/// （[`HostFonts`] と同じ型）。
struct BgBrush(HBRUSH);

impl BgBrush {
    fn new(color: COLORREF) -> Self {
        Self(unsafe { CreateSolidBrush(color) })
    }
}

impl Drop for BgBrush {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる（`set_content` と
/// `WM_PAINT`・`WM_SIZE` は同一スレッドで直列）。
struct HostState {
    content: PreviewContent,
    /// ホスト中の IPreviewHandler。生成中・表示中は `Some`。内容差し替え時に drop（＝Unload の
    /// 投函）する。
    active_handler: Option<HostedHandler>,
    /// ハンドラー生成の締切と、応答しなかったハンドラーの隔離（#1363）。
    handler_sessions: handler_session::SessionTable,
    /// 同じハンドラーの生成が上限まで走っていたので保留した、いま映すべき要求（#2482）。
    /// 先行が決着したら [`resume_pending`] が始めるか、隔離されていればフォールバックへ落とす。
    pending_handler: Option<PendingHandler>,
    /// 締切の見回りタイマーを張っているか（[`arm_watch`]）。
    watch_armed: bool,
    /// 見回りタイマーを張った回数（張り直しを検出するテスト用）。
    #[cfg(test)]
    watch_arm_count: u32,
    /// 単一ファイル選択時の詳細情報（#796）。`None` のときは詳細ストリップを描かない。
    details: Option<PreviewDetails>,
    /// 本文（等幅）と詳細（UI）のフォント。`dpi` と対で更新する（#1126）。
    fonts: HostFonts,
    /// 現在のテーマから導出した配色（#1109）。`WM_PAINT` はウィンドウが所有するこの状態から
    /// 読むため、`PreviewHost` 側ではなくここに置く。
    colors: PreviewColors,
    dpi: u32,
    /// 本文を載せる読み取り専用の EDIT（#1362）。生成に失敗した場合のみ `None`。
    text_body: Option<TextBody>,
    /// 本文内検索の帯（#1362）。生成に失敗した場合のみ `None`。
    find: Option<FindBar>,
    /// 検索用に開いた本文の表（#2002）。**帯を開いている間だけ持つ。**
    ///
    /// 表は本文 1 文字あたり 8 バイト（`char` 4B + `u32` 4B）を食うので、1 バイト文字ばかりの
    /// 本文では素の 8 倍になる——全文を読み込んだ 8MiB のログなら 64MB。検索していない間まで
    /// 抱えないよう、開くとき（`open_find`）に組み、閉じるとき（`close_find`）・内容が変わる
    /// とき（`set_content`）・**ペインを閉じるとき**（`release_search_index`）に捨てる。
    find_index: Option<search::BodyIndex>,
    /// 子コントロールの背景ブラシ（`WM_CTLCOLOR*` が返す）。配色差し替えで作り直す。
    field_brush: BgBrush,
    /// 画像の倍率とパン（#1362）。内容の差し替えごとにフィットへ戻す。
    image: ImageView,
    /// 画像のドラッグパン中の直前カーソル位置（クライアント座標）。`None` はドラッグしていない。
    pan_anchor: Option<(i32, i32)>,
    /// 画像の向き（#1488）。内容の差し替えごとに元へ戻す。
    orientation: Orientation,
    /// [`Self::orientation`] へ並べ替えた DIB。**向きが恒等のあいだは `None`** で、そのときは
    /// 元の [`PreviewContent::Image`] をそのまま描く（1 枚ぶんのメモリを持たない）。
    rotated: Option<OwnedDib>,
    /// 映しているタブ（#1507）。`Details` の間は内容（画像・本文・ハンドラー）を描かず、
    /// [`Self::info`] を描く。正本は `LayoutState::side_pane_tab` で、ここは
    /// [`PreviewHost::set_tab`] で受け取った写し。
    tab: SidePaneTab,
    /// 詳細タブに描く内容（#1507）。i18n 済みの文字列だけを持つ。
    info: Option<InfoView>,
    /// キーで選んでいるチップの位置（#2611。[`info_view::chip_stops`] の添字）。使うたびに
    /// 停止点の数へ丸める。タブを切り替えると 0 へ戻り、`set_info` では保つ（タグを外した後は
    /// 同じ位置＝次のチップへ枠が残る）。
    chip_focus: usize,
    /// タブ見出しの文言（詳細, プレビュー）。ホストは i18n 非依存なので呼び出し側が渡す。
    tab_labels: (String, String),
    /// 支援技術へ前回通知した時点の署名（#2612）。変化があったときだけ WinEvent を送る。
    last_a11y: crate::presentation::accessibility::bar::BarSignature,
    /// 主窓の右ドックに敷かれているか（#1443）。偽＝フローティングの別窓
    /// （[`super::preview_window`]）の中。左端の区切り線（ドックと一覧の境目）は docked の
    /// ときだけ描く。
    docked: bool,
}

/// 自前で作った DIB の所有ハンドル（#1488）。
///
/// 元画像の `HBITMAP` は `PreviewBitmap` が所有していて、こちらは**向きを変えるたびに作り直す
/// 2 枚目**なので、解放の責任がホスト側にある。`Drop` 1 か所へ寄せておけば、差し替えは
/// `state.rotated = Some(new)` の代入だけで旧ハンドルが落ちる（#1126 のフォント束と同じ型）。
struct OwnedDib {
    hbitmap: HBITMAP,
    width: i32,
    height: i32,
}

impl Drop for OwnedDib {
    fn drop(&mut self) {
        if !self.hbitmap.0.is_null() {
            // SAFETY: `CreateDIBSection` が返し、このラッパだけが持っているハンドル。
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.hbitmap.0));
            }
        }
    }
}

impl HostState {
    /// `ctl` がこのホストが作った子コントロールか（`WM_CTLCOLOR*` の振り分け）。
    fn owns_control(&self, ctl: HWND) -> bool {
        self.text_body.as_ref().is_some_and(|b| b.hwnd() == ctl)
            || self.find.as_ref().is_some_and(|f| f.input_hwnd() == ctl)
    }

    /// テキストを映しているか（検索できるか）。
    fn shows_text(&self) -> bool {
        matches!(self.content, PreviewContent::Text(_))
    }

    /// 画像を映しているか（回転・反転・倍率の操作が効くか、#1488）。
    fn shows_image(&self) -> bool {
        matches!(self.content, PreviewContent::Image(_))
    }

    /// いま描くべき画像（ハンドルと実寸）。向きを変えていれば並べ替えた DIB を返す。
    ///
    /// **描画（[`draw_image`]）と幾何（[`image_geometry`]）は必ずここから引く。** 別々に
    /// 「元か回転済みか」を判断すると、絵は回っているのにズームとパンの枠だけ元の縦横で
    /// 効く、という食い違いが出る。
    fn displayed_image(&self) -> Option<(HBITMAP, i32, i32)> {
        let PreviewContent::Image(bmp) = &self.content else {
            return None;
        };
        match self.rotated.as_ref() {
            Some(dib) => Some((dib.hbitmap, dib.width, dib.height)),
            None => Some((
                HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void),
                bmp.width(),
                bmp.height(),
            )),
        }
    }
}

impl Drop for HostState {
    fn drop(&mut self) {
        // ハンドラーを先に解放（Unload）してからフォントを片付ける（#849）。フォント自体の
        // 解放は `fonts` の drop（このあとフィールド順に走る）が担う。
        self.active_handler = None;
    }
}

/// プレビュー描画ホスト。所有する子ウィンドウ（`hwnd`）へ内容を描画する。
pub struct PreviewHost {
    hwnd: HWND,
    /// ウィンドウが所有する状態への生ポインタ（`WM_DESTROY` で解放）。UI スレッド上でのみ参照する。
    state: *mut HostState,
    visible: bool,
}

impl PreviewHost {
    /// 親ウィンドウの子として非表示で生成する。配色は呼び出し側が現在のテーマから導出して渡す
    /// （#1109。ホストは遅延生成されるため、`apply_theme` の配布だけでは初回描画に間に合わない）。
    pub fn create(parent: HWND, colors: PreviewColors) -> windows::core::Result<Self> {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) }.max(96);
        let state = Box::new(HostState {
            content: PreviewContent::Message(String::new()),
            active_handler: None,
            handler_sessions: handler_session::SessionTable::default(),
            pending_handler: None,
            watch_armed: false,
            #[cfg(test)]
            watch_arm_count: 0,
            details: None,
            fonts: HostFonts::for_dpi(dpi),
            colors,
            dpi,
            // 子は `WM_NCCREATE` の後（＝ホストの HWND が確定してから）作るので、ここでは空で置く。
            text_body: None,
            find: None,
            find_index: None,
            field_brush: BgBrush::new(colors.bg),
            image: ImageView::new(),
            pan_anchor: None,
            orientation: Orientation::IDENTITY,
            rotated: None,
            tab: SidePaneTab::Preview,
            info: None,
            chip_focus: 0,
            tab_labels: (String::new(), String::new()),
            last_a11y: crate::presentation::accessibility::bar::BarSignature::default(),
            docked: true,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: ハンドラーがホスト内へ作る子ウィンドウ領域を自前の背景描画で
                // 上書きしないようにする（PDF 等の描画とちらつきの競合を避ける）。
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )?
        };
        Self::apply_accessible_name_to(hwnd, SidePaneTab::Preview);
        // WM_NCCREATE で USERDATA にセットされた生ポインタを取り戻して保持する。
        let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState };
        // 本文の EDIT と検索の帯を作る（#1362）。どちらも非表示で始まり、内容が Text になった
        // ときとキーで開かれたときにそれぞれ現れる。
        //
        // SAFETY: `state` はウィンドウが所有する生存中の Box を指す。UI スレッド上でのみ触れる。
        if !state.is_null() {
            unsafe {
                let s = &mut *state;
                let body = TextBody::create(hwnd, ID_TEXT_BODY);
                if let Some(body) = &body {
                    body.set_font(s.fonts.mono);
                    body.apply_theme(s.colors.dark);
                }
                s.text_body = body;

                let find = FindBar::create(hwnd, ID_FIND_INPUT);
                if let Some(find) = &find {
                    find.set_font(s.fonts.ui);
                    find.apply_theme(s.colors.dark);
                }
                s.find = find;
            }
        }
        Ok(Self {
            hwnd,
            state,
            visible: false,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// 支援技術向けの名前（#802）を、映しているタブに合わせて載せる（#2618）。このクラスは
    /// ウィンドウテキストを描画しない。
    ///
    /// **生成時・タブ切替・ロケール切替（#1667）の 3 本がここを通る。** 名前が実際に変わった
    /// ときだけ `EVENT_OBJECT_NAMECHANGE` を送り、既に読み上げたペインの名前を読み直させる。
    ///
    /// ホストの状態を借用していない場所から呼ぶ（WinEvent フックはインプロセスで同期的に走り得て、
    /// その中で［詳細］の provider が状態を読み返す。`accessibility::bar::emit` と同じ理由）。
    fn apply_accessible_name_to(hwnd: HWND, tab: SidePaneTab) {
        let name = pane_accessible_name(tab);
        if crate::presentation::accessibility::accessible_name(hwnd) == name {
            return;
        }
        crate::presentation::accessibility::set_accessible_name(hwnd, &name);
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                hwnd,
                OBJID_CLIENT.0,
                CHILDID_SELF as i32,
            );
        }
        #[cfg(test)]
        NAME_CHANGES_SENT.with(|n| n.set(n.get() + 1));
    }

    /// 映しているタブ。状態が無ければ生成時の既定（`Preview`）。
    fn current_tab(&self) -> SidePaneTab {
        if self.state.is_null() {
            return SidePaneTab::Preview;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。読むだけで借用を残さない。
        unsafe { (*self.state).tab }
    }

    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。名前は映しているタブの
    /// もの（#2618）——固定のキーで載せ直すと、［詳細］表示中の言語切替で「プレビュー」へ戻る。
    ///
    /// 検索バーのプレースホルダーもロケールで変わるので同じ 1 点で載せ直す。呼び出し口を
    /// 分けると、locale_controller 側に足し忘れたときプレースホルダーだけ旧ロケールで残る。
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.hwnd, self.current_tab());
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            if let Some(find) = (*self.state).find.as_ref() {
                find.apply_cue_banner();
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// `hwnd` がこのペインのどこにフォーカスを持っているか（#1362）。ペインの外なら `None`。
    ///
    /// キーの振り分け（`KeyEventFilter`）と `Tab` 巡回の当たり判定がここを引く。**本文と検索の
    /// 入力欄を分ける**のが要点で、両者を「プレビュー」の 1 つに畳むと、検索語に `/` や英字を
    /// 打てなくなる（本文側のキーとして横取りされる）。
    pub fn focus_kind(&self, hwnd: HWND) -> Option<PreviewFocus> {
        if hwnd.is_invalid() || self.state.is_null() {
            return None;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        let state = unsafe { &*self.state };
        if state
            .find
            .as_ref()
            .is_some_and(|f| f.input_hwnd() == hwnd && f.is_open())
        {
            return Some(PreviewFocus::Find);
        }
        if hwnd == self.hwnd || state.text_body.as_ref().is_some_and(|b| b.hwnd() == hwnd) {
            return Some(PreviewFocus::Body);
        }
        None
    }

    /// 検索の帯を開く（テスト専用）。
    ///
    /// 実機の入口はキー（`/` → [`NFPV_OPEN_FIND`]）だけだが、`KeyEventFilter` の
    /// 「帯に居るときの振り分け」を固定するテストは**帯が開いた状態の実 HWND**を要る。
    #[cfg(test)]
    pub fn open_find_for_test(&mut self) {
        // SAFETY: focus_kind と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe { open_find(self.hwnd) };
    }

    /// 検索の入力欄の HWND（テスト専用）。
    #[cfg(test)]
    pub fn find_input_hwnd_for_test(&self) -> Option<HWND> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: focus_kind と同じ。
        unsafe { (*self.state).find.as_ref().map(|f| f.input_hwnd()) }
    }

    /// 本文 EDIT の HWND（テスト専用）。`KeyEventFilter` の `ActiveControl::Preview` レーンを
    /// 実 HWND で固定するテストが要る。
    #[cfg(test)]
    pub fn body_hwnd_for_test(&self) -> Option<HWND> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: focus_kind と同じ。
        unsafe { (*self.state).text_body.as_ref().map(|b| b.hwnd()) }
    }

    /// 本文のキー処理が見る状態（#1362）。ホストの外へ出すのはこの 2 つだけ。
    pub fn body_key_state(
        &self,
    ) -> crate::presentation::keyboard::handlers::preview::PreviewBodyState {
        use crate::presentation::keyboard::handlers::preview::PreviewBodyState;
        if self.state.is_null() {
            return PreviewBodyState {
                shows_text: false,
                shows_image: false,
                find_open: false,
                block_selected: false,
                chips: false,
                chip_removable: false,
                floating_window: None,
            };
        }
        // SAFETY: focus_kind と同じ（UI スレッド上で WM_PAINT と直列）。
        let state = unsafe { &*self.state };
        let (chips, chip_removable) = unsafe { chip_key_state(self.hwnd, state) };
        PreviewBodyState {
            shows_text: state.shows_text(),
            shows_image: state.shows_image(),
            find_open: state.find.as_ref().is_some_and(|f| f.is_open()),
            block_selected: state
                .text_body
                .as_ref()
                .is_some_and(|b| b.has_block_selection()),
            chips,
            chip_removable,
            floating_window: None,
        }
    }

    /// IPreviewHandler の生成を待っているか（#1363。まだ「読み込み中」を映している）。
    /// スライドショーはこの間は次へ送らない。
    pub fn is_awaiting_handler(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: state はウィンドウが所有する生存中の Box を指す（UI スレッドのみ）。
        unsafe {
            let state = &*self.state;
            // 保留中（#2482）もまだ「読み込み中」を映している。
            state.pending_handler.is_some()
                || state.active_handler.as_ref().is_some_and(|h| !h.shown)
        }
    }

    /// 画像を映しているか（#1488）。右クリックメニューの枝分かれに使う。
    pub fn shows_image(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: `body_key_state` と同じ（UI スレッド上でのみ）。
        unsafe { (*self.state).shows_image() }
    }

    /// テキストを映していて、矩形か線形のどちらかの選択があるか（#2003）。
    pub fn has_text_selection(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: `body_key_state` と同じ（UI スレッド上でのみ）。
        unsafe {
            let state = &*self.state;
            state.shows_text()
                && state
                    .text_body
                    .as_ref()
                    .is_some_and(|b| b.has_block_selection() || b.has_linear_selection())
        }
    }

    /// 本文の選択（矩形が優先、無ければ線形）をクリップボードへ載せる（#1362/#2003）。
    ///
    /// 矩形は自前で [`crate::presentation::itemviews::clipboard::set_clipboard_text`] を呼ぶので
    /// 成否を区別できるが、線形は EDIT の `WM_COPY` に委ねるため常に成功扱いになる。
    pub fn copy_text_selection(&self) -> CopyTextOutcome {
        if self.state.is_null() {
            return CopyTextOutcome::NotText;
        }
        // SAFETY: `body_key_state` と同じ（UI スレッド上でのみ）。
        unsafe {
            let state = &*self.state;
            if !state.shows_text() {
                return CopyTextOutcome::NotText;
            }
            let Some(body) = state.text_body.as_ref() else {
                return CopyTextOutcome::NotText;
            };
            if let Some(text) = body.block_text() {
                return if crate::presentation::itemviews::clipboard::set_clipboard_text(
                    self.hwnd, &text,
                ) {
                    CopyTextOutcome::Copied
                } else {
                    CopyTextOutcome::Failed
                };
            }
            if body.has_linear_selection() {
                body.copy_linear_selection();
                return CopyTextOutcome::Copied;
            }
            CopyTextOutcome::NoSelection
        }
    }

    /// 画像の向き・倍率を変える（#1488）。コマンド側（`PreviewController`）の入口。
    ///
    /// 戻り値は「適用したか」で、画像を映していなければ `false`。キー側は
    /// [`NFPV_IMAGE_OP`] を送るが、落ちる先は同じ関数。
    pub fn apply_image_op(&mut self, op: ImageOp) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: `set_content` と同じ（UI スレッド上でのみ、`WM_PAINT` と直列）。状態は
        // 自由関数側が `state_of` で取り直す——掴みの解放が `WM_CAPTURECHANGED` を同期で
        // 起こすので、借用を跨いで持てない。
        unsafe { apply_image_op(self.hwnd, op) }
    }

    /// いま映している画像を、**見えている向きのまま**複製して返す（#1488 のクリップボード用）。
    ///
    /// 返すのは `(ピクセル列, 幅, 高さ)` で、並びはトップダウン 32bpp PBGRA。
    /// 画像を映していないときは `None`。
    pub fn image_snapshot(&self) -> Option<(Vec<u32>, i32, i32)> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: 上と同じ。
        unsafe {
            let state = &*self.state;
            let (hbmp, w, h) = state.displayed_image()?;
            let pixels = read_dib_pixels(hbmp, w, h)?;
            Some((pixels, w, h))
        }
    }

    /// 親を付け替える（#1443）。主窓の右ドック（`docked = true`）とフローティングの別窓
    /// （[`super::preview_window::PreviewWindow`]）の間を行き来する。
    ///
    /// ホストは作り直さない。内容（画像の DIB・IPreviewHandler・検索の状態）を所有したまま
    /// 器だけが替わるので、付け替えの前後で同じものを映し続ける。中の IPreviewHandler の窓
    /// （別プロセスでも）は子ごと一緒に移る。配置と表示は呼び出し側が続けて行う。
    pub fn set_parent(&mut self, parent: HWND, docked: bool) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetParent(self.hwnd, Some(parent));
        }
        if !self.state.is_null() {
            // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
            unsafe { (*self.state).docked = docked };
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 配置矩形を設定する（親クライアント座標・物理ピクセル）。
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = MoveWindow(self.hwnd, x, y, width.max(0), height.max(0), true);
        }
    }

    /// 表示/非表示を切り替える。
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// テーマ変更時に配色を差し替えて再描画する（`LayoutController::apply_theme_all` から, #1109）。
    ///
    /// 自身を明示的に無効化する。`apply_theme_all` が親クライアント領域を無効化しても、子ウィンドウは
    /// 別ウィンドウなので `WM_PAINT` が来ず、次の偶発的な再描画まで旧色が残ってしまう。
    ///
    /// [`IPreviewHandler`] がホストしている実プレビュー内容（PDF 等, #849）の配色はハンドラー側の
    /// 領分で、ここでは扱わない。
    pub fn apply_theme(&mut self, colors: PreviewColors) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            state.colors = colors;
            // 子コントロールの地は `WM_CTLCOLOREDIT` がこのブラシを返して塗る。差し替えで旧ハンドルが
            // drop され解放される（#1362）。
            state.field_brush = BgBrush::new(colors.bg);
            // スクロールバーと枠は `WM_CTLCOLOREDIT` では変えられないので明暗を配り直す。
            if let Some(body) = state.text_body.as_ref() {
                body.apply_theme(colors.dark);
            }
            if let Some(find) = state.find.as_ref() {
                find.apply_theme(colors.dark);
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// DPI 変更時にスケールを差し替えて再描画する（`LayoutController::apply_theme_all` から, #1126）。
    ///
    /// `dpi` は文字サイズだけでなく、余白・メタアイコン・行高・詳細ストリップ高（＝内容領域の
    /// 下端）の算出にも入るため、追随しないとレイアウトごとずれる。フォントは新しい DPI で
    /// 作り直す（[`HostFonts::update_dpi`] が旧ハンドルを解放する）。
    ///
    /// 変化が無いときは何もしない。`apply_theme_all` は `WM_SETTINGCHANGE` / `WM_THEMECHANGED`
    /// など DPI と無関係な経路からも通るので、そのたびにフォントを作り直さない。
    pub fn update_dpi(&mut self, dpi: u32) {
        if self.state.is_null() {
            return;
        }
        // `create` と同じ下限クランプ。0 が来るとフォント高が既定サイズに落ちる。
        let dpi = dpi.max(96);
        // SAFETY: apply_theme と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            if state.dpi == dpi {
                return;
            }
            state.dpi = dpi;
            state.fonts.update_dpi(dpi);
            // 子コントロールへも新しいフォントを配る。`update_dpi` が旧ハンドルを解放したあとなので、
            // ここを飛ばすと EDIT が解放済みのフォントを掴んだままになる（#1362）。
            if let Some(body) = state.text_body.as_ref() {
                body.set_font(state.fonts.mono);
            }
            if let Some(find) = state.find.as_ref() {
                find.set_font(state.fonts.ui);
            }
            layout_children(self.hwnd, state);
            // 子ウィンドウなので親の無効化は伝播しない（#1109）。自身を明示的に無効化する。
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 描画内容を差し替えて再描画を要求する。旧内容（画像ハンドル等）はここで drop され解放される。
    ///
    /// [`PreviewContent::Handler`] を受けた場合は専用のワーカースレッドに IPreviewHandler の生成と
    /// `DoPreview` を始めさせ、**待たずに**「読み込み中」を出す（#1363）。完了は
    /// [`handler_session::NFPV_HANDLER_DONE`] で届き、失敗なら `fallback`、締切までに届かなければ
    /// `unresponsive_fallback`（どちらもメタ表示）へ落とす。
    /// いずれの内容へ切り替える場合も、まず旧ハンドラーを手放す（`Unload` を投函する）。
    pub fn set_content(&mut self, content: PreviewContent) {
        if self.state.is_null() {
            return;
        }
        // 内容が差し替わればドラッグの掴みも終わる。**捕捉の解放まで行う**——ここで印だけを
        // 消すと `WM_LBUTTONUP` の解放条件が偽になり、捕捉が残ってクリックがすべてこの窓へ
        // 吸われる（#1362 から在った穴。#1488 で `release_pan_grab` へ寄せた）。状態を握る前に
        // 済ませるのは、`ReleaseCapture` が同期で `WM_CAPTURECHANGED` を起こすため。
        // SAFETY: UI スレッド上でのみ。
        unsafe { release_pan_grab(self.hwnd) };
        // SAFETY: state はウィンドウが所有する生存中の Box を指す。UI スレッド上でのみ触れ、
        // WM_PAINT・WM_SIZE と直列するため排他は不要。
        unsafe {
            let state = &mut *self.state;
            // 内容差し替え時は必ず旧ハンドラーを手放してから進める（Drop で holder を隠し、
            // Unload をワーカーへ投函する。待たない、#1363）。
            state.handler_sessions.release_current();
            state.active_handler = None;
            state.pending_handler = None;
            // 別のファイルを映すので、前の内容に対する操作の状態は持ち越さない（#1362）。
            // 画像はフィットへ、検索は閉じて語も捨てる。
            //
            // **照合用の表も必ずここで捨てる**（#2002）。本文が入れ替わったのに前の本文の表が
            // 残っていると、検索が「いま映っていない文字列」の位置を返し、選択がまるで別の
            // 場所に付く。捨てる先は下の `find.close()` でも同じだが、内容の差し替えは帯を
            // 開いていなくても起きるのでここでも落とす。
            state.find_index = None;
            state.image.reset();
            // ドラッグの掴みは上の `release_pan_grab` が捕捉ごと落としている。
            // 向きも持ち越さない（#1488）。**並べ替えた DIB もここで必ず落とす**——次の内容が
            // 画像でなければ作り直す機会が無く、映していない絵のぶんのメモリ（元画像と同じ大きさ）
            // を抱えたままになる。
            state.orientation = Orientation::IDENTITY;
            state.rotated = None;
            // **閉じる帯にフォーカスがあったかを憶えておく。** 隠したウィンドウはフォーカスを
            // 手放すだけで誰にも渡さないので、引き取らないとキーがどこへも届かなくなる。
            // 引き取り自体は新しい内容が決まってから行う（後段の `restore_focus`）。
            let find_had_focus = state
                .find
                .as_ref()
                .is_some_and(|f| f.is_open() && GetFocus() == f.input_hwnd());
            if let Some(find) = state.find.as_mut() {
                find.close();
            }

            match content {
                PreviewContent::Handler {
                    clsid,
                    file_path,
                    tempdir,
                    loading,
                    fallback,
                    unresponsive_fallback,
                } => {
                    let host = self.hwnd;
                    state.content = start_handler(
                        host,
                        state,
                        HandlerStart {
                            clsid,
                            tempdir,
                            loading,
                            fallback,
                            unresponsive_fallback,
                        },
                        // 保留（#2482）されると後で呼ばれるので、要るものは持ち込む。
                        move |rect| {
                            Box::new(handler_session::ComLoader {
                                host: host.0 as isize,
                                clsid,
                                file_path,
                                rect,
                            })
                        },
                        std::time::Instant::now(),
                    );
                }
                // 本文は EDIT へ流し込む（#1362）。**照合対象は正規化後の 1 本**にする——
                // EDIT が持つ文字列と検索が数える文字列がずれると、選択が別の場所に付く。
                PreviewContent::Text(body) => {
                    let normalized = text_body::to_edit_text(&body);
                    if let Some(edit) = state.text_body.as_ref() {
                        edit.set_text(&normalized);
                        // 前のファイルの選択位置とスクロールを持ち越さない。
                        edit.select(0, 0);
                    }
                    // **正規化後の 1 本だけを持つ。** 元の本文も憶えておくと、EDIT が表示している
                    // 文字列と検索が数える文字列が別物になり、選択が `\n` 1 個につき 1 単位ずつ
                    // 手前へずれる。
                    state.content = PreviewContent::Text(normalized);
                }
                other => {
                    state.content = other;
                }
            }
            sync_children(self.hwnd, state);
            // **フォーカスの引き取りは子の出し入れが済んでから。** `SetFocus` は同期で
            // `WM_SETFOCUS` を起こし、その中の判定は `state.content` を読む。内容を更新する前に
            // 呼ぶと「旧内容がテキスト」の判断で本文の EDIT へ渡り、直後の `sync_children` が
            // その EDIT を隠してフォーカスが消える（テキスト → 画像へ切り替わる経路）。
            if find_had_focus {
                // 新しい内容がテキストなら `WM_SETFOCUS` が本文の EDIT へ送り直し、
                // そうでなければホスト自身が持つ。
                let _ = SetFocus(Some(self.hwnd));
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 派生キャッシュ——検索の照合表（#2002）と、回転した画像の DIB（#1488）——を手放す。
    /// 表示中の内容には触れない。
    ///
    /// どちらも元の内容からいつでも作り直せる写しでありながら、大きい。表は本文の最大 8 倍
    /// （1 バイト文字の本文で `char` 4B + `u32` 4B）、回転した DIB は元画像と同じ大きさ
    /// （上限の 4000 万画素なら 160MB）。通常は内容が変わるとき（`set_content`）に落ちるが、
    /// **ペインを閉じる経路はそこを通らない**ので、そこから明示的に呼ぶための入口。
    /// 次に必要になれば `open_find` と `apply_image_op` がそれぞれ組み直す。
    ///
    /// **向きも一緒に戻す。** キャッシュだけ捨てて `orientation` を残すと、開き直したときに
    /// 「回っているはずの向き」と「元のまま描かれる絵」が食い違い、次の 1 操作ぶんずれる。
    pub fn release_derived_caches(&mut self) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            state.find_index = None;
            state.orientation = Orientation::IDENTITY;
            state.rotated = None;
        }
    }

    /// 映すタブを切り替える（#1507）。`Details` の間は内容を描かず、本文の EDIT も隠す。
    ///
    /// 内容の手放し（ハンドラーの holder・検索バーを詳細に重ねない）は呼び出し側が
    /// [`set_content`](Self::set_content) で済ませてから呼ぶ。
    pub fn set_tab(&mut self, tab: SidePaneTab) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            state.tab = tab;
            state.chip_focus = 0;
            sync_children(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
        // ペインの名前もタブに合わせる（#2618）。状態の借用を手放してから（通知の中で読み返される）。
        Self::apply_accessible_name_to(self.hwnd, tab);
    }

    /// 詳細タブに描く内容を差し替える（#1507）。`None` で見出しも行も描かない。
    pub fn set_info(&mut self, info: Option<InfoView>) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            (*self.state).info = info;
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// タブ見出しの文言を差し替える（#1507）。生成時とロケール切替の両方で呼ぶ。
    pub fn set_tab_labels(&mut self, details: String, preview: String) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            (*self.state).tab_labels = (details, preview);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 下部の詳細情報を差し替えて再描画を要求する（#796）。`None` で詳細ストリップを消す。
    /// 内容プレビュー（`set_content`）とは独立に更新でき、選択直後に同期で呼べる。
    pub fn set_details(&mut self, details: Option<PreviewDetails>) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            state.details = details;
            // 詳細ストリップの高さが変わると内容領域の下端も動く。本文の EDIT を追随させないと
            // 詳細の上へはみ出したまま残る（#1362）。
            layout_children(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 詳細情報の 1 行を、同じラベルがあれば差し替え、無ければ末尾へ足す（#1361）。
    ///
    /// 詳細ストリップは選択と同時に組み立てる（[`set_details`](Self::set_details)）が、文字コードは
    /// 内容の復号が終わって初めて分かり、そのあと利用者の指定で何度も変わる。行ごとに後から
    /// 更新できるようにして、そのたびに詳細全体を組み直さずに済ませる。
    ///
    /// 詳細を持たない状態（フォルダー情報・複数選択ダイジェスト）では何もしない。
    pub fn upsert_detail_row(&mut self, label: String, value: String) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            let state = &mut *self.state;
            let Some(details) = state.details.as_mut() else {
                return;
            };
            match details.rows.iter_mut().find(|(l, _)| *l == label) {
                Some(row) => row.1 = value,
                None => details.rows.push((label, value)),
            }
            // 行が増えるとストリップが高くなるので、`set_details` と同じく子を追随させる。
            layout_children(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }
}

impl Drop for PreviewHost {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY で HostState の Box が解放される。以後 state は使用しない。
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// 等幅フォントを DPI スケールで生成する。失敗時は `None`。
fn create_mono_font(dpi: u32) -> Option<HFONT> {
    // 96 DPI 基準で 13px 相当。
    let height = -(13 * dpi as i32 / 96);
    let face = w!("Consolas");
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (FIXED_PITCH.0 | FF_MODERN.0) as u32,
            face,
        )
    };
    if font.0.is_null() { None } else { Some(font) }
}

/// 詳細情報（見出し/ラベル/値）用の UI フォントを DPI スケールで生成する。失敗時は `None`。
/// `style` は `Body` か、タブの選択表示に使う `BodyStrong`（#1507）。
fn create_ui_font(dpi: u32, style: TextStyle) -> Option<HFONT> {
    // 一覧と同じタイプランプ（Body 14px・Segoe UI Variable、無ければ Segoe UI）で作る（#1507）。
    // 以前の独自の Segoe UI 13px では、日本語が GDI のフォントリンクで別フェイスへ落ちるとき
    // **13px だけ字面が膨らみ**（漢字 15px に対し数字 9px。14px なら 14 対 10 で、フォールバック先の
    // Yu Gothic UI 単体の 13 対 10 とほぼ同じ比率）、詳細のラベル（日本語）と値（数字）の大きさが
    // 揃って見えなかった。
    let font = crate::presentation::theme::typography::create_font(style, dpi, None, None);
    if font.0.is_null() { None } else { Some(font) }
}

fn ensure_class_registered() {
    PREVIEW_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // `CS_DBLCLKS` が無いと `WM_LBUTTONDBLCLK` は**一度も届かず**、素早い 2 回の
            // `WM_LBUTTONDOWN` になる（画像のフィット⇄等倍が無反応に見える, #1362）。
            style: CS_DBLCLKS,
            // クラスカーソル（#1746）。`hCursor` が NULL の窓は「カーソルは直前の形のまま」を
            // 宣言しているのと同じで、`DefWindowProc` は `WM_SETCURSOR` で `SetCursor` を呼ばない。
            // このペインは常にクライアント右端に置かれる（`main_window_layout` の
            // `set_bounds(width - preview_width, …)`）ため**窓の右リサイズ枠と直接接して**おり、
            // 枠から左へ入ると `IDC_SIZEWE` がペイン内へ持ち込まれたまま戻らない。#1741 の
            // ポップアップと違いマウス捕捉は無いので、クラスカーソルで直る通常経路。
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

/// ウィンドウプロシージャ本体。メッセージ処理そのものは [`preview_dispatch`] が行い、ここでは
/// 処理後に支援技術への WinEvent を出す（#2612）。タブの切替は別経路（メイン窓）から起きるので、
/// 変化させた側に通知を覚えさせず、毎メッセージ後に現在値を導出して前回と比べる。
///
/// `WM_NCCREATE`（状態がまだ無い）・`WM_DESTROY`（状態が消える）・`WM_GETOBJECT`（問い合わせへの
/// 応答中に通知すると再入する）の後は通知しない。マウスの移動に伴うヒットテスト系
/// （`WM_NCHITTEST` / `WM_SETCURSOR` / `WM_MOUSEMOVE`）も、公開する内容を変えないので導出を省く
/// （［詳細］の導出はチップの配置を測るので `GetDC` を伴う）。
unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = unsafe { preview_dispatch(hwnd, msg, wparam, lparam) };
    if !matches!(
        msg,
        WM_NCCREATE | WM_DESTROY | WM_GETOBJECT | WM_NCHITTEST | WM_SETCURSOR | WM_MOUSEMOVE
    ) {
        accessible::notify_changes(hwnd);
    }
    result
}

unsafe fn preview_dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // 支援技術からの問い合わせ（#2612）。自前の provider を返すのは［詳細］タブの間だけ。
        // ［プレビュー］の間は子ウィンドウ（本文 EDIT・検索バー・ハンドラー）を MSAA の木に
        // 残すため、従来どおり既定の処理へ流す。
        if msg == WM_GETOBJECT
            && crate::presentation::accessibility::bar::is_client_object(lparam)
            && state_of_ref(hwnd).is_some_and(|s| s.tab == SidePaneTab::Details)
        {
            return accessible::on_get_object(hwnd, wparam);
        }
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !state_ptr.is_null() && !hdc.is_invalid() {
                    paint_host(hwnd, hdc, &*state_ptr);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_SIZE => {
                // ハンドラー保持中は holder 子ウィンドウとプレビューハンドラーの描画矩形を新しい
                // クライアント矩形へ追随させる。
                // holder はワーカー所有なので、位置変更もハンドラーへの `SetRect` も投函だけで
                // 済ませる（相手が止まっていても待たない、#1363）。
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                if !state_ptr.is_null()
                    && let Some(hosted) = (*state_ptr).active_handler.as_ref()
                {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    // タブ帯（#1507）の下だけをハンドラーへ渡す。
                    hosted
                        .session
                        .set_bounds(info_view::body_client(&rc, (*state_ptr).dpi));
                }
                // 本文の EDIT と検索バーも新しいクライアント矩形へ追随させる（#1362）。
                if let Some(state) = state_of(hwnd) {
                    layout_children(hwnd, state);
                }
                // 描画は全面が大きさに依存する（画像の中央寄せ・タブ帯の下線・詳細ストリップの
                // 位置）。クラスに `CS_HREDRAW | CS_VREDRAW` が無いので、広げても新しく見えた帯
                // しか無効化されず、古い配置の絵が残る（詳細ストリップの行が二重に出る）。
                // 別窓（#1443）は利用者が枠をつまんで大きさを変えるので顕著になった。
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }

            // --- 入力（#1362）---
            //
            // フォーカスはテキスト表示中だけ本文の EDIT へ送る。画像やメタ表示ではホスト自身が
            // 受け取り、`/` や画像操作のキー/ホイールがここへ届く。
            WM_SETFOCUS => {
                if let Some(state) = state_of(hwnd) {
                    if state.tab == SidePaneTab::Details {
                        // チップのフォーカス枠を出す（#2611）。
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    if state.shows_text()
                        && let Some(body) = state.text_body.as_ref()
                    {
                        body.set_focus();
                    } else if let Some(hosted) = state.active_handler.as_ref().filter(|h| h.shown) {
                        // PDF 等（#849）はハンドラー窓が中身を描いており、こちらが持っていても
                        // ページ送りが効かない。ハンドラーへ渡して立ち寄り先として意味を持たせる。
                        // 渡すのはワーカーで、ここは投函するだけ（#1363）。
                        hosted.session.set_focus();
                    }
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                if let Some(state) = state_of_ref(hwnd)
                    && state.tab == SidePaneTab::Details
                {
                    // チップのフォーカス枠を消す（#2611）。
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDOWN => {
                // 自前描画の窓はクリックしてもフォーカスを取らない。取らないと `/` も
                // `Ctrl+ホイール` も届かないので、ここで明示的に受け取る。
                //
                // チップの当たりを先に処理してから受け取る（#2612）。`SetFocus` の中の
                // `WM_SETFOCUS` の後にも支援技術への通知が走るので、先に受け取ると直前に選んで
                // いたチップへ FOCUS を送り、押したチップへもう一度送ることになる。
                let on_strip_or_chip = click_tab_strip_or_chip(hwnd, lparam);
                let _ = SetFocus(Some(hwnd));
                if on_strip_or_chip {
                    return LRESULT(0);
                }
                if let Some(state) = state_of(hwnd)
                    && let Some(geo) = image_geometry(hwnd, state)
                    && state.image.can_pan(geo.view, geo.image)
                {
                    let _ = SetCapture(hwnd);
                    state.pan_anchor = Some(geo.to_local(client_point(lparam)));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(state) = state_of(hwnd)
                    && let Some(anchor) = state.pan_anchor
                    && let Some(geo) = image_geometry(hwnd, state)
                {
                    let now = geo.to_local(client_point(lparam));
                    state
                        .image
                        .pan(geo.view, geo.image, (now.0 - anchor.0, now.1 - anchor.1));
                    state.pan_anchor = Some(now);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                release_pan_grab(hwnd);
                LRESULT(0)
            }
            // 捕捉が外から取り上げられた（Alt+Tab・モーダルの起動など）。`WM_LBUTTONUP` は
            // もう来ないので、ここで掴みを落とさないと**次にペインの上へ来ただけで絵が動く**。
            WM_CAPTURECHANGED => {
                if let Some(state) = state_of(hwnd) {
                    state.pan_anchor = None;
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                // タブ帯・チップの上の素早い 2 回目は、1 回目と同じ操作として扱う（#1507）。
                // 画像の倍率切替にしないのと、チップの連打を取りこぼさないため。
                if click_tab_strip_or_chip(hwnd, lparam) {
                    return LRESULT(0);
                }
                if let Some(state) = state_of(hwnd)
                    && let Some(geo) = image_geometry(hwnd, state)
                {
                    let cursor = geo.to_local(client_point(lparam));
                    state.image.toggle_actual_size(geo.view, geo.image, cursor);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => on_mouse_wheel(hwnd, wparam, lparam),
            // 子コントロールの地/文字色。ブラシは状態が持つ 1 本を返す（ここで作ると EDIT が
            // 塗り終わる前に解放できず、毎回漏れる）。
            //
            // **`WM_CTLCOLORSTATIC` も受ける。** 読み取り専用（`ES_READONLY`）の EDIT が親へ送るのは
            // `WM_CTLCOLOREDIT` ではなく `WM_CTLCOLORSTATIC` で、本文はまさにそれに当たる
            // （`dialog_theme::on_ctl_color` も同じ規則で分岐している）。片方だけ見ていると、
            // 検索の入力欄には色が付くのに**本文だけ OS 既定の明色の板**になる。
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let ctl = HWND(lparam.0 as *mut _);
                match state_of_ref(hwnd) {
                    // 自分の子（本文・検索の入力欄）だけを塗る。将来 STATIC を足したときに
                    // 巻き添えで同じ配色になるのを避ける。
                    Some(state) if state.owns_control(ctl) => {
                        let hdc = HDC(wparam.0 as *mut _);
                        SetTextColor(hdc, state.colors.text);
                        SetBkColor(hdc, state.colors.bg);
                        LRESULT(state.field_brush.0.0 as isize)
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_COMMAND => {
                // 検索語が変わるたびに照合し直して次候補へ飛ぶ（インクリメンタル検索）。
                //
                // **その場で処理せず自分へ投函する。** `EN_CHANGE` は `SetWindowTextW` からも飛ぶ
                // ので、`set_content` が `&mut HostState` を握ったまま語を消すと、ここが同じ状態へ
                // 2 本目の `&mut` を作ってしまう。投函すれば外側の借用が切れてから走る。
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if id == ID_FIND_INPUT && code == EN_CHANGE {
                    let _ = PostMessageW(Some(hwnd), NFPV_FIND_REQUERY, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            NFPV_FIND_REQUERY => {
                find_step(hwnd, FindStep::Requery);
                LRESULT(0)
            }
            NFPV_SELECT_ALL => {
                if let Some(state) = state_of_ref(hwnd)
                    && state.shows_text()
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.select_all();
                }
                LRESULT(0)
            }
            NFPV_CLEAR_BLOCK => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.clear_block_selection();
                }
                LRESULT(0)
            }
            NFPV_BLOCK_STEP => {
                if let Some(step) = block_selection::BlockStep::from_wparam(wparam.0)
                    && let Some(state) = state_of_ref(hwnd)
                    && state.shows_text()
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.extend_block_by(step);
                }
                LRESULT(0)
            }
            NFPV_CHIP_STEP => {
                if let Some(step) = info_view::ChipStep::from_wparam(wparam.0)
                    && let Some(state) = state_of(hwnd)
                    && let Some(stops) = chip_stops_of(hwnd, state)
                {
                    let cur = state.chip_focus.min(stops.len().saturating_sub(1));
                    let next = info_view::step_chip_focus(cur, stops.len(), step);
                    if next != state.chip_focus {
                        state.chip_focus = next;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
                LRESULT(0)
            }
            NFPV_CHIP_ACTIVATE => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some((stop, _)) = selected_chip(hwnd, state)
                {
                    post_info_pane_chip(hwnd, state, stop);
                }
                LRESULT(0)
            }
            NFPV_CHIP_REMOVE => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some((_, Some(remove))) = selected_chip(hwnd, state)
                {
                    post_info_pane_chip(hwnd, state, remove);
                }
                LRESULT(0)
            }
            NFPV_OPEN_FIND => {
                open_find(hwnd);
                LRESULT(0)
            }
            NFPV_CLOSE_FIND => {
                close_find(hwnd);
                LRESULT(0)
            }
            NFPV_FIND_NEXT => {
                find_step(hwnd, FindStep::Next);
                LRESULT(0)
            }
            NFPV_FIND_PREV => {
                find_step(hwnd, FindStep::Prev);
                LRESULT(0)
            }
            // 画像の回転・反転・倍率（#1488）。キーのレーンから届く。
            NFPV_IMAGE_OP => {
                if let Some(op) = ImageOp::from_wparam(wparam) {
                    apply_image_op(hwnd, op);
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                // **種別を問わずメニューへ繋ぐ。** かつてはテキスト（#2002）か画像（#1488）を
                // 映しているときだけ繋いでいた——当時は `IPreviewHandler` やメタ表示で出しても
                // 載る項目が 1 つも選べなかったからである。#1408 で送り（次/前のファイル）が
                // 載り、あれは**映している内容ではなく一覧のカーソルに対する操作**なので、
                // その前提が消えた。塞いだままだと、PDF を送り読みする入口が「既定キーの無い
                // コマンドパレット」だけになる（実機で確認: 関門はコントローラー側の分岐の
                // 手前にあり、あちらだけ直しても右クリックは届かない）。
                //
                // 何を載せるかはコントローラー側が改めてホストへ訊いて枝を分ける
                // （ここで種別を載せると、開くまでの間に内容が差し替わったとき食い違う）。
                //
                // ホストは `WindowState` を持たないので、実処理はメインウィンドウへ委ねる。
                // **`WM_COMMAND` ではなく `AppMessage` を投函する**——これはコマンドではなく
                // 「押した位置で組む右クリックメニュー」で、コマンド id を 1 つ起こすと
                // コマンドパレットにも「プレビューの右クリックメニューを開く」が並んでしまう。
                //
                // 宛先は他の通知と同じ [`notify_target`]（右ドックでもフローティングの別窓
                // #1443 の中でも主窓に着く）。
                if let Some(target) = notify_target(hwnd) {
                    use crate::presentation::windows::main_window::app_message::{
                        AppMessage, PopupMenuKind, post_app_message,
                    };
                    post_app_message(
                        target,
                        AppMessage::ShowPopupMenu(PopupMenuKind::PreviewContext),
                    );
                }
                LRESULT(0)
            }
            // --- IPreviewHandler のワーカー（#1363）---
            handler_session::NFPV_HANDLER_DONE => {
                if let Some(state) = state_of(hwnd) {
                    on_handler_done(
                        hwnd,
                        state,
                        wparam.0 as handler_session::SessionId,
                        std::time::Instant::now(),
                    );
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == handler_session::HANDLER_WATCH_TIMER => {
                if let Some(state) = state_of(hwnd) {
                    on_handler_watch(hwnd, state, std::time::Instant::now());
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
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

/// クライアント全体を背景色で塗り、左端に区切り線を引いてから内容を描く。
unsafe fn paint_host(hwnd: HWND, hdc: HDC, state: &HostState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);

        // 背景。
        let bg = CreateSolidBrush(state.colors.bg);
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        // 左端の区切り線（1px）。一覧との境目なので右ドックのときだけ（#1443）。
        if state.docked {
            let border = CreateSolidBrush(state.colors.border);
            let border_rc = RECT {
                left: rc.left,
                top: rc.top,
                right: rc.left + 1,
                bottom: rc.bottom,
            };
            FillRect(hdc, &border_rc, border);
            let _ = DeleteObject(HGDIOBJ(border.0));
        }

        // タブ帯（#1507）。内容より先に描く（ハンドラー表示中の早期 return より前）。
        info_view::draw_tab_strip(hdc, &rc, state);
        if state.tab == SidePaneTab::Details {
            info_view::draw_info(hdc, &rc, state, GetFocus() == hwnd);
            return;
        }

        let pad = padding(state.dpi);
        let layout = layout_for(&rc, state);
        let content_rc = layout.content;
        let content_full = layout.content_full;
        let details_h = layout
            .details_top
            .map(|top| (rc.bottom - top).max(0))
            .unwrap_or(0);

        // ハンドラー描画中は自前の内容描画をしない（子ウィンドウがクライアント領域を覆う）。
        // 背景/区切り線の塗りは WS_CLIPCHILDREN によりハンドラー子ウィンドウ領域を避けて行われる。
        // 生成を待っている間（holder を見せる前）は「読み込み中」を描き続ける（#1363）。
        if state.active_handler.as_ref().is_some_and(|h| h.shown) {
            return;
        }

        SetBkMode(hdc, TRANSPARENT);
        match &state.content {
            PreviewContent::Message(msg) => {
                draw_centered(hdc, &content_full, msg, state.colors.muted, None);
            }
            PreviewContent::Image(_) => {
                // 描く絵は `displayed_image` が決める（#1488）。向きを変えていれば並べ替えた
                // DIB が返り、その実寸で `ImageView` が働くのでフィットもクランプもそのまま合う。
                if let Some((hbmp, iw, ih)) = state.displayed_image() {
                    draw_image(hdc, &content_rc, hbmp, (iw, ih), &state.image);
                }
            }
            // 本文は読み取り専用の EDIT 子が描く（#1362）。ここで重ねて描くと、選択の反転が
            // 自前描画の文字で塗り潰される。
            PreviewContent::Text(_) => {}
            PreviewContent::Meta {
                icon_path,
                title,
                lines,
            } => {
                draw_meta(
                    hdc,
                    &content_full,
                    &content_rc,
                    icon_path.as_deref(),
                    title,
                    lines,
                    &PaintCtx {
                        colors: &state.colors,
                        dpi: state.dpi,
                    },
                );
            }
            // Handler は set_content でホスト（成功時は空メッセージ、失敗時は fallback メタ）へ
            // 変換済みのため content には残らない。網羅のため何もしない。
            PreviewContent::Handler { .. } => {}
        }

        // 検索バーの帯（#1362）: 上辺の区切り線・入力欄の枠・右端の件数。入力欄そのものは
        // EDIT 子なのでここでは描かない。
        if let (Some(strip), Some(input), Some(status_rc)) =
            (layout.find_strip, layout.find_input, layout.find_status)
            && let Some(find) = state.find.as_ref()
        {
            let sep = CreateSolidBrush(state.colors.border);
            let sep_rc = RECT {
                left: strip.left,
                top: strip.top,
                right: strip.right,
                bottom: strip.top + 1,
            };
            FillRect(hdc, &sep_rc, sep);
            // 入力欄の枠（1px）。EDIT を枠なしで作っているので、ここが無いと入力欄が地に溶ける。
            let frame = RECT {
                left: input.left - 1,
                top: input.top - 1,
                right: input.right + 1,
                bottom: input.bottom + 1,
            };
            FrameRect(hdc, &frame, sep);
            let _ = DeleteObject(HGDIOBJ(sep.0));

            let status = find.status();
            let text = status.text();
            if !text.is_empty() {
                // 一致が無いことは色でも示す（件数と同じ淡色だと見落とす）。
                let color = match status {
                    FindStatus::NoMatches => state.colors.warning,
                    _ => state.colors.muted,
                };
                let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
                SetTextColor(hdc, color);
                let mut rc_text = status_rc;
                crate::presentation::text_draw::draw_text(
                    hdc,
                    &text,
                    &mut rc_text,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                if let Some(old) = old {
                    SelectObject(hdc, old);
                }
            }
        }

        // 詳細ストリップ（#796）: 区切り線を引いてからラベル/値を二列で描く。
        if let Some(details) = &state.details {
            let strip_top = (rc.bottom - details_h).max(rc.top);
            // 区切り線（横 1px・左端線のぶん内側から右端まで）。
            let sep = CreateSolidBrush(state.colors.border);
            let sep_rc = RECT {
                left: rc.left + 1,
                top: strip_top,
                right: rc.right,
                bottom: strip_top + 1,
            };
            FillRect(hdc, &sep_rc, sep);
            let _ = DeleteObject(HGDIOBJ(sep.0));

            let strip_rc = RECT {
                left: rc.left + 1 + pad,
                top: strip_top + pad,
                right: (rc.right - pad).max(rc.left + 1),
                bottom: (rc.bottom - pad).max(strip_top),
            };
            draw_details(
                hdc,
                &strip_rc,
                &details.title,
                &details.rows,
                state.fonts.ui,
                &PaintCtx {
                    colors: &state.colors,
                    dpi: state.dpi,
                },
            );
        }
    }
}

/// 画像を矩形内へ合成する（PBGRA を `AlphaBlend`）。
///
/// 転送先の矩形は [`ImageView`] が決める（#1362）。フィット中はアスペクト維持で中央、
/// ズーム中は倍率とパンのオフセットぶんずれた矩形になる。
///
/// **`area` でクリップしてから描く。** `AlphaBlend` が落とすのは DC の外だけなので、ズームで
/// `area` からはみ出した絵はそのままだと余白・左端の区切り線・下の帯（検索バー / 詳細ストリップ）へ
/// 溢れる。フィット中は矩形が枠に収まるため症状が出ず、**拡大したときだけ壊れる**。
unsafe fn draw_image(hdc: HDC, area: &RECT, hbmp: HBITMAP, size: (i32, i32), view: &ImageView) {
    unsafe {
        let (iw, ih) = size;
        if iw <= 0 || ih <= 0 {
            return;
        }
        let aw = (area.right - area.left).max(1);
        let ah = (area.bottom - area.top).max(1);
        let (ox, oy, dw, dh) = view.dest_rect((aw, ah), (iw, ih));
        // `ImageView` の座標系は内容矩形の左上が原点なので、描画時に左上を足して戻す。
        let dx = area.left + ox;
        let dy = area.top + oy;

        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return;
        }
        // 以降 `SelectClipRgn(None)` まで、この DC への描画は `area` の内側に限られる。
        let clipped = SaveDC(hdc);
        IntersectClipRect(hdc, area.left, area.top, area.right, area.bottom);
        let old = SelectObject(mem, HGDIOBJ(hbmp.0));
        SetStretchBltMode(hdc, HALFTONE);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = AlphaBlend(hdc, dx, dy, dw, dh, mem, 0, 0, iw, ih, blend);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        // クリップ領域と `SetStretchBltMode` をまとめて戻す。`hdc` は `BeginPaint` が返した
        // ものを呼び出し側が使い回すので、ここで残すと後続の帯の描画まで巻き添えになる。
        let _ = RestoreDC(hdc, clipped);
    }
}

/// メタ表示: アイコン（あれば）＋タイトル＋情報行を中央寄せで描く。
unsafe fn draw_meta(
    hdc: HDC,
    full: &RECT,
    area: &RECT,
    icon_path: Option<&std::path::Path>,
    title: &str,
    lines: &[String],
    ctx: &PaintCtx,
) {
    unsafe {
        let (colors, dpi) = (ctx.colors, ctx.dpi);
        let icon = icon_size(dpi);
        let cx = (full.left + full.right) / 2;
        let mut y = area.top + (area.bottom - area.top) / 3;

        if let Some(path) = icon_path
            && draw_system_icon(hdc, path, cx - icon / 2, y, icon)
        {
            y += icon + padding(dpi);
        }

        // タイトル（通常色）。
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + line_height(dpi) * 2,
        };
        draw_centered(hdc, &title_rc, title, colors.text, None);
        y = title_rc.bottom;

        // 情報行（淡色）。
        for line in lines {
            let lr = RECT {
                left: area.left,
                top: y,
                right: area.right,
                bottom: y + line_height(dpi),
            };
            draw_centered(hdc, &lr, line, colors.muted, None);
            y = lr.bottom;
        }
    }
}

/// システムアイコン（ローカル実ファイル）を描く。成功したら `true`。
unsafe fn draw_system_icon(hdc: HDC, path: &std::path::Path, x: i32, y: i32, size: i32) -> bool {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx};
    unsafe {
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return false;
        }
        let drawn = DrawIconEx(hdc, x, y, info.hIcon, size, size, 0, None, DI_NORMAL).is_ok();
        let _ = DestroyIcon(info.hIcon);
        drawn
    }
}

/// 中央寄せ 1 行テキスト（メッセージ/情報行用）。
unsafe fn draw_centered(hdc: HDC, area: &RECT, text: &str, color: COLORREF, font: Option<HFONT>) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        SetTextColor(hdc, color);
        let mut rc = *area;
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// タブ帯・詳細タブのチップへのクリック（#1507）。`WM_LBUTTONDOWN` と `WM_LBUTTONDBLCLK` の共通の本体
/// （ダブルクリックとして届く 2 回目も 1 回目と同じ操作にする）。処理したら `true`。
///
/// - タブ帯: 当たったタブが今と違えば、切替をメインウィンドウへ投函する（ホストは `WindowState` を
///   持たない）。帯の上ではパンも倍率切替も始めない。
/// - チップ: 描画と同じ配置から当たりを引く。
unsafe fn click_tab_strip_or_chip(hwnd: HWND, lparam: LPARAM) -> bool {
    // SAFETY: ウィンドウプロシージャ（UI スレッド）からだけ呼ぶ。`state_of` が返す状態はこの窓のもの。
    unsafe {
        let Some(state) = state_of(hwnd) else {
            return false;
        };
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (x, y) = client_point(lparam);
        if info_view::in_tab_strip(&rc, state.dpi, y) {
            if let Some(hit) = info_view::tab_at(&rc, state.dpi, x, y)
                && hit != state.tab
            {
                post_info_pane_select(hwnd, hit);
            }
            return true;
        }
        // 配置は 1 回だけ測り、当たり判定とキーの選択位置の両方に使う。
        if let Some(layout) = info_view::chip_layout(hwnd, &rc, state)
            && let Some(chip) = info_view::chip_at(&layout, x, y)
        {
            // 押したチップへキーの選択も寄せる（Remove(i) は Open(i) の停止点）。
            let own = match chip.kind {
                info_view::ChipKind::Remove(i) => info_view::ChipKind::Open(i),
                kind => kind,
            };
            if let Some(pos) = info_view::chip_stops(&layout)
                .iter()
                .position(|c| c.kind == own)
            {
                state.chip_focus = pos;
            }
            post_info_pane_chip(hwnd, state, chip);
            return true;
        }
        false
    }
}

/// 詳細タブのタグのチップのうち、キーで選べる停止点（#2611）。詳細タブでタグ欄が無ければ `None`。
///
/// 描画・当たり判定と同じ配置（[`info_view::chip_layout`]）から作る。
unsafe fn chip_stops_of(hwnd: HWND, state: &HostState) -> Option<Vec<info_view::ChipRect>> {
    let mut rc = RECT::default();
    // SAFETY: 有効なウィンドウハンドルと書き込み先の RECT。
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let layout = unsafe { info_view::chip_layout(hwnd, &rc, state) }?;
    Some(info_view::chip_stops(&layout))
}

/// 選んでいる停止点と、その「×」の矩形（`Open(i)` で配置に `Remove(i)` があるときだけ `Some`）。
/// 停止点が 1 つも無ければ `None`。
unsafe fn selected_chip(
    hwnd: HWND,
    state: &HostState,
) -> Option<(info_view::ChipRect, Option<info_view::ChipRect>)> {
    let mut rc = RECT::default();
    // SAFETY: 有効なウィンドウハンドルと書き込み先の RECT。
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let layout = unsafe { info_view::chip_layout(hwnd, &rc, state) }?;
    let stops = info_view::chip_stops(&layout);
    let stop = *stops.get(state.chip_focus.min(stops.len().saturating_sub(1)))?;
    let remove = match stop.kind {
        info_view::ChipKind::Open(i) => layout
            .iter()
            .find(|c| c.kind == info_view::ChipKind::Remove(i))
            .copied(),
        _ => None,
    };
    Some((stop, remove))
}

/// キー処理に渡す（チップがあるか, 選択中が「×」付きか）（#2611）。
unsafe fn chip_key_state(hwnd: HWND, state: &HostState) -> (bool, bool) {
    match unsafe { selected_chip(hwnd, state) } {
        Some((_, remove)) => (true, remove.is_some()),
        None => (false, false),
    }
}

/// [`draw_details`] が最後の行を描き終えた下端の y（行が領域に収まらず打ち切られたときはその手前）。
/// 詳細タブがタグのセクションを置く位置の源で、**`draw_details` の行の送りと同じ算術**でなければ
/// ならない（ずれるとタグが行に重なる）。
fn details_end_y(area: &RECT, dpi: u32, rows: usize) -> i32 {
    let lh = line_height(dpi);
    let mut y = area.top + lh + lh / 3;
    for _ in 0..rows {
        if y + lh > area.bottom {
            break;
        }
        y += lh;
    }
    y
}

/// 詳細情報（見出し＋ラベル/値の二列）を左上から描く（#796）。呼び出し側で UI フォントを選択済み。
unsafe fn draw_details(
    hdc: HDC,
    area: &RECT,
    title: &str,
    rows: &[(String, String)],
    font: Option<HFONT>,
    ctx: &PaintCtx,
) {
    unsafe {
        let colors = ctx.colors;
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let lh = line_height(ctx.dpi);
        let title_h = lh + lh / 3;
        let mut y = area.top;

        // 見出し（ファイル名・1 行・末尾省略）。
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + title_h,
        };
        draw_line_ellipsis(hdc, &title_rc, title, colors.text);
        y += title_h;

        // ラベル列の幅（右に値ぶんを残す）。
        let avail = (area.right - area.left).max(1);
        let label_w = (avail / 3).clamp(0, avail - 1);
        for (label, value) in rows {
            if y + lh > area.bottom {
                break;
            }
            let label_rc = RECT {
                left: area.left,
                top: y,
                right: area.left + label_w,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &label_rc, label, colors.muted);
            let value_rc = RECT {
                left: area.left + label_w,
                top: y,
                right: area.right,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &value_rc, value, colors.text);
            y += lh;
        }
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// 1 行テキストを左寄せ・末尾省略（`…`）で描く（詳細ストリップの見出し/ラベル/値用）。
unsafe fn draw_line_ellipsis(hdc: HDC, area: &RECT, text: &str, color: COLORREF) {
    unsafe {
        SetTextColor(hdc, color);
        let mut rc = *area;
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rc,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
}

/// `WM_MOUSEWHEEL` の宛先を「カーソル下の窓」へ振り替えるべきか（[`retarget_wheel`] の規則）。
///
/// ホイールはフォーカスを持つ窓へ届く仕様なので、プレビューが絡む向きは**両方**直す必要がある。
///
/// - `under_is_pane`: 一覧にフォーカスがあるままペインの上で回した → こちらへ寄せる（#1257 と同型）。
/// - `current_is_pane`: **プレビューにフォーカスがあるままペインの外で回した → 向こうへ返す。**
///   #1362 でペインがフォーカスを持てるようになって初めて到達する向きで、これが無いと
///   本文をクリックした後は一覧の上で回しても本文がスクロールする。
///
/// **`same_top_level` は両向きに掛ける。** `DispatchMessage` は他スレッドの窓へ配送できないので、
/// 別のトップレベル窓を宛先にした時点でそのホイールは黙って消える。クラス名で見分ける以上
/// 「カーソル下がペイン」は**別プロセスの NextFiler のペイン**でも真になり得るため、寄せる側だけ
/// 素通しにすると消失の経路が残る（PR#2001 のレビュー指摘）。
fn should_retarget_wheel(under_is_pane: bool, current_is_pane: bool, same_top_level: bool) -> bool {
    same_top_level && (under_is_pane || current_is_pane)
}

/// `hwnd` がプレビューペイン（ホスト自身か、その子の EDIT）か。
fn is_preview_pane(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    crate::presentation::accessibility::bar::is_class(hwnd, CLASS_NAME)
        || unsafe { GetParent(hwnd) }.is_ok_and(|parent| {
            crate::presentation::accessibility::bar::is_class(parent, CLASS_NAME)
        })
}

/// `WM_MOUSEWHEEL` の宛先を「カーソル下の窓」へ振り替える（#1362）。
///
/// **メッセージループ（`MainWindow::run`）から毎メッセージ呼ぶ。** ここが宛先を決める唯一の
/// 場所で、ホスト側の `WM_MOUSEWHEEL` ハンドラーは「自分に届いた＝カーソルは自分の上」を
/// 前提にしてよい。タブバー（#1257 の [`retarget_wheel`]）と同じ理由・同じ形だが、
/// **向きが 2 つある**のが違い（[`should_retarget_wheel`]）。
///
/// 振り替え先は**カーソル直下の窓そのもの**にする。本文の EDIT の上なら EDIT へ渡って
/// そのままスクロールし、余白や画像の上ならホストへ渡ってズーム/パンになる。
///
/// [`retarget_wheel`]: crate::presentation::components::tab_control::retarget_wheel
pub(crate) fn retarget_wheel(message: &mut MSG) {
    if message.message != WM_MOUSEWHEEL {
        return;
    }
    // ホイールの座標はスクリーン座標。
    let pt = POINT {
        x: (message.lParam.0 & 0xFFFF) as i16 as i32,
        y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let under_cursor = unsafe { WindowFromPoint(pt) };
    if under_cursor.0.is_null() || under_cursor == message.hwnd {
        return;
    }
    let same_top_level =
        unsafe { GetAncestor(under_cursor, GA_ROOT) == GetAncestor(message.hwnd, GA_ROOT) };
    if should_retarget_wheel(
        is_preview_pane(under_cursor),
        is_preview_pane(message.hwnd),
        same_top_level,
    ) {
        message.hwnd = under_cursor;
    }
}

// ─── レイアウトと入力（#1362） ────────────────────────────────────────────────

/// ホストのクライアント領域を内容・検索バー・詳細ストリップへ割り付けた結果。
///
/// **割り付けは `WM_PAINT` と子の配置（[`layout_children`]）で共有する。** 別々に計算すると、
/// 検索バーを開いた瞬間に「本文の EDIT は縮んだが背景は前の高さで塗られる」といった食い違いが
/// 出る。Win32 に触れない素の [`RECT`] だけを扱うので単体テストできる。
///
/// `RECT` は `Eq` を実装しないので `PartialEq` だけを導出する。
#[derive(Debug, Clone, Copy, PartialEq)]
struct HostLayout {
    /// 内容（画像・テキスト）を置く矩形（余白の内側）。本文の EDIT もここへ収める。
    content: RECT,
    /// 中央寄せ（メッセージ・メタ）の枠。左端の区切り線のぶんだけ内側。
    content_full: RECT,
    /// 検索バーの帯（開いているときだけ）。
    find_strip: Option<RECT>,
    /// 検索バーの入力欄。
    find_input: Option<RECT>,
    /// 検索バーの件数表示。
    find_status: Option<RECT>,
    /// 詳細ストリップの上端（詳細を持つときだけ）。
    details_top: Option<i32>,
}

/// 検索バーの帯の高さ（上下パディング＋1 行）。
fn find_strip_height(dpi: u32) -> i32 {
    line_height(dpi) + padding(dpi)
}

/// 件数表示（`3 / 17`）に確保する幅。
fn find_status_width(dpi: u32) -> i32 {
    88 * dpi as i32 / 96
}

/// ホイール 1 ノッチぶんの画像パン量（px）。
fn wheel_pan_step(dpi: u32) -> i32 {
    48 * dpi as i32 / 96
}

/// クライアント矩形を各領域へ割り付ける。
///
/// 下から順に詳細ストリップ → 検索バー → 内容。どちらも無ければ内容がクライアント全体を使う。
fn compute_layout(
    client: &RECT,
    dpi: u32,
    details_rows: Option<usize>,
    find_open: bool,
) -> HostLayout {
    let pad = padding(dpi);
    let details_h = details_rows
        .map(|rows| details_region_height(dpi, rows))
        .unwrap_or(0);
    let details_top = (details_h > 0).then(|| (client.bottom - details_h).max(client.top));

    // 検索バーは詳細ストリップの上に積む。
    let find_bottom = details_top.unwrap_or(client.bottom);
    let find_h = if find_open { find_strip_height(dpi) } else { 0 };
    let find_top = (find_bottom - find_h).max(client.top);
    let content_bottom = if find_h > 0 { find_top } else { find_bottom };

    let (find_strip, find_input, find_status) = if find_h > 0 {
        let strip = RECT {
            left: client.left + 1,
            top: find_top,
            right: client.right,
            bottom: find_bottom,
        };
        let inner_top = strip.top + pad / 2;
        let inner_bottom = (strip.bottom - pad / 2).max(inner_top);
        let status_w = find_status_width(dpi);
        // 入力欄は帯の左半分以上を必ず確保する（狭いペインで件数に押し潰されない）。
        let input_right = (strip.right - pad - status_w).max(strip.left + pad);
        let input = RECT {
            left: strip.left + pad,
            top: inner_top,
            right: input_right,
            bottom: inner_bottom,
        };
        let status = RECT {
            left: (input.right + pad / 2).min(strip.right),
            top: inner_top,
            right: (strip.right - pad).max(input.right),
            bottom: inner_bottom,
        };
        (Some(strip), Some(input), Some(status))
    } else {
        (None, None, None)
    };

    // 内容領域は**両側**を詰める。#796 から右端と下端しかクランプしていなかったが、
    // スプリッターでペインを潰すと（幅 0）左端が右端を追い越して矩形が反転する。描画だけなら
    // `DrawTextW` が何も描かずに済んでいたものの、この矩形は本文の EDIT の配置にも使うように
    // なった（#1362）ので、ここで整合を取る。
    let content_right = (client.right - pad).max(client.left + 1);
    let content_bottom_inner = (content_bottom - pad).max(client.top);
    HostLayout {
        content: RECT {
            left: (client.left + 1 + pad).min(content_right),
            top: (client.top + pad).min(content_bottom_inner),
            right: content_right,
            bottom: content_bottom_inner,
        },
        content_full: RECT {
            left: client.left + 1,
            top: client.top,
            right: client.right,
            bottom: content_bottom,
        },
        find_strip,
        find_input,
        find_status,
        details_top,
    }
}

/// 現在の状態から割り付けを求める。
unsafe fn layout_of(hwnd: HWND, state: &HostState) -> HostLayout {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    layout_for(&rc, state)
}

/// クライアント矩形から、タブ帯（#1507）を除いた本体を [`compute_layout`] で割り付ける。
/// 描画（`paint_host`）と子の配置（`layout_of`）が同じ割り付けを引くための 1 点。
fn layout_for(client: &RECT, state: &HostState) -> HostLayout {
    compute_layout(
        &info_view::body_client(client, state.dpi),
        state.dpi,
        state.details.as_ref().map(|d| d.rows.len()),
        state.find.as_ref().is_some_and(|f| f.is_open()),
    )
}

/// `GWLP_USERDATA` に載っている状態への可変参照。
///
/// # Safety
/// UI スレッド上でのみ呼び、返した参照はメッセージ 1 件の処理内で使い切ること
/// （`WM_PAINT` / `set_content` と直列するので排他は要らない）。
unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HostState;
    (!ptr.is_null()).then(|| unsafe { &mut *ptr })
}

/// [`state_of`] の共有参照版。
///
/// # Safety
/// [`state_of`] と同じ。
unsafe fn state_of_ref<'a>(hwnd: HWND) -> Option<&'a HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HostState;
    (!ptr.is_null()).then(|| unsafe { &*ptr })
}

/// マウスメッセージの `LPARAM` からクライアント座標を取り出す。
fn client_point(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

/// 画像プレビューの操作に要る幾何（#1362）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageGeometry {
    /// 内容矩形の大きさ（＝ズーム・パンの「枠」）。
    view: (i32, i32),
    /// 画像そのものの大きさ。
    image: (i32, i32),
    /// 内容矩形の左上（クライアント座標）。
    ///
    /// [`ImageView`] の座標系は内容矩形の左上が原点なので、クライアント座標で来るマウス位置は
    /// [`ImageGeometry::to_local`] でここぶん引いてから渡す。
    origin: (i32, i32),
}

impl ImageGeometry {
    /// クライアント座標を内容矩形ローカルへ移す。
    fn to_local(self, client: (i32, i32)) -> (i32, i32) {
        (client.0 - self.origin.0, client.1 - self.origin.1)
    }
}

/// 画像を表示しているときだけ幾何を返す。画像以外では `None`（＝ズームもパンも無い）。
unsafe fn image_geometry(hwnd: HWND, state: &HostState) -> Option<ImageGeometry> {
    // 寸法は**いま描いている絵**から採る（#1488）。90 度回した後にここが元の縦横を返すと、
    // 絵は回っているのにフィットとパンの限界だけ回る前のままになる。
    let (_, iw, ih) = state.displayed_image()?;
    let layout = unsafe { layout_of(hwnd, state) };
    let c = layout.content;
    Some(ImageGeometry {
        view: (c.right - c.left, c.bottom - c.top),
        image: (iw, ih),
        origin: (c.left, c.top),
    })
}

/// 画像の向き・倍率を変える（#1488）。**キーとコマンドの合流点はこの関数 1 つ。**
///
/// 戻り値は「実際に適用したか」。画像を映していないときや DIB を作れなかったときは `false` を
/// 返し、呼び出し側（コントローラー）がトーストで理由を出す。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ、`WM_PAINT` と直列に呼ぶ）。
unsafe fn apply_image_op(hwnd: HWND, op: ImageOp) -> bool {
    unsafe {
        // **掴みは状態を握る前に落とす。** ドラッグの途中で `]` を打つ経路が実在する——
        // 捕捉はキーボードを止めないので、ボタンを押したままでもこのメッセージは届く。
        // ここで [`HostState::pan_anchor`] だけを消すと `WM_LBUTTONUP` の解放条件
        // （「印が立っていたら」）が偽になり、**捕捉を誰も手放さない**。以後クリックは
        // すべてこのホストへ吸われ、一覧もツリーも押せなくなる。
        release_pan_grab(hwnd);
        let Some(state) = state_of(hwnd) else {
            return false;
        };
        if !state.shows_image() {
            return false;
        }
        if op.changes_orientation() {
            let before = state.orientation;
            state.orientation = match op {
                ImageOp::RotateLeft => before.rotate_ccw(),
                ImageOp::RotateRight => before.rotate_cw(),
                ImageOp::FlipHorizontal => before.flip_horizontal(),
                _ => before.flip_vertical(),
            };
            if !rebuild_rotated(state) {
                // 作れなかったら**向きも戻す**。ここで向きだけ進めると、以降の操作が
                // 「実際に見えている絵」と食い違った向きから合成されていく。
                state.orientation = before;
                let _ = rebuild_rotated(state);
                return false;
            }
            // 向きが変われば絵の縦横が入れ替わる。前の倍率とパン位置は指す先を失うので
            // フィットへ戻す。
            state.image.reset();
        } else {
            let Some(geo) = image_geometry(hwnd, state) else {
                return false;
            };
            match op {
                ImageOp::ActualSize => state.image.set_actual_size(geo.view, geo.image),
                _ => state.image.reset(),
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        true
    }
}

/// ドラッグパンの掴みを落とし、捕捉を持っていたら解放する（#1488）。
///
/// **印（[`HostState::pan_anchor`]）と捕捉は必ず対で落とす。** 片方だけ消す経路があると、
/// `WM_LBUTTONUP` の解放条件が偽になって捕捉が残り、以後クリックがすべてこのホストへ吸われる。
/// 掴みを落とす場所は複数ある（ボタンを離す・向きを変える・内容が差し替わる）ので、
/// ここ 1 か所へ寄せる。
///
/// **`ReleaseCapture` は同期で `WM_CAPTURECHANGED` を起こす**（#838 と同じ性質）。その中で
/// [`state_of`] が 2 本目の `&mut HostState` を作るため、**印を落とす借用を閉じてから**呼ぶ。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn release_pan_grab(hwnd: HWND) {
    // ブロックを閉じて借用を切ってから `ReleaseCapture` する。
    let had_grab = {
        match unsafe { state_of(hwnd) } {
            Some(state) => state.pan_anchor.take().is_some(),
            None => false,
        }
    };
    if had_grab {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// [`HostState::orientation`] に合わせて並べ替えた DIB を作り直す。
///
/// 恒等の向きでは `None` を置いて元画像をそのまま描かせる（2 枚目を持たない）。戻り値は
/// 成否で、失敗しても状態は触らずに `false` を返す（呼び出し側が向きを巻き戻せるように）。
unsafe fn rebuild_rotated(state: &mut HostState) -> bool {
    unsafe {
        if state.orientation.is_identity() {
            state.rotated = None;
            return true;
        }
        let PreviewContent::Image(bmp) = &state.content else {
            state.rotated = None;
            return false;
        };
        let (src_w, src_h) = (bmp.width(), bmp.height());
        let src = match read_dib_pixels(
            HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void),
            src_w,
            src_h,
        ) {
            Some(p) => p,
            None => return false,
        };
        let pixels = state.orientation.transform_pbgra(&src, src_w, src_h);
        if pixels.is_empty() {
            return false;
        }
        let (ow, oh) = state.orientation.output_size(src_w, src_h);
        match create_pbgra_dib(&pixels, ow, oh) {
            // 代入で旧ハンドルが `Drop` される（解放は `OwnedDib` の 1 か所だけ）。
            Some(dib) => {
                state.rotated = Some(dib);
                true
            }
            None => false,
        }
    }
}

/// DIB セクションのピクセルを読み出す（32bpp・**トップダウンと決めて**読む）。
///
/// ## 上下の向きは `GetObjectW` からは分からない（実測）
///
/// `biHeight` を負（＝トップダウン）にして `CreateDIBSection` した DIB でも、`GetObjectW` が
/// 返す `DIBSECTION` の `dsBm.bmHeight` と `dsBmih.biHeight` は**どちらも正**になる
/// （4×3 の DIB で `bmHeight = 3` / `biHeight = 3`）。GDI が符号を正規化してしまうため、
/// **符号を見て向きを判別する実装は「常にボトムアップ」と読み、全行を上下逆に返す。**
///
/// #1488 の実装は最初その形で書いてあり、「別経路の DIB を渡されたときのため」という防御の
/// つもりの分岐が**常時発火して、回した絵が毎回上下逆**になっていた。往復テストを足すまで
/// 気づかず、単体テストは 1 件も落ちなかった（並べ替えの純関数側は正しかったため）。
///
/// 読む相手は 2 つしかなく、どちらも `biHeight` を負で作っている
/// （`wic_image::decode_image_to_dib` と [`create_pbgra_dib`]）。ボトムアップの DIB を
/// 渡されれば上下が逆に出るが、**判別できない以上「判別している」と書くほうが害が大きい。**
///
/// 行の詰め物（`bmWidthBytes`）のほうは宣言から読む。32bpp では入らないが、決め打ちにすると
/// 別の bpp の DIB を掴んだときに 1 行ずつずれる。
unsafe fn read_dib_pixels(hbmp: HBITMAP, width: i32, height: i32) -> Option<Vec<u32>> {
    unsafe {
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut ds = DIBSECTION::default();
        let written = GetObjectW(
            HGDIOBJ(hbmp.0),
            std::mem::size_of::<DIBSECTION>() as i32,
            Some(&mut ds as *mut _ as *mut core::ffi::c_void),
        );
        if written != std::mem::size_of::<DIBSECTION>() as i32
            || ds.dsBm.bmBits.is_null()
            || ds.dsBmih.biBitCount != 32
            || ds.dsBm.bmWidth != width
            // GDI は向きの符号を落として正で返す（doc 参照）ので、ここも大きさとして比べる。
            || ds.dsBm.bmHeight.unsigned_abs() != height.unsigned_abs()
        {
            return None;
        }
        let stride = usize::try_from(ds.dsBm.bmWidthBytes).ok()?;
        if stride < (width as usize).checked_mul(4)? {
            return None;
        }
        let total = stride.checked_mul(height as usize)?;
        let bytes = std::slice::from_raw_parts(ds.dsBm.bmBits as *const u8, total);
        let mut out = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            let start = y * stride;
            for x in 0..width as usize {
                let p = start + x * 4;
                out.push(u32::from_le_bytes([
                    bytes[p],
                    bytes[p + 1],
                    bytes[p + 2],
                    bytes[p + 3],
                ]));
            }
        }
        Some(out)
    }
}

/// トップダウン 32bpp PBGRA の DIB を作り、`pixels` を書き込む。
///
/// 元画像と同じ形式なので、描画側は今までどおり `AlphaBlend`（`AC_SRC_ALPHA`）で合成できる。
unsafe fn create_pbgra_dib(pixels: &[u32], width: i32, height: i32) -> Option<OwnedDib> {
    unsafe {
        if width <= 0 || height <= 0 || pixels.len() < (width as usize) * (height as usize) {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // 負 = トップダウン
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        // 以降の失敗も `OwnedDib` に包んでから返す（途中で早期 return してもハンドルが漏れない）。
        let dib = OwnedDib {
            hbitmap,
            width,
            height,
        };
        if bits.is_null() {
            return None;
        }
        let count = (width as usize) * (height as usize);
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, count);
        dst.copy_from_slice(&pixels[..count]);
        Some(dib)
    }
}

/// 内容の種類に応じて子の表示/非表示を決め、配置し直す。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn sync_children(hwnd: HWND, state: &HostState) {
    // 本文の EDIT はテキストを映しているときだけ見せる。画像・メタ・IPreviewHandler の上に
    // 残ると、内容を覆う空の入力欄になる。
    if let Some(body) = state.text_body.as_ref() {
        body.set_visible(state.shows_text() && state.tab == SidePaneTab::Preview);
    }
    unsafe { layout_children(hwnd, state) };
}

/// 子コントロールを現在の割り付けへ合わせる。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn layout_children(hwnd: HWND, state: &HostState) {
    let layout = unsafe { layout_of(hwnd, state) };
    if let Some(body) = state.text_body.as_ref() {
        body.set_bounds(&layout.content);
    }
    if let (Some(find), Some(input)) = (state.find.as_ref(), layout.find_input) {
        find.set_bounds(&input);
    }
}

/// 検索の 1 操作。どれも「照合 → 候補を選ぶ → 本文で選択する」の同じ 3 段を通る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindStep {
    /// 語が変わった（打鍵ごと）。いま見ている位置から探し直す。
    Requery,
    /// 次の候補へ。
    Next,
    /// 前の候補へ。
    Prev,
}

/// 検索バーを開く（`/`）。テキストを映していないときは何もしない。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn open_find(hwnd: HWND) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    // 画像や PDF を映している間は探す本文が無い。ここで弾かないと、開いた帯が何にも当たらない
    // まま残る（キー側でも同じ判定で消費を止めている）。
    if !state.shows_text() {
        return;
    }
    if state.find.is_none() {
        return;
    }
    // 照合用の表をここで組む（#2002）。本文の長さに比例する費用（実測 7.4 ms/MiB）を
    // **開くときの 1 回だけ**払い、以後の打鍵は走査だけにする。
    ensure_find_index(state);
    if let Some(find) = state.find.as_mut() {
        find.open();
    }
    unsafe {
        // 帯のぶん内容領域が縮むので、本文の EDIT も含めて配置し直してから塗り直す。
        // **フォーカスを移すのは配置の後**——開いた直後の入力欄はまだ 0×0 で、先に移すと
        // キャレットが枠の外に立つ。
        layout_children(hwnd, state);
        if let Some(find) = state.find.as_ref() {
            find.focus_input();
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
        // 前回の語が残っていれば、開いた時点で候補を出しておく。
        find_step(hwnd, FindStep::Requery);
    }
}

/// 照合用の表（[`search::BodyIndex`]）が無ければ、いま映している本文から組む（#2002）。
///
/// **組む元は `PreviewContent::Text` が持つ正規化済みの本文そのもの**でなければならない。
/// `set_content` が EDIT へ流し込んだ文字列と同じ 1 本で、ここを別の文字列から組むと
/// 選択が本文の別の場所に付く（#1362 の規約）。テキスト以外を映しているときは組まない。
fn ensure_find_index(state: &mut HostState) {
    if state.find_index.is_some() {
        return;
    }
    if let PreviewContent::Text(body) = &state.content {
        state.find_index = Some(search::BodyIndex::build(body));
    }
}

/// 検索バーを閉じて本文へフォーカスを戻す（`Esc`）。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn close_find(hwnd: HWND) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    match state.find.as_mut() {
        Some(find) if find.is_open() => find.close(),
        // 開いていない `Esc` は握り潰さない（呼び出し側が一覧へ戻すなどの判断をする）。
        _ => return,
    }
    // 表は帯を開いている間だけ持つ（#2002）。全文を読み込んだ本文だと 50MiB を超えるので、
    // 閉じたら手放す。
    state.find_index = None;
    // 閉じた帯に取り残されないよう本文へ戻す。
    if let Some(body) = state.text_body.as_ref() {
        body.set_focus();
    }
    unsafe {
        layout_children(hwnd, state);
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// 検索の 1 操作を実行し、見つかった範囲を本文で選択する。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn find_step(hwnd: HWND, step: FindStep) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    // **開いていなければ何もしない。ここは表を組む前**（#2002）。`EN_CHANGE` は
    // `FindBar::close` の `SetWindowTextW`（語の消去）からも飛ぶので、順を逆にすると
    // 「閉じた直後に本文ぶんの表を組んで、すぐ捨てる」が毎回入る（8MiB の本文で 59 ms）。
    if !state.find.as_ref().is_some_and(|f| f.is_open()) {
        return;
    }
    // 表が無ければ組む——ただし**現状ここは通らない**。`open_find` が開くときに必ず組み、
    // `set_content` は表を捨てるのと帯を閉じるのを対で行うので、「開いている ⇒ 表がある」が
    // 保たれている。残してあるのはその不変条件が破れたときの保険で、無いと表が `None` の
    // まま `find_step` が黙って何もしない（検索が反応しない、として現れる）。
    ensure_find_index(state);
    {
        // 本文の表（`find_index`）と検索状態（`find`）と EDIT（`text_body`）を同時に触るので、
        // フィールドごとに分けて借りる。
        let HostState {
            find_index,
            find,
            text_body,
            ..
        } = &mut *state;
        let Some(body) = find_index.as_ref() else {
            return;
        };
        // 開いていることは上で確かめてある。
        let Some(find) = find.as_mut() else {
            return;
        };
        let (sel_start, sel_end) = text_body.as_ref().map(|b| b.selection()).unwrap_or((0, 0));
        let found = match step {
            // 語を伸ばしている間は同じ候補に留まりたいので、選択の**開始**から探す。
            FindStep::Requery => {
                find.recompute(body, sel_start);
                find.current_match()
            }
            // 次は選択の**終端**から。開始から探すといま選んでいる候補自身をまた引いて進まない。
            FindStep::Next => find.go_next(body, sel_end),
            FindStep::Prev => find.go_prev(body, sel_start),
        };
        if let (Some(m), Some(edit)) = (found, text_body.as_ref()) {
            edit.select(m.start, m.end);
        }
    }
    // 件数表示（`3 / 17`）を描き直す。テキスト表示中は内容領域を EDIT が覆っているので、
    // 全体を無効化しても塗り直すのは帯と枠だけになる。
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// ホイール。画像は `Ctrl` でズーム・単体で縦パン、本文は EDIT 自身のスクロールへ委ねる。
///
/// # Safety
/// [`state_of`] と同じ（UI スレッド上でのみ）。
unsafe fn on_mouse_wheel(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return LRESULT(0);
    };
    // 高分解能ホイールは 1 ノッチ未満の delta を送ってくるので、段数で場合分けせず比で扱う。
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    let ctrl = (wparam.0 & MK_CONTROL.0 as usize) != 0;

    // **ホイールの座標はスクリーン座標**（他のマウスメッセージと違う）。
    let (sx, sy) = client_point(lparam);
    let screen = POINT { x: sx, y: sy };

    // ここへ届いた＝カーソルはこのペインの上にある。宛先の決定はメッセージループの
    // [`retarget_wheel`] が両向きとも引き受けるので、ここで「外なら転送」を持たない
    // （2 か所で決めると、片方だけ直したときに向きが食い違う）。
    if let Some(geo) = unsafe { image_geometry(hwnd, state) } {
        let mut pt = screen;
        unsafe {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
        let cursor = geo.to_local((pt.x, pt.y));
        if ctrl {
            let factor = image_view::ZOOM_STEP.powf(delta as f64 / WHEEL_DELTA as f64);
            state.image.zoom_at(geo.view, geo.image, cursor, factor);
        } else {
            let step = wheel_pan_step(state.dpi);
            state
                .image
                .pan(geo.view, geo.image, (0, delta * step / WHEEL_DELTA as i32));
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return LRESULT(0);
    }

    // 本文はカーソル下のペインが回るよう EDIT へ転送する（`retarget_wheel` がここへ宛先を
    // 振り替えてくるのは、ホストにフォーカスが無いときも回せるようにするため）。
    if state.shows_text()
        && let Some(body) = state.text_body.as_ref()
    {
        unsafe {
            SendMessageW(body.hwnd(), WM_MOUSEWHEEL, Some(wparam), Some(lparam));
        }
    }
    LRESULT(0)
}

/// 詳細ストリップの高さ（上下パディング＋見出し＋行数×行高）。
fn details_region_height(dpi: u32, rows: usize) -> i32 {
    let lh = line_height(dpi);
    let pad = padding(dpi);
    let title_h = lh + lh / 3;
    pad + title_h + rows as i32 * lh + pad
}

fn padding(dpi: u32) -> i32 {
    PADDING * dpi as i32 / 96
}

fn line_height(dpi: u32) -> i32 {
    20 * dpi as i32 / 96
}

fn icon_size(dpi: u32) -> i32 {
    META_ICON_SIZE * dpi as i32 / 96
}

// ─── IPreviewHandler ホスティング（#849 / #1363） ─────────────────────────────

/// ハンドラーで表示を始めるのに要るもの（[`PreviewContent::Handler`] からファイルパスを
/// 除いたもの。パスはローダーが持つ）。
struct HandlerStart {
    clsid: u128,
    tempdir: Option<tempfile::TempDir>,
    loading: String,
    fallback: Box<PreviewContent>,
    unresponsive_fallback: Box<PreviewContent>,
}

/// ホストのクライアント矩形を受けてローダーを作る（テストでは偽物を返す）。
type LoaderFactory = Box<dyn FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader>>;

/// 上限に当たって保留した表示の要求（#2482）。始めるときの矩形はそのときのペインに合わせる
/// ので、ローダーは作らずに作り方を持っておく。
struct PendingHandler {
    req: HandlerStart,
    loader: LoaderFactory,
}

/// ワーカースレッドでハンドラーの生成を始め、その間に出す内容を返す（#1363）。
///
/// 応答しなかったハンドラー（隔離中の CLSID）なら、スレッドを立てずに
/// `unresponsive_fallback` を返す。同じハンドラーの生成が上限まで走っていれば、スレッドを
/// 立てずに保留して「読み込み中」を返す（#2482、[`resume_pending`] が後で始める）。
/// スレッドを立てられなかったときは `fallback`。
fn start_handler(
    host: HWND,
    state: &mut HostState,
    req: HandlerStart,
    loader: impl FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader> + 'static,
    now: std::time::Instant,
) -> PreviewContent {
    use handler_session::Begin;

    state.pending_handler = None;
    match state.handler_sessions.begin(req.clsid, now) {
        Begin::Start(id) => spawn_session(host, state, id, req, loader),
        Begin::Quarantined => {
            log::debug!("preview: handler quarantined clsid={:032x}", req.clsid);
            *req.unresponsive_fallback
        }
        Begin::Deferred => {
            log::debug!("preview: handler deferred clsid={:032x}", req.clsid);
            let loading = PreviewContent::Message(req.loading.clone());
            state.pending_handler = Some(PendingHandler {
                req,
                loader: Box::new(loader),
            });
            loading
        }
    }
}

/// 保留していた要求を、先行の決着を受けて進める（#2482）。`on_handler_done` /
/// `on_handler_watch` の後で呼ぶ。
fn resume_pending(host: HWND, state: &mut HostState, now: std::time::Instant) {
    use handler_session::Pending;

    match state.handler_sessions.poll_pending(now) {
        Pending::Idle | Pending::Waiting => {}
        Pending::Start(id) => {
            let Some(PendingHandler { req, loader }) = state.pending_handler.take() else {
                // 表と取っ手は同時に立て・同時に落とすので来ない。来ても始めるものが無い。
                state.handler_sessions.abandon(id);
                return;
            };
            log::debug!("preview: deferred handler starts id={id}");
            state.content = spawn_session(host, state, id, req, loader);
            // スレッドを立てられず `fallback` になったときに備えて描き直す（読み込み中のままなら
            // 同じ絵になるだけ）。
            // SAFETY: 自窓の再描画を要求するだけ。
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
            if state.active_handler.is_none() {
                notify_settled(host);
            }
        }
        Pending::Quarantined => {
            if let Some(PendingHandler { req, .. }) = state.pending_handler.take() {
                log::debug!(
                    "preview: deferred handler quarantined clsid={:032x}",
                    req.clsid
                );
                state.content = *req.unresponsive_fallback;
            }
            // SAFETY: 自窓の再描画を要求するだけ。
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
            notify_settled(host);
        }
    }
}

/// 表へ載せた `id` のワーカーを立て、その間に出す内容を返す。立てられなければ表から外して
/// `fallback` を返す。
fn spawn_session(
    host: HWND,
    state: &mut HostState,
    id: handler_session::SessionId,
    req: HandlerStart,
    loader: impl FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader>,
) -> PreviewContent {
    use handler_session::{HandlerSession, post_done_to};

    let HandlerStart {
        clsid: _,
        tempdir,
        loading,
        fallback,
        unresponsive_fallback,
    } = req;
    let mut rect = RECT::default();
    // SAFETY: UI スレッドから自窓のクライアント矩形を読むだけ。
    unsafe {
        let _ = GetClientRect(host, &mut rect);
    }
    // タブ帯（#1507）の下だけをハンドラーへ渡す。
    let rect = info_view::body_client(&rect, state.dpi);
    match HandlerSession::start(id, loader(rect), tempdir, post_done_to(host, id)) {
        Ok(session) => {
            state.active_handler = Some(HostedHandler {
                session,
                fallback: Some(fallback),
                unresponsive_fallback: Some(unresponsive_fallback),
                shown: false,
            });
            arm_watch(host, state);
            PreviewContent::Message(loading)
        }
        Err(e) => {
            log::warn!("preview: failed to spawn handler worker: {e}");
            // 締切の表からも外す。残すと完了が永遠に届かず、その CLSID を恒久に隔離する。
            state.handler_sessions.abandon(id);
            *fallback
        }
    }
}

/// ワーカーが生成を終えた（[`handler_session::NFPV_HANDLER_DONE`]）。
fn on_handler_done(
    host: HWND,
    state: &mut HostState,
    id: handler_session::SessionId,
    now: std::time::Instant,
) {
    use handler_session::{DoneAction, Outcome};

    let ok = match state.active_handler.as_ref() {
        Some(h) if h.session.id() == id => h.session.outcome() == Outcome::Ok,
        // 手放した後のセッション。成否を問わず映さないので、表には「戻ってきた」ことだけ
        // 伝えればよい（放棄したものなら隔離が解ける）。
        _ => false,
    };
    let action = state.handler_sessions.on_done(id, ok);
    log::debug!("preview: handler done id={id} ok={ok} action={action:?}");
    match action {
        DoneAction::Show => {
            let dpi = state.dpi;
            if let Some(h) = state.active_handler.as_mut() {
                h.shown = true;
                let mut rc = RECT::default();
                // SAFETY: UI スレッドから自窓のクライアント矩形を読むだけ。
                unsafe {
                    let _ = GetClientRect(host, &mut rc);
                }
                // 生成中にペインの大きさが変わっていても合うよう、見せる前に矩形を送り直す。
                h.session.set_bounds(info_view::body_client(&rc, dpi));
                h.session.show();
                // 読み込み中にペインへフォーカスが来ていたら、見せたところでハンドラーへ渡す
                // （`WM_SETFOCUS` は見せる前には渡さないので、ここで追いつかせる）。
                // SAFETY: UI スレッドでフォーカスの持ち主を読むだけ。
                if unsafe { GetFocus() } == host {
                    h.session.set_focus();
                }
            }
        }
        DoneAction::Fallback => {
            log::debug!("preview: handler failed id={id}; showing fallback");
            let fallback = state
                .active_handler
                .take()
                .and_then(|mut h| h.fallback.take());
            if let Some(content) = fallback {
                state.content = *content;
            }
            // SAFETY: 自窓の再描画を要求するだけ。
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
        }
        DoneAction::Discard => {}
    }
    if matches!(action, DoneAction::Show | DoneAction::Fallback) {
        notify_settled(host);
    }
    // 先行が戻って枠が空いたなら、保留していた要求を始める（#2482）。
    resume_pending(host, state, now);
    stop_watch_if_idle(host, state);
}

/// 締切の見回り（[`handler_session::HANDLER_WATCH_TIMER`]）。
fn on_handler_watch(host: HWND, state: &mut HostState, now: std::time::Instant) {
    if let Some(id) = state.handler_sessions.on_tick(now) {
        log::debug!("preview: handler timed out id={id}; showing unresponsive fallback");
        // 映すべきセッションが応答しなかった。取っ手を落とし（holder を隠して Unload を投函。
        // ワーカーが戻ってくればそれを拾って片付ける）、応答なしの表示へ切り替える。
        if let Some(mut h) = state.active_handler.take_if(|h| h.session.id() == id)
            && let Some(content) = h.unresponsive_fallback.take()
        {
            state.content = *content;
        }
        // SAFETY: 自窓の再描画を要求するだけ。
        unsafe {
            let _ = InvalidateRect(Some(host), None, true);
        }
        notify_settled(host);
    }
    // 先行が締切を過ぎて隔離されたなら、保留していた要求も応答なしへ落とす（#2482）。
    resume_pending(host, state, now);
    stop_watch_if_idle(host, state);
}

/// 締切の見回りを張る。**張ってあれば張り直さない**——同じ ID への `SetTimer` は経過を
/// 0 へ戻すので、見回りの間隔より速く選択を送り続けると `WM_TIMER` が一度も鳴らず、
/// 締切を過ぎた読み込みが隔離されないまま宙吊りのスレッドが積み上がる（PR レビュー P2）。
fn arm_watch(host: HWND, state: &mut HostState) {
    if state.watch_armed {
        return;
    }
    state.watch_armed = true;
    #[cfg(test)]
    {
        state.watch_arm_count += 1;
    }
    // SAFETY: 自窓へのタイマー。
    unsafe {
        SetTimer(
            Some(host),
            handler_session::HANDLER_WATCH_TIMER,
            handler_session::HANDLER_WATCH_INTERVAL_MS,
            None,
        );
    }
}

fn stop_watch_if_idle(host: HWND, state: &mut HostState) {
    if state.watch_armed && !state.handler_sessions.is_watching() {
        state.watch_armed = false;
        // SAFETY: 自窓のタイマーを止めるだけ。
        unsafe {
            let _ = KillTimer(Some(host), handler_session::HANDLER_WATCH_TIMER);
        }
    }
}

/// 映しているタブに対応するペインの名前（#2618）。メニューの呼び名（「詳細ペイン」「プレビュー」）
/// に揃える。［プレビュー］の間はタブ帯が MSAA に出ない（`accessible` のモジュール冒頭）ので、
/// どちらを映しているかを支援技術へ伝えるのはこの名前だけになる。
fn pane_accessible_name(tab: SidePaneTab) -> String {
    match tab {
        SidePaneTab::Details => crate::fl!("acc-name-info-pane"),
        SidePaneTab::Preview => crate::fl!("acc-name-preview-pane"),
    }
}

#[cfg(test)]
thread_local! {
    /// このスレッドで送った `EVENT_OBJECT_NAMECHANGE` の数（#2618）。WinEvent はテストから
    /// 受け取れないので、送出の直後で数えて「変わったときだけ送る」を表明する。
    pub(super) static NAME_CHANGES_SENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// タブ帯のクリックで、切り替え先のタブをメイン窓へ知らせる（#1507）。
///
/// `WM_COMMAND` は使わない（コマンド id を起こすとコマンドパレットにも並ぶ）。切り替えの実処理
/// （ジョブの取り消し・内容の手放し・永続化する状態の更新）は `WindowState` を持つ側が行う。
fn post_info_pane_select(host: HWND, tab: SidePaneTab) {
    use crate::presentation::windows::main_window::app_message::InfoPaneAction;
    post_info_pane_action(host, InfoPaneAction::SelectTab(tab));
}

/// 詳細タブのタグのチップのクリックを、メイン窓へ知らせる（#1507）。
///
/// 「＋」はポップアップを開く操作だが、**ここでは開かず投函だけ**する（`&mut WindowState` を握る
/// 経路でモーダルループへ入らない, #1725）。アンカーは「＋」の左下をスクリーン座標へ直したもの。
fn post_info_pane_chip(host: HWND, state: &HostState, chip: info_view::ChipRect) {
    use crate::presentation::windows::main_window::app_message::InfoPaneAction;
    use info_view::ChipKind;
    let tag_id = |index: usize| {
        state
            .info
            .as_ref()
            .and_then(|info| info.tags.as_ref())
            .and_then(|section| section.tags.get(index))
            .map(|tag| crate::domain::tag::TagId::new(tag.id.clone()))
    };
    let action = match chip.kind {
        ChipKind::Open(i) => tag_id(i).map(InfoPaneAction::OpenTag),
        ChipKind::Remove(i) => tag_id(i).map(InfoPaneAction::RemoveTag),
        ChipKind::Add => {
            let mut anchor = POINT {
                x: chip.rect.left,
                y: chip.rect.bottom,
            };
            // SAFETY: 有効なウィンドウハンドルと書き込み先の POINT。
            let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(host, &mut anchor) };
            Some(InfoPaneAction::AddTag {
                screen_x: anchor.x,
                screen_y: anchor.y,
            })
        }
    };
    if let Some(action) = action {
        post_info_pane_action(host, action);
    }
}

fn post_info_pane_action(
    host: HWND,
    action: crate::presentation::windows::main_window::app_message::InfoPaneAction,
) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    if let Some(top) = notify_target(host) {
        post_app_message(top, AppMessage::InfoPaneAction(action));
    }
}

/// ハンドラーの生成が決着したことをメイン窓へ知らせる（スライドショーの間隔の数え直し）。
fn notify_settled(host: HWND) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    if let Some(top) = notify_target(host) {
        post_app_message(top, AppMessage::PreviewHandlerSettled);
    }
}

/// ホストからの通知（`AppMessage`）の宛先＝主窓（#1443）。
///
/// **`GA_ROOT` ではなく `GA_ROOTOWNER` で辿る。** 右ドックではホストは主窓の直接の子なので
/// どちらでも主窓に着くが、フローティングの別窓（[`super::preview_window`]）の中では
/// `GA_ROOT` が別窓そのものを返し、`WindowState` を持たない窓へ投函して黙って消える。
/// 親を辿り尽くしたあとオーナーへ進む `GA_ROOTOWNER` なら、どちらの器でも主窓に着く。
pub(crate) fn notify_target(host: HWND) -> Option<HWND> {
    // SAFETY: 祖先を引くだけ。
    let top = unsafe { GetAncestor(host, GA_ROOTOWNER) };
    (!top.0.is_null() && top != host).then_some(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};
    use windows::Win32::Graphics::Gdi::{GetObjectW, LOGFONTW};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    fn light() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false)
    }

    fn dark() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT), true)
    }

    /// ハイコントラスト黒に近い合成システム配色。`GetSysColor` に依存せず導出規則だけを見る。
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        }
    }

    fn high_contrast() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::high_contrast(high_contrast_sys()), false)
    }

    /// チャンネル和。明暗の向きを見るためだけに使う（`COLORREF` = 0x00BBGGRR）。
    fn brightness(c: COLORREF) -> u32 {
        (c.0 & 0xFF) + ((c.0 >> 8) & 0xFF) + ((c.0 >> 16) & 0xFF)
    }

    #[test]
    fn every_palette_separates_the_face_from_what_is_drawn_on_it() {
        // 受け入れ条件の核心: どのモードでもプレースホルダーの文字・区切り線が地に埋もれないこと。
        for (name, colors) in [
            ("light", light()),
            ("dark", dark()),
            ("hc", high_contrast()),
        ] {
            assert_ne!(colors.bg, colors.text, "{name}: 本文が地と同色");
            assert_ne!(colors.bg, colors.muted, "{name}: 補助テキストが地と同色");
            assert_ne!(colors.bg, colors.border, "{name}: 区切り線が地と同色");
        }
    }

    #[test]
    fn dark_mode_darkens_the_face_and_lightens_the_text() {
        // 元の不具合は「ダークで白い面が残る」。地はライトより暗く、文字は明るい側へ動く。
        assert!(brightness(dark().bg) < brightness(light().bg));
        assert!(brightness(dark().text) > brightness(light().text));
    }

    #[test]
    fn high_contrast_is_a_plain_copy_of_the_system_colors() {
        // ハイコントラストへ独自色を持ち込まない。装飾も、色でしか区別できない多値も無いので、
        // トークン（＝`GetSysColor` の写し）をそのまま使えば足りる。
        let sys = high_contrast_sys();
        let hc = high_contrast();
        assert_eq!(hc.bg, sys.window);
        assert_eq!(hc.text, sys.window_text);
        // 補助テキストも弱めない（弱めた瞬間にハイコントラストの意味が消える）。
        assert_eq!(hc.muted, sys.window_text);
        assert_eq!(hc.border, sys.window_text);
    }

    /// 生存中のフォントの `lfHeight`。ハンドルが既に解放されていれば `None`。
    fn font_height(font: HFONT) -> Option<i32> {
        let mut lf = LOGFONTW::default();
        let read = unsafe {
            GetObjectW(
                HGDIOBJ(font.0),
                std::mem::size_of::<LOGFONTW>() as i32,
                Some(&mut lf as *mut LOGFONTW as *mut _),
            )
        };
        (read > 0).then_some(lf.lfHeight)
    }

    #[test]
    fn update_dpi_rebuilds_both_fonts_at_the_new_scale() {
        // 元の不具合は「生成時の DPI で固定」。両フォントとも新しいスケールで作り直される。
        let mut fonts = HostFonts::for_dpi(96);
        let (mono, ui) = (fonts.mono.expect("mono"), fonts.ui.expect("ui"));
        assert_eq!(font_height(mono), Some(-13));
        // UI は一覧と同じタイプランプの Body（14px, #1507）。13px はフォントリンク先の日本語だけが
        // 膨らみ、ラベルと値の大きさが揃わなかった。
        assert_eq!(font_height(ui), Some(-14));

        fonts.update_dpi(144);
        assert_eq!(
            font_height(fonts.mono.expect("mono")),
            Some(-(13 * 144 / 96))
        );
        assert_eq!(font_height(fonts.ui.expect("ui")), Some(-(14 * 144 / 96)));
    }

    #[test]
    fn dropping_the_fonts_releases_both_handles() {
        // 受け入れ条件「DPI 切替を繰り返しても GDI ハンドルが増えない」の裏付け。差し替えは
        // `*self = …` なので、旧ハンドルの解放はこの Drop に一本化されている。
        let fonts = HostFonts::for_dpi(96);
        let (mono, ui) = (fonts.mono.expect("mono"), fonts.ui.expect("ui"));
        drop(fonts);
        // 解放後は GetObjectW が失敗する（直後に読むので、ハンドル値が再利用される隙は無い）。
        assert_eq!(font_height(mono), None);
        assert_eq!(font_height(ui), None);
    }

    #[test]
    fn dpi_moves_the_layout_not_only_the_glyph_size() {
        // DPI を配る理由。文字サイズだけなら再描画で済むが、余白・アイコン・行高・詳細ストリップ
        // 高（＝内容領域の下端 `content_bottom`）も動くので、追随しないと境界がずれる。
        assert!(padding(144) > padding(96));
        assert!(icon_size(144) > icon_size(96));
        assert!(line_height(144) > line_height(96));
        assert!(details_region_height(144, 3) > details_region_height(96, 3));
    }

    /// クラスカーソルが矢印であること（#1746）。
    ///
    /// `hCursor` が NULL だと `DefWindowProc` は `WM_SETCURSOR` で `SetCursor` を呼ばず、この窓へ
    /// 入る直前のカーソル形が残る。ペインは常にクライアント右端＝窓の右リサイズ枠と接するので、
    /// 枠から入った `IDC_SIZEWE` がペイン全域に残っていた。窓を作らずクラスの登録内容を直接読む
    /// ので、テーマもオーナー窓も要らない。症状そのものは実カーソルを運ぶ実機検証で見る。
    #[test]
    fn preview_host_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("プレビューホストのクラスが登録されている");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "クラスカーソルが矢印でないと、右リサイズ枠から入ったリサイズカーソルがペイン内に残る"
        );
    }

    /// クラスが `CS_DBLCLKS` を持つこと（#1362）。
    ///
    /// これが無いと `WM_LBUTTONDBLCLK` は**一度も届かず**、素早い 2 回の `WM_LBUTTONDOWN` に
    /// なる。画像のフィット⇄等倍だけが無反応になり、クリックでのフォーカス取得は動くので
    /// 「ダブルクリックの実装が悪い」に見える。
    #[test]
    fn preview_host_class_receives_double_clicks() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("プレビューホストのクラスが登録されている");
        assert!(
            wc.style.contains(CS_DBLCLKS),
            "CS_DBLCLKS が無いとダブルクリックは 2 回の WM_LBUTTONDOWN になる"
        );
    }

    // ─── ホイールの宛先（#1362） ──────────────────────────────────────────────

    /// ホイールの振り替えは**両向き**にある。
    ///
    /// 片方（外→ペイン）だけだと、本文をクリックしてフォーカスを渡したあと一覧の上で回しても
    /// 本文がスクロールする（PR#2001 のレビュー指摘）。表の全 8 通りを固定して、どちらかの向きを
    /// 落とす変更で落ちるようにする。
    #[test]
    fn the_wheel_is_retargeted_in_both_directions() {
        // (カーソル下がペイン, 現在の宛先がペイン, 同じトップレベル) → 振り替えるか
        let cases = [
            // カーソルがペインの上 → こちらへ寄せる（#1257 と同型）。
            ((true, false, true), true),
            ((true, true, true), true),
            // カーソルが外で宛先がペイン → 向こうへ返す（#1362 で新しく到達する向き）。
            ((false, true, true), true),
            // どちらもペインでないなら触らない（他コントロールの経路の意味を変えない）。
            ((false, false, true), false),
            // **別のトップレベル窓が絡む組み合わせはすべて触らない。** 向きに依らない
            // （寄せる側だけ素通しにすると、別プロセスの NextFiler のペインへ宛先を移して
            // ホイールが消える）。
            ((true, false, false), false),
            ((true, true, false), false),
            ((false, true, false), false),
            ((false, false, false), false),
        ];
        for ((under, current, same), expected) in cases {
            assert_eq!(
                should_retarget_wheel(under, current, same),
                expected,
                "under_is_pane={under} current_is_pane={current} same_top_level={same}"
            );
        }
    }

    /// 別のトップレベル窓（他プロセスを含む）へは宛先を渡さない——**向きに依らず**。
    ///
    /// `DispatchMessage` は他スレッドの窓へ届けられないので、宛先にした時点でそのホイールは
    /// 黙って消える。ペインの判別はクラス名で行う以上「カーソル下がペイン」は**別プロセスの
    /// NextFiler のペイン**でも真になり得るので、寄せる側にも同じ関門が要る。
    ///
    /// 以前はこの検査が `current_is_pane` の 1 通りしか見ておらず、**名前が主張している範囲より
    /// 狭い**まま通っていた（PR#2001 のレビュー指摘）。`under_is_pane` 側の 2 通りを足す。
    #[test]
    fn the_wheel_never_leaves_this_top_level_window() {
        for (under, current) in [(false, true), (true, false), (true, true)] {
            assert!(
                !should_retarget_wheel(under, current, false),
                "under_is_pane={under} current_is_pane={current} で別窓へ渡している"
            );
        }
    }

    // ─── 割り付け（#1362） ────────────────────────────────────────────────────

    const DPI: u32 = 96;

    fn client() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 400,
        }
    }

    /// 検索バーも詳細も無いときの割り付けは #796 以前と同じ（非回帰）。
    ///
    /// 期待値を式ではなく「クライアント矩形から余白を引いた値」で書く。式で書くと
    /// `compute_layout` の写しになり、両方が同じ向きに壊れても通ってしまう。
    #[test]
    fn a_bare_pane_gives_the_whole_client_to_the_content() {
        let rc = client();
        let l = compute_layout(&rc, DPI, None, false);
        assert_eq!(l.content.top, PADDING);
        assert_eq!(l.content.bottom, 400 - PADDING);
        assert_eq!(l.content.left, 1 + PADDING, "左端の区切り線のぶん内側");
        assert_eq!(l.content.right, 300 - PADDING);
        assert_eq!(l.find_strip, None);
        assert_eq!(l.details_top, None);
    }

    /// 検索バーを開くと**内容領域がその高さぶん縮む**。
    ///
    /// ここがずれると、本文の EDIT が帯の下へめり込んで入力欄が隠れる（描画は帯を上書きしない
    /// ので、症状は「入力欄が見えないのに打鍵は効く」になる）。
    #[test]
    fn opening_the_find_bar_shrinks_the_content_by_its_height() {
        let rc = client();
        let closed = compute_layout(&rc, DPI, None, false);
        let open = compute_layout(&rc, DPI, None, true);
        let strip = open.find_strip.expect("開いていれば帯がある");
        assert_eq!(
            closed.content.bottom - open.content.bottom,
            find_strip_height(DPI),
            "縮む量は帯の高さちょうど"
        );
        assert_eq!(strip.top, open.content.bottom + PADDING);
        assert_eq!(strip.bottom, rc.bottom, "詳細が無ければ帯は最下端まで");
    }

    /// 詳細ストリップと検索バーが両方あるときは、下から詳細 → 検索 → 内容の順に積む。
    #[test]
    fn the_find_bar_sits_between_the_content_and_the_details_strip() {
        let rc = client();
        let l = compute_layout(&rc, DPI, Some(3), true);
        let strip = l.find_strip.expect("帯");
        let details_top = l.details_top.expect("詳細");
        assert_eq!(details_top, rc.bottom - details_region_height(DPI, 3));
        assert_eq!(strip.bottom, details_top, "帯の下端は詳細の上端");
        assert_eq!(strip.top, strip.bottom - find_strip_height(DPI));
        assert!(l.content.bottom <= strip.top, "内容は帯より上");
    }

    /// 入力欄と件数表示は重ならず、どちらも帯の内側に収まる。
    #[test]
    fn the_input_and_the_counter_share_the_strip_without_overlapping() {
        let rc = client();
        let l = compute_layout(&rc, DPI, None, true);
        let strip = l.find_strip.expect("帯");
        let input = l.find_input.expect("入力欄");
        let status = l.find_status.expect("件数");
        assert!(input.left >= strip.left, "入力欄が帯の左からはみ出さない");
        assert!(input.right <= status.left, "入力欄と件数が重ならない");
        assert!(status.right <= strip.right, "件数が帯の右からはみ出さない");
        assert!(input.top >= strip.top && input.bottom <= strip.bottom);
    }

    /// ペインを極端に狭めても矩形が反転しない（幅が負になると `MoveWindow` が暴れる）。
    ///
    /// 利用者はスプリッターでペインを潰せるので、ここは到達しうる。
    #[test]
    fn a_very_narrow_pane_never_produces_an_inverted_rect() {
        for width in [0, 1, 8, 40, 100] {
            let rc = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 400,
            };
            let l = compute_layout(&rc, DPI, Some(2), true);
            let input = l.find_input.expect("入力欄");
            let status = l.find_status.expect("件数");
            let why = format!("width={width}");
            assert!(input.right >= input.left, "{why}: 入力欄");
            assert!(status.right >= status.left, "{why}: 件数");
            assert!(l.content.right >= l.content.left, "{why}: 内容");
            assert!(l.content.bottom >= l.content.top, "{why}: 内容の高さ");
        }
    }

    /// ペインが低すぎて帯も詳細も入らないときも、矩形は上下反転しない。
    #[test]
    fn a_very_short_pane_never_produces_an_inverted_rect() {
        for height in [0, 1, 10, 60] {
            let rc = RECT {
                left: 0,
                top: 0,
                right: 300,
                bottom: height,
            };
            let l = compute_layout(&rc, DPI, Some(4), true);
            let why = format!("height={height}");
            assert!(l.content.bottom >= l.content.top, "{why}: 内容");
            let strip = l.find_strip.expect("帯");
            assert!(strip.bottom >= strip.top, "{why}: 帯");
            let input = l.find_input.expect("入力欄");
            assert!(input.bottom >= input.top, "{why}: 入力欄");
        }
    }

    /// DPI が上がると帯も余白も一緒に伸びる（#1126 と同じ規則）。
    #[test]
    fn the_find_bar_scales_with_dpi() {
        let rc = client();
        let base = compute_layout(&rc, 96, None, true);
        let hi = compute_layout(&rc, 144, None, true);
        assert!(
            find_strip_height(144) > find_strip_height(96),
            "帯の高さが DPI で伸びる"
        );
        assert!(
            hi.content.bottom < base.content.bottom,
            "帯が高くなったぶん内容が縮む"
        );
        assert!(hi.content.top > base.content.top, "余白も伸びる");
    }

    /// 「見つかりません」の色が件数の淡色と違うこと（#1362）。
    ///
    /// 同じ色にすると 0 件を見落とす。**ハイコントラストは対象外**——系統色がすべて同じ値へ
    /// 潰れるのが仕様（#905）で、そこは文言が区別を担う。
    #[test]
    fn the_no_match_color_differs_from_the_counter_color() {
        for (name, colors) in [("light", light()), ("dark", dark())] {
            assert_ne!(
                colors.warning.0, colors.muted.0,
                "{name}: 一致 0 件が件数と同じ色だと見落とす"
            );
        }
    }

    /// 明暗のフラグがそのまま配色へ載ること。子コントロールのスクロールバーはこの値でしか
    /// 切り替えられない（`WM_CTLCOLOR*` は非クライアント側に効かない）。
    ///
    /// ハイコントラストで暗色化しないことは**ここでは見ない**——`from_tokens` へ `false` を
    /// 渡して `false` が返ることを確かめても、渡した引数を検算しているだけ（`0 == 0`）になる。
    /// その保証は導出元にあるので、`Theme::is_dark` 側のテストが持つ
    /// （`theme::tests::high_contrast_never_reports_dark`）。
    #[test]
    fn the_dark_flag_is_carried_into_the_palette() {
        assert!(!light().dark);
        assert!(dark().dark);
    }

    // ---- DIB の橋渡し（#1488）----
    //
    // `orientation.rs` の並べ替えは純関数として 8 通り固定してあるが、**寸法・stride・上下の
    // 向きを解釈する側**は Win32 に触れるためそちらでは測れない。ここは `CreateDIBSection` を
    // 直に叩いて往復させる（同じ `mod tests` が `GetClassInfoW` / `CreateFontW` を直に叩いて
    // いるのと同じ資格）。

    /// 幅 `w` × 高さ `h` のトップダウン DIB を作り、`read_dib_pixels` で読み戻す。
    fn round_trip(pixels: &[u32], w: i32, h: i32) -> Option<Vec<u32>> {
        // SAFETY: 生成した DIB は `OwnedDib` が所有し、この関数を抜けるときに解放される。
        unsafe {
            let dib = create_pbgra_dib(pixels, w, h)?;
            read_dib_pixels(dib.hbitmap, w, h)
        }
    }

    /// 書いた画素がそのまま読み戻る。**幅が 4 の倍数でない場合も含める**——32bpp では行の
    /// 詰め物が入らないが、それを `bmWidthBytes` から読まずに `w * 4` と決め打ちしている実装は
    /// ここで初めて差が出る。
    #[test]
    fn writing_and_reading_a_dib_round_trips_every_pixel() {
        for (w, h) in [(4, 3), (3, 2), (1, 1), (5, 7)] {
            let pixels: Vec<u32> = (0..(w * h) as u32).map(|i| i | 0xFF00_0000).collect();
            assert_eq!(
                round_trip(&pixels, w, h),
                Some(pixels.clone()),
                "{w}x{h} が往復しない"
            );
        }
    }

    /// **`GetObjectW` は上下の向きを教えてくれない**（実測を固定する、#1488）。
    ///
    /// `biHeight` を負（トップダウン）で作った DIB でも、返る `DIBSECTION` の `bmHeight` と
    /// `biHeight` は**どちらも正**になる。[`read_dib_pixels`] が「トップダウンと決めて読む」
    /// 根拠がこれで、最初の実装はここを符号で判別しようとして**常にボトムアップと読み、
    /// 回した絵を毎回上下逆に**していた。
    ///
    /// このテストが落ちたら、それは Windows 側の挙動が変わったということなので、
    /// [`read_dib_pixels`] の doc ごと読み直すこと（判別できるようになったなら防御を戻せる）。
    #[test]
    fn a_dibsection_does_not_report_whether_it_is_top_down() {
        // SAFETY: 生成した DIB は `OwnedDib` が解放する。
        unsafe {
            let dib = create_pbgra_dib(&[0u32; 12], 4, 3).expect("トップダウンで作る");
            let mut ds = DIBSECTION::default();
            let written = GetObjectW(
                HGDIOBJ(dib.hbitmap.0),
                std::mem::size_of::<DIBSECTION>() as i32,
                Some(&mut ds as *mut _ as *mut core::ffi::c_void),
            );
            assert_eq!(written, std::mem::size_of::<DIBSECTION>() as i32);
            assert_eq!(ds.dsBm.bmHeight, 3, "符号が落ちて正で返る");
            assert_eq!(ds.dsBmih.biHeight, 3, "作るときは -3 を渡している");
            assert_eq!(ds.dsBm.bmWidthBytes, 16, "32bpp・幅 4 なので詰め物は無い");
        }
    }

    /// 寸法が食い違うビットマップは読まない（境界外を触らずに `None`）。
    #[test]
    fn a_dib_whose_size_does_not_match_is_rejected() {
        let pixels = vec![0u32; 12];
        // SAFETY: 生成した DIB は `OwnedDib` が解放する。
        unsafe {
            let dib = create_pbgra_dib(&pixels, 4, 3).expect("作れる");
            assert_eq!(read_dib_pixels(dib.hbitmap, 5, 3), None, "幅が違う");
            assert_eq!(read_dib_pixels(dib.hbitmap, 4, 4), None, "高さが違う");
            assert_eq!(read_dib_pixels(dib.hbitmap, 0, 3), None);
            assert_eq!(read_dib_pixels(dib.hbitmap, 4, -3), None);
        }
    }

    /// DIB セクションでないビットマップ（`CreateBitmap` の DDB）は読まない。
    ///
    /// `GetObjectW` は `BITMAP` ぶんしか書かないので戻り値が `DIBSECTION` の大きさに満たない。
    /// ここを「書けた分だけでも使う」と読むと、`bmBits` が null のまま添字を作る。
    #[test]
    fn a_plain_ddb_is_rejected() {
        use windows::Win32::Graphics::Gdi::CreateBitmap;
        // SAFETY: 作ったビットマップはこの関数の最後で削除する。
        unsafe {
            let hbmp = CreateBitmap(4, 3, 1, 32, None);
            assert!(!hbmp.0.is_null(), "DDB を作れる");
            let read = read_dib_pixels(hbmp, 4, 3);
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            assert_eq!(read, None);
        }
    }

    /// 画素が足りない入力からは DIB を作らない（確保だけして中身が未定義になるのを防ぐ）。
    #[test]
    fn creating_a_dib_needs_enough_pixels() {
        // SAFETY: どの経路でもハンドルは作られないか `OwnedDib` が解放する。
        unsafe {
            assert!(create_pbgra_dib(&[0u32; 3], 4, 3).is_none(), "画素不足");
            assert!(create_pbgra_dib(&[0u32; 12], 0, 3).is_none());
            assert!(create_pbgra_dib(&[0u32; 12], 4, 0).is_none());
        }
    }

    /// [`ImageOp`] は `wparam` を往復しても同じ操作になる（#1488）。
    ///
    /// キーのレーンはホストへ私有メッセージで渡すので、ここがずれると**押したキーと違う操作が
    /// 走る**（右回転のつもりが上下反転になる、という壊れ方をする）。`ALL` の並べ替えを
    /// このテストが見張る。
    #[test]
    fn every_image_op_survives_the_wparam_round_trip() {
        for op in ImageOp::ALL {
            assert_eq!(ImageOp::from_wparam(op.to_wparam()), Some(op), "{op:?}");
        }
    }

    /// 範囲外の `wparam` では何もしない。私有メッセージは誰でも送れるので、知らない値で
    /// 既定の操作（`ALL[0]` ＝左回転）へ落ちないことを固定する。
    #[test]
    fn an_unknown_image_op_is_ignored() {
        assert_eq!(ImageOp::from_wparam(WPARAM(ImageOp::ALL.len())), None);
        assert_eq!(ImageOp::from_wparam(WPARAM(usize::MAX)), None);
    }

    /// 向きを変える操作と倍率だけの操作の切り分け。**倍率の 2 つが
    /// `changes_orientation` に混ざると、押すたびに DIB を作り直す**（等倍にするだけで
    /// 画像 1 枚ぶんのコピーが走る）。
    #[test]
    fn only_the_four_orientation_ops_rebuild_the_bitmap() {
        let rebuilding: Vec<ImageOp> = ImageOp::ALL
            .into_iter()
            .filter(|op| op.changes_orientation())
            .collect();
        assert_eq!(
            rebuilding,
            vec![
                ImageOp::RotateLeft,
                ImageOp::RotateRight,
                ImageOp::FlipHorizontal,
                ImageOp::FlipVertical
            ]
        );
    }

    // ─── IPreviewHandler のワーカーとの結線（#1363） ───

    mod handler_wiring {
        use super::super::handler_session::{HANDLER_TIMEOUT, HandlerLoader, HostedOps, Outcome};
        use super::*;
        use std::sync::atomic::AtomicIsize;
        use std::sync::mpsc::{Receiver, Sender, channel};
        use std::time::Instant;
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        const CLSID: u128 = 0x1363;
        const OTHER_CLSID: u128 = 0x2482;

        struct NoopOps;
        impl HostedOps for NoopOps {
            fn set_rect(&self, _: RECT) {}
            fn set_focus(&self) {}
            fn unload(self: Box<Self>) {}
        }

        /// 即座に成否を返す偽のローダー。
        struct Immediate(bool);
        impl HandlerLoader for Immediate {
            fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
                self.0.then(|| Box::new(NoopOps) as Box<dyn HostedOps>)
            }
        }

        /// 合図が来るまで戻らない偽のローダー（応答しないハンドラー）。
        struct Gated(Receiver<()>);
        impl HandlerLoader for Gated {
            fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
                self.0
                    .recv()
                    .ok()
                    .map(|_| Box::new(NoopOps) as Box<dyn HostedOps>)
            }
        }

        fn meta(title: &str) -> Box<PreviewContent> {
            Box::new(PreviewContent::Meta {
                icon_path: None,
                title: title.into(),
                lines: Vec::new(),
            })
        }

        fn req_for(clsid: u128) -> HandlerStart {
            HandlerStart {
                clsid,
                tempdir: None,
                loading: "loading".into(),
                fallback: meta("failed"),
                unresponsive_fallback: meta("unresponsive"),
            }
        }

        /// 内容の見出し（メタならタイトル、メッセージならその文言）。
        fn label(content: &PreviewContent) -> &str {
            match content {
                PreviewContent::Meta { title, .. } => title,
                PreviewContent::Message(m) => m,
                _ => "<other>",
            }
        }

        fn host() -> PreviewHost {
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
            PreviewHost::create(parent, light()).expect("プレビューホスト")
        }

        /// `start_handler` を通して表示を始め、ホストの内容へ載せる（`set_content` と同じ形）。
        fn start(host: &PreviewHost, loader: Box<dyn HandlerLoader>, now: Instant) {
            start_for(host, CLSID, loader, now);
        }

        fn start_for(
            host: &PreviewHost,
            clsid: u128,
            loader: Box<dyn HandlerLoader>,
            now: Instant,
        ) {
            let state = unsafe { &mut *host.state };
            // `set_content` と同じく、前の表示を手放してから始める。
            state.handler_sessions.release_current();
            state.active_handler = None;
            state.pending_handler = None;
            state.content = start_handler(host.hwnd, state, req_for(clsid), move |_| loader, now);
        }

        // ホストの状態は窓が所有する生ポインタの先にある（本体の wnd_proc と同じ持ち方）。
        // テストは 1 スレッドで、返した参照を同時に 2 つ持たない。
        #[allow(clippy::mut_from_ref)]
        fn state(host: &PreviewHost) -> &mut HostState {
            unsafe { &mut *host.state }
        }

        fn current_id(host: &PreviewHost) -> u64 {
            state(host)
                .active_handler
                .as_ref()
                .expect("生成中の取っ手")
                .session
                .id()
        }

        fn wait_settled(host: &PreviewHost) {
            crate::tests::wait::until(
                || {
                    state(host)
                        .active_handler
                        .as_ref()
                        .is_some_and(|h| h.session.outcome() != Outcome::Pending)
                },
                "ワーカーの完了",
            );
        }

        #[test]
        fn failed_handler_shows_its_fallback_and_stops_watching() {
            let host = host();
            start(&host, Box::new(Immediate(false)), Instant::now());
            assert_eq!(label(&state(&host).content), "loading");
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert_eq!(label(&state(&host).content), "failed");
            assert!(state(&host).active_handler.is_none());
            assert!(!state(&host).handler_sessions.is_watching());
        }

        #[test]
        fn successful_handler_is_shown() {
            let host = host();
            start(&host, Box::new(Immediate(true)), Instant::now());
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert!(
                state(&host)
                    .active_handler
                    .as_ref()
                    .is_some_and(|h| h.shown)
            );
            assert!(!state(&host).handler_sessions.is_watching());
        }

        /// 見回りを張ったまま次の表示を始めても張り直さない（張り直すと経過が 0 に戻り、速く
        /// 送り続ける間は締切を一度も見回れない。PR レビュー P2）。
        #[test]
        fn starting_while_watching_does_not_rearm_the_watch() {
            let host = host();
            let (gate_a, rx_a) = channel();
            let (gate_b, rx_b) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx_a)), t0);
            assert_eq!(state(&host).watch_arm_count, 1);
            // 同じハンドラーだと保留されて（#2482）張る機会自体が無いので、別のハンドラーで始める。
            start_for(&host, OTHER_CLSID, Box::new(Gated(rx_b)), t0);
            assert!(state(&host).pending_handler.is_none());
            assert_eq!(state(&host).watch_arm_count, 1, "張ってあれば張り直さない");

            // 両方が締切を過ぎて放棄されれば見回りは止まり、次の開始でまた張る。
            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert!(!state(&host).watch_armed);
            gate_a.send(()).unwrap();
            gate_b.send(()).unwrap();
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            // CLSID は隔離中なので始まらない。張らない。
            assert_eq!(state(&host).watch_arm_count, 1);
        }

        /// 生成を待っている間だけ「待っている」と答える（スライドショーはその間送らない）。
        #[test]
        fn awaiting_handler_until_settled() {
            let host = host();
            assert!(!host.is_awaiting_handler());
            start(&host, Box::new(Immediate(true)), Instant::now());
            assert!(host.is_awaiting_handler());
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert!(!host.is_awaiting_handler());
        }

        #[test]
        fn completion_after_replacement_is_ignored() {
            let mut host = host();
            start(&host, Box::new(Immediate(true)), Instant::now());
            let id = current_id(&host);
            host.set_content(PreviewContent::Message("other".into()));
            assert!(state(&host).active_handler.is_none());
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert_eq!(label(&state(&host).content), "other");
            assert!(state(&host).active_handler.is_none());
        }

        #[test]
        fn unresponsive_handler_times_out_quarantines_then_recovers() {
            let host = host();
            let (gate, rx): (Sender<()>, Receiver<()>) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let id = current_id(&host);

            // 締切の直前は何も起きない。
            on_handler_watch(
                host.hwnd,
                state(&host),
                t0 + HANDLER_TIMEOUT - std::time::Duration::from_millis(1),
            );
            assert_eq!(label(&state(&host).content), "loading");

            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).active_handler.is_none());

            // 戻ってくるまでは同じハンドラーを呼ばない（スレッドを立てない）。
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).active_handler.is_none());

            // 戻ってきたら隔離が解け、次は普通に始まる。
            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "loading");
            assert!(state(&host).active_handler.is_some());
        }

        /// 同じハンドラーの生成が走っている間の要求はスレッドを立てずに保留し、先行が戻ったら
        /// **最後の要求だけ**を始める（#2482）。保留を始め直さないと、最後に選んだファイルが
        /// 「読み込み中」のまま残る。
        #[test]
        fn same_clsid_while_loading_waits_then_shows_latest() {
            let host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let first = current_id(&host);

            // 中間（失敗するローダー）は最後の要求に上書きされ、始まらない。
            start(&host, Box::new(Immediate(false)), t0);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(
                state(&host).active_handler.is_none(),
                "スレッドを立てていない"
            );
            assert!(state(&host).pending_handler.is_some());
            assert_eq!(label(&state(&host).content), "loading");
            assert!(
                host.is_awaiting_handler(),
                "保留中もスライドショーを送らない"
            );

            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), first, t0);
            assert!(state(&host).pending_handler.is_none());
            let latest = current_id(&host);
            assert_ne!(latest, first);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), latest, t0);
            assert!(
                state(&host)
                    .active_handler
                    .as_ref()
                    .is_some_and(|h| h.shown),
                "最後の要求（成功するローダー）が映る"
            );
            assert!(!host.is_awaiting_handler());
        }

        /// 保留中に内容が差し替われば（本体の `set_content`）保留も捨て、先行が戻っても始めない。
        /// 捨て忘れると取っ手と表がずれ、`is_awaiting_handler` が真のまま残ってスライドショーが
        /// 止まる。
        #[test]
        fn set_content_drops_the_deferred_request() {
            let mut host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let first = current_id(&host);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(host.is_awaiting_handler());

            host.set_content(PreviewContent::Message("other".into()));
            assert!(state(&host).pending_handler.is_none());
            assert!(!host.is_awaiting_handler());

            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), first, t0);
            assert!(
                state(&host).active_handler.is_none(),
                "捨てた要求は始めない"
            );
            assert_eq!(label(&state(&host).content), "other");
        }

        /// 先行が締切を過ぎてハンドラーが隔離されたら、保留していた要求も応答なしへ落とす。
        /// 落とさないと「読み込み中」のまま誰も始めない。
        #[test]
        fn deferred_request_shows_unresponsive_when_occupant_times_out() {
            let host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(state(&host).pending_handler.is_some());

            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).pending_handler.is_none());
            assert!(state(&host).active_handler.is_none());
            assert!(!state(&host).watch_armed);
            assert!(!host.is_awaiting_handler());
            gate.send(()).unwrap();
        }
    }
}
