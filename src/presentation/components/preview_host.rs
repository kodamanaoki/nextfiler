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

use crate::application::preview::PreviewBitmap;
use crate::presentation::theme::ColorTokens;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_EXPANDTABS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_TOP, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, EndPaint, FF_DONTCARE, FF_MODERN,
    FIXED_PITCH, FW_NORMAL, FillRect, HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect,
    OUT_TT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetStretchBltMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::IPreviewHandler;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOTOWNER, GWLP_USERDATA,
    GetAncestor, GetClientRect, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, MoveWindow,
    PostMessageW, RegisterClassW, SW_HIDE, SW_SHOW, SetWindowLongPtrW, ShowWindow, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_NCCREATE, WM_PAINT, WM_SIZE, WNDCLASSW, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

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
}

impl PreviewColors {
    /// カラートークンからプレビューの配色を導出する。
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            // 一覧本体と同じコンテンツレイヤーの面。両者は下の `border` の 1px 線で分かれる。
            bg: tokens.layer_fill_default,
            text: tokens.text_primary,
            muted: tokens.text_secondary,
            // 線は `bg` と同じレイヤー色の上に引くので、地（base）へ合成した
            // `control_stroke_default` ではなくレイヤーへ合成したこちらを使う（面に沈まない）。
            border: tokens.control_stroke_on_layer,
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
    /// OS の IPreviewHandler でホストする（PDF 等、#849）。`set_content` が UI スレッド（STA）で
    /// COM ハンドラーを生成し `DoPreview` する。生成失敗時は `fallback`（メタ表示）へ落とす。
    Handler {
        /// プレビューハンドラーの CLSID（`GUID` を `u128` で表現）。
        clsid: u128,
        /// ハンドラーへ渡す実ファイルパス（ローカルは元パス、仮想は一時ファイル）。
        file_path: std::path::PathBuf,
        /// 仮想ファイルの一時ディレクトリ guard。ホスティングが生きている間 drop されない。
        tempdir: Option<tempfile::TempDir>,
        /// ホスティング失敗時に表示するフォールバック内容（`Meta`）。
        fallback: Box<PreviewContent>,
    },
}

/// 生存中の IPreviewHandler（PDF 等）と、その描画を収める holder 子ウィンドウ・一時ディレクトリ
/// guard。UI スレッド（STA）でのみ生成・破棄する（`IPreviewHandler` はアパートメント束縛）。
struct HostedHandler {
    handler: IPreviewHandler,
    /// ハンドラーを収める自前の子ウィンドウ（PreviewHost の子）。ハンドラーは `SetWindow(holder, …)` で
    /// この中へ（サロゲート越しにクロスプロセスで）自身のウィンドウを作る。`Unload()`/`Release()`
    /// では out-of-proc ハンドラー（例: Adobe PDF）のウィンドウが即座に消えないため、破棄時に
    /// 自プロセス所有の `holder` を `DestroyWindow` し、ウィンドウマネージャにその子（ハンドラー窓）
    /// ごと片付けさせる。
    holder: HWND,
    /// 仮想ファイルの一時ディレクトリ guard。ハンドラーがファイルを掴んでいる間（この構造体が
    /// 生きている間）保持し、drop 時にファイルごと消える。
    _tempdir: Option<tempfile::TempDir>,
}

impl Drop for HostedHandler {
    fn drop(&mut self) {
        unsafe {
            // まずハンドラーへ Unload を促し、続けて holder を破棄する。holder は自プロセス所有なので
            // DestroyWindow でき、その配下のハンドラー窓（別プロセス窓を含む）も一緒に破棄される。
            // これをしないと Unload/Release だけでは孤児のプレビュー窓がペインに残る。
            let _ = self.handler.Unload();
            if !self.holder.0.is_null() {
                let _ = DestroyWindow(self.holder);
            }
        }
    }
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
}

impl HostFonts {
    fn for_dpi(dpi: u32) -> Self {
        Self {
            mono: create_mono_font(dpi),
            ui: create_ui_font(dpi),
        }
    }

    /// 新しい DPI で 2 本とも作り直す。旧ハンドルは差し替えで drop され解放される。
    fn update_dpi(&mut self, dpi: u32) {
        *self = Self::for_dpi(dpi);
    }
}

impl Drop for HostFonts {
    fn drop(&mut self) {
        for font in [self.mono.take(), self.ui.take()].into_iter().flatten() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
}

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる（`set_content` と
/// `WM_PAINT`・`WM_SIZE` は同一スレッドで直列）。
struct HostState {
    content: PreviewContent,
    /// ホスト中の IPreviewHandler。ハンドラー描画中は `Some`。内容差し替え時に drop（＝Unload）する。
    active_handler: Option<HostedHandler>,
    /// 単一ファイル選択時の詳細情報（#796）。`None` のときは詳細ストリップを描かない。
    details: Option<PreviewDetails>,
    /// 本文（等幅）と詳細（UI）のフォント。`dpi` と対で更新する（#1126）。
    fonts: HostFonts,
    /// 現在のテーマから導出した配色（#1109）。`WM_PAINT` はウィンドウが所有するこの状態から
    /// 読むため、`PreviewHost` 側ではなくここに置く。
    colors: PreviewColors,
    dpi: u32,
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
            details: None,
            fonts: HostFonts::for_dpi(dpi),
            colors,
            dpi,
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
        Self::apply_accessible_name_to(hwnd);
        // WM_NCCREATE で USERDATA にセットされた生ポインタを取り戻して保持する。
        let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState };
        Ok(Self {
            hwnd,
            state,
            visible: false,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// 支援技術向けの名前（#802）を載せる。このクラスはウィンドウテキストを描画しない。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。**
    fn apply_accessible_name_to(hwnd: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            hwnd,
            &crate::fl!("acc-name-preview-pane"),
        );
    }

    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.hwnd);
    }

    pub fn is_visible(&self) -> bool {
        self.visible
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
            (*self.state).colors = colors;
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
            // 子ウィンドウなので親の無効化は伝播しない（#1109）。自身を明示的に無効化する。
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 描画内容を差し替えて再描画を要求する。旧内容（画像ハンドル等）はここで drop され解放される。
    ///
    /// [`PreviewContent::Handler`] を受けた場合は UI スレッド（STA）で IPreviewHandler を生成し
    /// `DoPreview` までを行う。生成に失敗したら `fallback`（メタ表示）へ落とす（クラッシュしない）。
    /// いずれの内容へ切り替える場合も、まず旧ハンドラーを `Unload` して解放する。
    pub fn set_content(&mut self, content: PreviewContent) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: state はウィンドウが所有する生存中の Box を指す。UI スレッド上でのみ触れ、
        // WM_PAINT・WM_SIZE と直列するため排他は不要。
        unsafe {
            let state = &mut *self.state;
            // 内容差し替え時は必ず旧ハンドラーを解放（Drop で Unload + holder 破棄）してから進める。
            state.active_handler = None;

            match content {
                PreviewContent::Handler {
                    clsid,
                    file_path,
                    tempdir,
                    fallback,
                } => match create_hosted_handler(self.hwnd, clsid, &file_path) {
                    Ok((handler, holder)) => {
                        state.active_handler = Some(HostedHandler {
                            handler,
                            holder,
                            _tempdir: tempdir,
                        });
                        // ハンドラー子ウィンドウがクライアント領域を覆うため、自前描画は空にする。
                        state.content = PreviewContent::Message(String::new());
                    }
                    Err(_) => {
                        // ホスティング失敗 → フォールバックのメタ表示へ（クラッシュしない）。
                        state.content = *fallback;
                    }
                },
                other => {
                    state.content = other;
                }
            }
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
            (*self.state).details = details;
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
            let Some(details) = (*self.state).details.as_mut() else {
                return;
            };
            match details.rows.iter_mut().find(|(l, _)| *l == label) {
                Some(row) => row.1 = value,
                None => details.rows.push((label, value)),
            }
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
fn create_ui_font(dpi: u32) -> Option<HFONT> {
    // 96 DPI 基準で 13px 相当。プロポーショナルの Segoe UI。
    let height = -(13 * dpi as i32 / 96);
    let face = w!("Segoe UI");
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
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            face,
        )
    };
    if font.0.is_null() { None } else { Some(font) }
}

fn ensure_class_registered() {
    PREVIEW_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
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

unsafe extern "system" fn preview_wnd_proc(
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
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                if !state_ptr.is_null()
                    && let Some(hosted) = (*state_ptr).active_handler.as_ref()
                {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    // holder を host クライアント全体へ広げ、ハンドラーへは holder ローカル矩形を渡す。
                    let _ = MoveWindow(
                        hosted.holder,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        true,
                    );
                    let mut hrc = RECT::default();
                    let _ = GetClientRect(hosted.holder, &mut hrc);
                    let _ = hosted.handler.SetRect(&hrc);
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                // テキストを表示しているときだけ「文字コードを指定して再表示」（#1361）へ繋ぐ。
                // 画像や IPreviewHandler の表示中に文字コードのメニューが出ても選べる操作が無い。
                //
                // ホストは `WindowState` を持たないので、実処理はメインウィンドウのコマンド経路へ
                // 委ねる。右ペインのホストはメインウィンドウの直接の子なので `GA_ROOT` でも足りるが、
                // オーナー付きポップアップへ埋め込まれても着けるよう `GA_ROOTOWNER` で辿る
                // （#1531 まで Quick Look がその形で、親だけを辿るとメインウィンドウに着かなかった）。
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                if !state_ptr.is_null() && matches!((*state_ptr).content, PreviewContent::Text(_)) {
                    let target = GetAncestor(hwnd, GA_ROOTOWNER);
                    if !target.0.is_null() {
                        let _ = PostMessageW(
                            Some(target),
                            WM_COMMAND,
                            WPARAM(crate::presentation::components::menu::IDM_PREVIEW_ENCODING),
                            LPARAM(0),
                        );
                    }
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

        // 左端の区切り線（1px）。
        let border = CreateSolidBrush(state.colors.border);
        let border_rc = RECT {
            left: rc.left,
            top: rc.top,
            right: rc.left + 1,
            bottom: rc.bottom,
        };
        FillRect(hdc, &border_rc, border);
        let _ = DeleteObject(HGDIOBJ(border.0));

        let pad = padding(state.dpi);

        // 下部詳細ストリップの高さ（詳細を持つときのみ）。内容領域はそのぶん縮める（#796）。
        let details_h = state
            .details
            .as_ref()
            .map(|d| details_region_height(state.dpi, d.rows.len()))
            .unwrap_or(0);
        // 内容領域の下端。詳細ストリップを除いた範囲に内容プレビューを収める。
        let content_bottom = if details_h > 0 {
            (rc.bottom - details_h).max(rc.top)
        } else {
            rc.bottom
        };

        let content_rc = RECT {
            left: rc.left + 1 + pad,
            top: rc.top + pad,
            right: (rc.right - pad).max(rc.left + 1),
            bottom: (content_bottom - pad).max(rc.top + pad),
        };
        // 中央寄せ（メッセージ/メタ）の枠。左端線のぶん内側、詳細ストリップは除く。
        let content_full = RECT {
            left: rc.left + 1,
            top: rc.top,
            right: rc.right,
            bottom: content_bottom,
        };

        // ハンドラー描画中は自前の内容描画をしない（子ウィンドウがクライアント領域を覆う）。
        // 背景/区切り線の塗りは WS_CLIPCHILDREN によりハンドラー子ウィンドウ領域を避けて行われる。
        if state.active_handler.is_some() {
            return;
        }

        SetBkMode(hdc, TRANSPARENT);
        match &state.content {
            PreviewContent::Message(msg) => {
                draw_centered(hdc, &content_full, msg, state.colors.muted, None);
            }
            PreviewContent::Image(bmp) => {
                draw_image(hdc, &content_rc, bmp.as_ref());
            }
            PreviewContent::Text(body) => {
                draw_text_body(hdc, &content_rc, body, state.fonts.mono, state.colors.text);
            }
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
                details,
                state.fonts.ui,
                &PaintCtx {
                    colors: &state.colors,
                    dpi: state.dpi,
                },
            );
        }
    }
}

/// 画像を矩形内にアスペクト維持で中央合成する（PBGRA を `AlphaBlend`）。
unsafe fn draw_image(hdc: HDC, area: &RECT, bmp: &dyn PreviewBitmap) {
    unsafe {
        let (iw, ih) = (bmp.width(), bmp.height());
        if iw <= 0 || ih <= 0 {
            return;
        }
        let aw = (area.right - area.left).max(1);
        let ah = (area.bottom - area.top).max(1);
        // アスペクト維持で内接させる倍率。
        let scale = (aw as f64 / iw as f64).min(ah as f64 / ih as f64);
        let dw = ((iw as f64 * scale).round() as i32).max(1);
        let dh = ((ih as f64 * scale).round() as i32).max(1);
        let dx = area.left + (aw - dw) / 2;
        let dy = area.top + (ah - dh) / 2;

        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return;
        }
        let hbmp = HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void);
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
    }
}

/// テキスト本文を左上から等幅で描画する（折り返しあり・スクロールは #796）。
unsafe fn draw_text_body(hdc: HDC, area: &RECT, body: &str, font: Option<HFONT>, color: COLORREF) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        SetTextColor(hdc, color);
        let mut rc = *area;
        crate::presentation::text_draw::draw_text(
            hdc,
            body,
            &mut rc,
            DT_LEFT | DT_TOP | DT_NOPREFIX | DT_EXPANDTABS | DT_WORDBREAK,
        );
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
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

/// 詳細情報（見出し＋ラベル/値の二列）を左上から描く（#796）。呼び出し側で UI フォントを選択済み。
unsafe fn draw_details(
    hdc: HDC,
    area: &RECT,
    details: &PreviewDetails,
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
        draw_line_ellipsis(hdc, &title_rc, &details.title, colors.text);
        y += title_h;

        // ラベル列の幅（右に値ぶんを残す）。
        let avail = (area.right - area.left).max(1);
        let label_w = (avail / 3).clamp(0, avail - 1);
        for (label, value) in &details.rows {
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

// ─── IPreviewHandler ホスティング（#849） ─────────────────────────────────────

/// UI スレッド（STA）で CLSID からプレビューハンドラーを生成し、`host` 内に作った holder 子ウィンドウ
/// の中で `DoPreview` する。成功したら `(ハンドラー, holder)` を返す。
///
/// ハンドラーを `host` 直下ではなく専用 holder の中でホストするのは、out-of-proc ハンドラー（例: Adobe
/// PDF）が `Unload()`/`Release()` してもウィンドウを即座に破棄しないため。破棄時に自プロセス所有の
/// holder を `DestroyWindow` すれば、その配下のハンドラー窓ごと片付けられる。
///
/// 生成した COM オブジェクトを `IInitializeWithFile` → `IInitializeWithItem` → `IInitializeWithStream`
/// の順で初期化し（ハンドラーが実装する初期化 IF に追随）、`IPreviewHandler` へ cast して
/// `SetWindow`/`SetRect`/`DoPreview` する。いずれかで失敗したら holder を破棄して `Err` を返し、
/// 呼び出し側はフォールバック（メタ表示）へ落とす。
///
/// # Safety
/// STA 初期化済み（`OleInitialize`）の UI スレッドから呼ぶこと。`host` は有効なホストウィンドウ。
unsafe fn create_hosted_handler(
    host: HWND,
    clsid: u128,
    file_path: &Path,
) -> windows::core::Result<(IPreviewHandler, HWND)> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance,
    };
    use windows::core::{GUID, Interface};

    unsafe {
        let guid = GUID::from_u128(clsid);
        // プレビューハンドラーは prevhost.exe サロゲート（LOCAL_SERVER）での隔離実行を前提に登録されて
        // いるものが多く（AppID に DllSurrogate）、in-proc で生成すると DoPreview が失敗する
        // （例: Adobe PDF Preview Handler は E_FAIL）。Explorer と同様にサロゲート（LOCAL_SERVER）を
        // 優先し、サロゲート未登録のハンドラーのみ in-proc へフォールバックする。
        let obj: windows::core::IUnknown = match CoCreateInstance(&guid, None, CLSCTX_LOCAL_SERVER)
        {
            Ok(o) => o,
            Err(_) => CoCreateInstance(&guid, None, CLSCTX_INPROC_SERVER)?,
        };

        initialize_handler_object(&obj, file_path)?;
        let handler: IPreviewHandler = obj.cast()?;

        // ハンドラーを収める holder 子ウィンドウを host のクライアント全体に作る。
        let mut rc = RECT::default();
        let _ = GetClientRect(host, &mut rc);
        let holder = CreateWindowExW(
            Default::default(),
            w!("Static"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            Some(host),
            None,
            None,
            None,
        )?;

        // holder のクライアント矩形（0,0,w,h）を渡す。失敗時は holder を破棄してから返す。
        let mut hrc = RECT::default();
        let _ = GetClientRect(holder, &mut hrc);
        let host_result = (|| -> windows::core::Result<()> {
            handler.SetWindow(holder, &hrc)?;
            handler.SetRect(&hrc)?;
            handler.DoPreview()?;
            Ok(())
        })();
        if let Err(e) = host_result {
            let _ = handler.Unload();
            let _ = DestroyWindow(holder);
            return Err(e);
        }
        Ok((handler, holder))
    }
}

/// プレビューハンドラーの COM オブジェクトを、対応する初期化インターフェースで初期化する。
///
/// `IInitializeWithFile`（実ファイルパス）→ `IInitializeWithItem`（`IShellItem`）→
/// `IInitializeWithStream`（`IStream`）の順に試し、いずれもハンドラーが実装していなければ
/// `E_NOINTERFACE` を返す。すべて読み取り専用（`STGM_READ`）で開く。
///
/// # Safety
/// STA 初期化済みの UI スレッドから呼ぶこと。
unsafe fn initialize_handler_object(
    obj: &windows::core::IUnknown,
    file_path: &Path,
) -> windows::core::Result<()> {
    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::Win32::System::Com::STGM_READ;
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    use windows::Win32::UI::Shell::{
        IInitializeWithItem, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
    };
    use windows::core::Interface;

    unsafe {
        let wide: Vec<u16> = file_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let path_pcwstr = PCWSTR(wide.as_ptr());

        // 1. IInitializeWithFile（最も一般的・実ファイルパスを直接渡す）。
        if let Ok(init) = obj.cast::<IInitializeWithFile>() {
            return init.Initialize(path_pcwstr, STGM_READ.0);
        }

        // 2. IInitializeWithItem（IShellItem 経由）。
        if let Ok(init) = obj.cast::<IInitializeWithItem>() {
            let item: IShellItem = SHCreateItemFromParsingName(path_pcwstr, None)?;
            return init.Initialize(&item, STGM_READ.0);
        }

        // 3. IInitializeWithStream（読み取り専用の IStream 経由）。
        if let Ok(init) = obj.cast::<IInitializeWithStream>() {
            let stream = SHCreateStreamOnFileEx(
                path_pcwstr,
                STGM_READ.0,
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
                false,
                None,
            )?;
            return init.Initialize(&stream, STGM_READ.0);
        }

        Err(E_NOINTERFACE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};
    use windows::Win32::Graphics::Gdi::{GetObjectW, LOGFONTW};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    fn light() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT))
    }

    fn dark() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT))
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
        PreviewColors::from_tokens(&ColorTokens::high_contrast(high_contrast_sys()))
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
        assert_eq!(font_height(ui), Some(-13));

        fonts.update_dpi(144);
        let scaled = -(13 * 144 / 96);
        assert_eq!(font_height(fonts.mono.expect("mono")), Some(scaled));
        assert_eq!(font_height(fonts.ui.expect("ui")), Some(scaled));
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
}
