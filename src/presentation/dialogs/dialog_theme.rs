//! ダイアログ共通のテーマ配色（#903）。
//!
//! `src/presentation/dialogs/` のダイアログはいずれも真の Win32 ダイアログではなく、
//! [`DialogHelper::register_and_create_window`](super::dialog_helper::DialogHelper::register_and_create_window)
//! で登録した自前クラスのポップアップウィンドウである。したがって `WM_CTLCOLORDLG` は飛ばず、
//! 背景は `WNDCLASS.hbrBackground`（`COLOR_WINDOW+1` 固定）で塗られる。ダークモードは
//! 共通 wnd_proc（[`super::handler::dialog_wnd_proc`]）が
//!
//! 1. `WM_ERASEBKGND` を自前で塗る
//! 2. `WM_CTLCOLOR*` へ暗色ブラシを返す（[`on_ctl_color`]）
//! 3. `WM_CREATE` 後に子コントロールへ `SetWindowTheme` を配る（[`apply_to_dialog`]）
//!
//! の 3 点で実現する。本モジュールはその配色（[`DialogPalette`]）とブラシを一元管理する。
//!
//! 唯一 OS のテーマに任せられないのがラジオボタンのラベルで、そこだけ自前で描く
//! （[`needs_own_label`] に理由と実測。#1671）。
//!
//! # ライトモードはほぼ現状維持
//!
//! 受け入れ条件はダークテーマのみを要求しており、19 種のダイアログのレイアウトは白地
//! （`COLOR_WINDOW`）前提で組まれている。ライトのパレットは現行の描画が使っている
//! システム色そのものを入れ、共通 wnd_proc もライト時は基本的に従来経路へ落とす。
//!
//! 唯一の例外が `WM_CTLCOLORSTATIC` で、ここだけはライトでも答える（#1263）。既定処理が
//! 返すのはクラスの背景ブラシ＝`COLOR_BTNFACE` なので、落とすとラベルがダイアログの地から
//! 浮いて灰色の帯になる。同じ理由で [`apply_to_dialog`] の子孫走査もライトで行う——コンテナ
//! （子を抱える `STATIC`）の子はダイアログ本体へ届かず、コンテナ自身に答えさせる必要がある。
//!
//! # ハイコントラスト（#905）
//!
//! **3 本目の分岐は要らない。** ライトのパレットは `GetSysColor` の写しそのもので、
//! ハイコントラストではその戻り値がハイコントラストの配色になるため、ライト経路がそのまま
//! 正解の配色を返す。`is_dark == false` なら [`on_ctl_color`] は `WM_CTLCOLORSTATIC` の地を
//! `COLOR_WINDOW` に揃えるだけで文字色には触れず、それ以外は `None` を返して OS の既定描画へ
//! 落ちるので、システムコントロールも OS のハイコントラストテーマで描かれる。
//!
//! 必要なのは 2 点だけ:
//!
//! 1. ハイコントラスト中は設定が `Dark` でも暗色経路へ行かせない（[`resolve_is_dark`]）
//! 2. 配色が変わったら [`Surface`] を作り直す（[`publish`] と [`CacheKey`]）。`GetSysColor`
//!    の値はブラシごとキャッシュへ焼き付いているので、作り直さないと旧配色のまま残る。
//!    判定はハイコントラストの ON/OFF ではなく**導出後のライトパレットそのもの**で行う
//!    （ハイコントラストを有効にしたままテーマだけ入れ替えると、ON/OFF もアクセントも変わらず
//!    色だけが変わるため。個々のシステム色を並べる作りは [`CacheKey`] の項を参照）
//!
//! # 追随のタイミング
//!
//! テーマ設定は [`publish`] で `LayoutController::apply_theme_all` から流し込む。ここは
//! 起動時・設定適用・システム設定変更（`WM_SETTINGCHANGE "ImmersiveColorSet"` /
//! `WM_SETTINGCHANGE SPI_SETHIGHCONTRAST` / `WM_THEMECHANGED`）・DPI 変更（`WM_DPICHANGED`）の
//! すべてが通る唯一の点。
//!
//! 実効モード（`ThemeMode::System` の解決）を決めるのは [`apply_to_dialog`] ただ 1 点で、
//! 決めた値はそのダイアログが閉じるまでウィンドウプロパティへ凍結される（[`palette_for`]）。
//! ここを問い合わせのたびに解決し直す作りにすると、開いたままのダイアログで背景と
//! `WM_CTLCOLOR*` だけが新モードへ動き、`SetWindowTheme` やサブクラスを作成時にしか
//! 掛けていない子（ネストしたパネル・ボタン・入力欄の枠）が旧モードのまま取り残されて
//! 混在する。凍結しておけば、開いている窓は最後まで一貫し、次に開いた窓が新しいモードで
//! 出る（受け入れ条件も「次回表示時に追随」）。設定より先にシステム側が切り替わっていても、
//! 解決はダイアログ生成時に走るので追随する。

use std::sync::Mutex;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNSHADOW, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateSolidBrush, DeleteObject, GetSysColor,
    GetSysColorBrush, HBRUSH, HDC, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::{
    GW_CHILD, GW_HWNDNEXT, GetClassNameW, GetWindow, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dark_mode;
use crate::presentation::theme::color_tokens::{self, AccentColors};
use crate::presentation::theme::{ColorTokens, ThemeMode, is_system_dark_mode};

/// ダイアログとその子コントロールの配色。
///
/// ダークは #671 のカラートークンから、ライトは現行描画が使っているシステム色から導く。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogPalette {
    /// ダークテーマか。共通 wnd_proc はこれで従来経路と暗色経路を分ける。
    pub is_dark: bool,
    /// ダイアログの地。`WM_ERASEBKGND` と `WM_CTLCOLORSTATIC` の戻りブラシ。
    pub window_bg: COLORREF,
    /// ラベル等の文字色。
    pub text: COLORREF,
    /// 無効・読み取り専用の文字色。
    pub text_disabled: COLORREF,
    /// 入力欄（EDIT / LISTBOX）の地。
    pub field_bg: COLORREF,
    /// 入力欄の文字色。
    pub field_text: COLORREF,
    /// 入力欄の 1px 枠（[`install_field_border_subclass`] が `WS_EX_CLIENTEDGE` の窪み枠に
    /// 上描きする色）。
    pub field_border: COLORREF,
    /// 入力欄の中で選択されている部分の地（日時入力欄の選択フィールド #996）。
    pub field_selection: COLORREF,
    /// 同上の文字色。
    pub field_selection_text: COLORREF,
    /// ボタン帯（[`DialogHandler::button_area_top`](super::handler::DialogHandler::button_area_top)）の地。
    pub button_area_bg: COLORREF,
    /// ボタン帯上辺の区切り線。
    pub separator: COLORREF,
    /// 地の上に置く「強調テキスト」の色（#801 の「新しい」「大きい」）。
    ///
    /// ハイコントラストでは `COLOR_HOTLIGHT` がそのまま入る。ハイコントラストのテーマは
    /// 「地の上で読める前景色」しか定義しないため、任意の色を持ち込むと読めなくなる。
    /// なお色は装飾で、意味そのものはラベルの文言が担う（色を見なくても伝わる #905）。
    pub emphasis: COLORREF,
}

impl DialogPalette {
    /// 実効モードから配色を組み立てる。
    fn build(is_dark: bool, accent: AccentColors) -> Self {
        if is_dark {
            let t = ColorTokens::new(true, accent);
            Self {
                is_dark: true,
                window_bg: t.solid_background_base,
                text: t.text_primary,
                text_disabled: t.text_disabled,
                // 入力欄はダイアログの地より一段前へ出るコンテンツレイヤーに載せる。
                field_bg: t.layer_fill_default,
                field_text: t.text_primary,
                field_border: t.control_stroke_on_layer,
                // 選択部分はアクセントで塗る（OS の入力欄が `COLOR_HIGHLIGHT` を使うのと同じ
                // 役割）。アクセントは利用者が変えられるため、文字は明度から選ぶ。
                field_selection: t.accent_fill_default,
                field_selection_text: readable_on(t.accent_fill_default),
                // ライトの `COLOR_BTNFACE` が `COLOR_WINDOW` からわずかに沈むのと同じ関係を、
                // ダークでは地より一段持ち上げて作る。
                button_area_bg: t.subtle_fill_secondary,
                separator: t.divider_stroke_default,
                // 「情報の強調」トークン。地の上に置く文字色として使う。
                emphasis: t.system_fill_attention,
            }
        } else {
            // ライトは現行描画と同じシステム色。見た目を一切変えないための写しであり、
            // ここをカラートークンへ寄せる変更は本 Issue の範囲外。
            let sys = |i| COLORREF(unsafe { GetSysColor(i) });
            Self {
                is_dark: false,
                window_bg: sys(COLOR_WINDOW),
                text: sys(COLOR_WINDOWTEXT),
                text_disabled: sys(COLOR_GRAYTEXT),
                field_bg: sys(COLOR_WINDOW),
                field_text: sys(COLOR_WINDOWTEXT),
                field_border: sys(COLOR_BTNSHADOW),
                field_selection: sys(COLOR_HIGHLIGHT),
                field_selection_text: sys(COLOR_HIGHLIGHTTEXT),
                button_area_bg: sys(COLOR_BTNFACE),
                separator: sys(COLOR_BTNSHADOW),
                emphasis: sys(COLOR_HOTLIGHT),
            }
        }
    }
}

/// `bg` の上で読める文字色（黒か白）を返す。
///
/// アクセント由来の面は利用者の設定で明るくも暗くもなるため、固定の白／黒では潰れる。
/// 係数は ITU-R BT.601 の輝度。
fn readable_on(bg: COLORREF) -> COLORREF {
    // COLORREF は 0x00BBGGRR。
    let r = bg.0 & 0xFF;
    let g = (bg.0 >> 8) & 0xFF;
    let b = (bg.0 >> 16) & 0xFF;
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    if luma > 140 {
        COLORREF(0x000000)
    } else {
        COLORREF(0x00FFFFFF)
    }
}

/// 明暗いずれか一方ぶんの配色と、その色で塗るブラシ。
///
/// `HBRUSH` は `Send` でないため `isize` で保持する（UI スレッド単一で使う）。
struct Surface {
    palette: DialogPalette,
    window_brush: isize,
    field_brush: isize,
}

impl Surface {
    fn new(is_dark: bool, accent: AccentColors) -> Self {
        let palette = DialogPalette::build(is_dark, accent);
        unsafe {
            Self {
                window_brush: CreateSolidBrush(palette.window_bg).0 as isize,
                field_brush: CreateSolidBrush(palette.field_bg).0 as isize,
                palette,
            }
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            for h in [self.window_brush, self.field_brush] {
                if h != 0 {
                    let _ = DeleteObject(HBRUSH(h as *mut _).into());
                }
            }
        }
    }
}

/// 設定されたテーマと、明暗ぶんの配色キャッシュ。
///
/// 明暗を**両方**保持するのが要点で、表示中のダイアログが自分の作成時モードを凍結したまま
/// （[`palette_for`]）塗り続けられるようにする。1 面だけ持って実効モードで差し替える作りだと、
/// 開いたままのダイアログが背景だけ新モードに変わり、`SetWindowTheme` 済みの子は旧モードの
/// まま、という混在が起きる。
struct ThemeCache {
    mode: ThemeMode,
    key: CacheKey,
    dark: Surface,
    light: Surface,
}

/// キャッシュした [`Surface`] が今も正しいかを決める入力一式（#905）。
///
/// [`Surface`] は色を `HBRUSH` へ焼き込むので、**組み立ての元になった値が 1 つでも変われば
/// 作り直す**。メイン UI 側は `Theme::refresh_colors()` が毎回システム色を読み直すため、
/// ここを取りこぼすとダイアログだけが旧配色で取り残される。
///
/// # なぜシステム色の一覧ではなくパレットそのものを持つのか
///
/// ライト面は `GetSysColor` を複数本読む（`COLOR_WINDOW` / `COLOR_WINDOWTEXT` / `COLOR_GRAYTEXT`
/// / `COLOR_BTNSHADOW` / `COLOR_HIGHLIGHT` / `COLOR_HIGHLIGHTTEXT` / `COLOR_BTNFACE`）。キーに
/// 「読んでいるはずの色」を並べる作りにすると、[`DialogPalette::build`] 側で色が増減するたびに
/// 二重管理が生じ、片方を直し忘れた分がそのまま「作り直されないブラシ」になる。
///
/// そこで**導出後のパレットそのもの**を持つ。ライト面が読む色が何本であっても、値が変われば
/// パレットが変わり、キーも変わる。取りこぼしが構造的に起こらない。
///
/// ダーク面は `ColorTokens::new(true, accent)` 由来でシステム色を一切読まないため、
/// [`accent`](Self::accent) だけで十分に表せる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    accent: AccentColors,
    /// ハイコントラストが有効か。[`resolve_is_dark`] が実効モードを決めるのに使う。
    high_contrast: bool,
    /// ライト面の実配色。システム色を読む唯一の面なので、これが変われば作り直す。
    light: DialogPalette,
}

impl CacheKey {
    /// 現在の OS 状態と与えられたアクセントからキーを作る。
    fn current(accent: AccentColors) -> Self {
        Self {
            accent,
            high_contrast: crate::presentation::theme::is_high_contrast(),
            light: DialogPalette::build(false, accent),
        }
    }
}

impl ThemeCache {
    fn new(mode: ThemeMode, key: CacheKey) -> Self {
        Self {
            mode,
            key,
            dark: Surface::new(true, key.accent),
            light: Surface::new(false, key.accent),
        }
    }

    fn surface(&self, is_dark: bool) -> &Surface {
        if is_dark { &self.dark } else { &self.light }
    }
}

static CACHE: Mutex<Option<ThemeCache>> = Mutex::new(None);

/// `ThemeMode` を実効的な明暗へ解決する。`System` はレジストリを読む。
///
/// `high_contrast` が真なら設定に関わらずライト（＝システム色をそのまま使う経路）へ倒す。
/// 利用者がアクセシビリティのために選んだ配色を、アプリのテーマ設定で上書きしないため（#905）。
fn resolve_is_dark(mode: ThemeMode, high_contrast: bool) -> bool {
    if high_contrast {
        return false;
    }
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => is_system_dark_mode(),
    }
}

/// アプリのテーマ設定をダイアログ側へ流し込む。
///
/// `LayoutController::apply_theme_all` から呼ぶ。`accent` を受け取るのは、問い合わせのたびに
/// WinRT の `UISettings` を叩かずにトークンを組み直せるようにするため。
pub fn publish(mode: ThemeMode, accent: AccentColors) {
    let key = CacheKey::current(accent);
    with_cache_mut(|cache| {
        // 面はブラシへ色を焼き込んでいるので、組み立ての元（[`CacheKey`]）が変われば作り直す。
        // ここを漏らすと、切り替え後に開き直したダイアログまで旧配色のまま出る（#905）。
        if cache.key != key {
            *cache = ThemeCache::new(mode, key);
        } else {
            cache.mode = mode;
        }
    });
}

fn with_cache_mut<R>(f: impl FnOnce(&mut ThemeCache) -> R) -> R {
    // 毒された Mutex でも配色を返せないと描画が壊れるため、中身を取り出して続行する。
    // クリティカルセクションは色の組み立てだけで、途中で panic する経路は無い。
    let mut guard = match CACHE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cache = guard.get_or_insert_with(|| {
        ThemeCache::new(
            ThemeMode::System,
            CacheKey::current(color_tokens::system_accent()),
        )
    });
    f(cache)
}

/// 設定モードから実効モードを解決する。**ダイアログを作る瞬間にだけ**呼ぶこと
/// （表示中のダイアログはこれを呼ばず、凍結済みの値を使う）。
fn resolve_current() -> bool {
    with_cache_mut(|c| resolve_is_dark(c.mode, c.key.high_contrast))
}

/// 指定モードの配色。
///
/// 通常の描画は窓に凍結されたモードを読む [`palette_for`] を使う。明暗を名指しで欲しいのは
/// 明暗を跨いで振る舞いを固定したいときだけ（テストなど）。
pub(crate) fn palette_of(is_dark: bool) -> DialogPalette {
    with_cache_mut(|c| c.surface(is_dark).palette)
}

/// `window` に凍結された配色。凍結されていなければ現在の実効モードで解決する
/// （[`apply_to_dialog`] より前に届いた描画メッセージ向けのフォールバック）。
pub fn palette_for(window: HWND) -> DialogPalette {
    palette_of(frozen_is_dark(window).unwrap_or_else(resolve_current))
}

/// ダイアログの地を塗るブラシ。`WM_ERASEBKGND` / `WM_CTLCOLOR*` の戻り値に使う。
pub fn window_brush(is_dark: bool) -> HBRUSH {
    with_cache_mut(|c| HBRUSH(c.surface(is_dark).window_brush as *mut _))
}

/// 入力欄の地を塗るブラシ。
pub fn field_brush(is_dark: bool) -> HBRUSH {
    with_cache_mut(|c| HBRUSH(c.surface(is_dark).field_brush as *mut _))
}

// ============================================================
// モードの凍結
// ============================================================

/// 作成時に解決した明暗を保持するプロパティ名。
///
/// 値は 0 と「未設定」を区別するため 1（ライト）/ 2（ダーク）で入れる。
const PROP_IS_DARK: PCWSTR = w!("nextfiler_dlg_theme_is_dark");

/// `window` に作成時のモードを焼き付ける。以後この窓の描画は設定変更やシステムの
/// 明暗切替に追随しない（受け入れ条件は「次回表示時に追随」）。
fn freeze_is_dark(window: HWND, is_dark: bool) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::SetPropW;
    let value = if is_dark { 2usize } else { 1usize };
    unsafe {
        let _ = SetPropW(window, PROP_IS_DARK, Some(HANDLE(value as *mut _)));
    }
}

fn frozen_is_dark(window: HWND) -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    match unsafe { GetPropW(window, PROP_IS_DARK).0 } as usize {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// 焼き付けたモードを外す。ウィンドウ破棄時（`WM_NCDESTROY`）に呼ぶこと。
pub fn release(window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::RemovePropW;
    unsafe {
        let _ = RemovePropW(window, PROP_IS_DARK);
    }
}

// ============================================================
// WM_CTLCOLOR*
// ============================================================

/// `WM_CTLCOLOR*` に対して何の面で塗るか。描画から切り離した判定の結果（[`ctl_color_fill`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CtlColorFill {
    /// 入力欄の面（[`DialogPalette::field_bg`]）で塗る。
    Field,
    /// ダイアログの地（[`static_bg_brush`]）で塗る。
    Window,
    /// 答えず、呼び出し元の既定処理へ落とす。
    Default,
}

/// `WM_CTLCOLOR*` の応答を決める。
///
/// `is_edit` はメッセージ元のコントロールが `EDIT` クラスかどうか（読み取り専用／無効な EDIT は
/// `WM_CTLCOLORSTATIC` で来るため、`WM_CTLCOLORSTATIC` のときだけ意味を持つ）。
///
/// # ライトでも `WM_CTLCOLORSTATIC` に答える（#1263）
///
/// ライトの配色は `GetSysColor` の写しなので、入力欄・ボタンは OS の既定描画がそのまま正解で
/// `Default` へ落とせる。**`STATIC` だけは落とせない**——既定処理が返すのはクラスの背景ブラシ
/// ＝ `COLOR_BTNFACE` で、ダイアログの地（`COLOR_WINDOW`）から浮いて灰色の帯になる。
/// ダイアログ本体はもともとこの分岐を自前で持っていたが、コンテナ（設定ダイアログのパネル）の
/// 子はダイアログ本体へ届かないため、ラベルだけが帯のまま残っていた。分岐をここへ寄せて
/// 本体とコンテナが同じ答えを返すようにする。
///
/// なお `STATIC` はクラスを問わず地の色で答える（ライトは `field_bg == window_bg` なので
/// 読み取り専用 EDIT を分ける必要が無い）。ここで EDIT を `Default` へ落とすと、ライトの
/// 無効な入力欄が `COLOR_BTNFACE` へ退行する。
fn ctl_color_fill(is_dark: bool, message: u32, is_edit: bool) -> CtlColorFill {
    match message {
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if is_dark => CtlColorFill::Field,
        // 読み取り専用／無効な EDIT は WM_CTLCOLORSTATIC で来る。ダークではダイアログの地に
        // 溶けると入力欄に見えなくなるため、EDIT だけはフィールド色へ振り分ける。
        WM_CTLCOLORSTATIC if is_dark && is_edit => CtlColorFill::Field,
        WM_CTLCOLORSTATIC => CtlColorFill::Window,
        WM_CTLCOLORBTN if is_dark => CtlColorFill::Window,
        _ => CtlColorFill::Default,
    }
}

/// `WM_CTLCOLOR*` へテーマの配色を与える。
///
/// `host` はメッセージを受け取った側（ダイアログ本体、またはコンテナ）で、そこに凍結された
/// モードで塗る。対象外のメッセージ・配色を持ち込まない組み合わせでは `None` を返し、
/// 呼び出し元の従来経路へ落とす（判定は [`ctl_color_fill`]）。共通 wnd_proc とコンテナ用
/// サブクラス（[`install_container_subclass`]）の双方から使う。
pub fn on_ctl_color(host: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let p = palette_for(host);
    let hdc = HDC(wparam.0 as *mut _);
    let ctl = HWND(lparam.0 as *mut _);
    // クラス名の取得はダークの `WM_CTLCOLORSTATIC` でしか要らないので、そこでだけ払う。
    let is_edit = p.is_dark
        && message == WM_CTLCOLORSTATIC
        && class_name_of(ctl).eq_ignore_ascii_case("EDIT");

    match ctl_color_fill(p.is_dark, message, is_edit) {
        CtlColorFill::Field => {
            // 有効／無効を見るのは `WM_CTLCOLORSTATIC` へ化けて来た EDIT だけ。EDIT・LISTBOX が
            // 自分のメッセージで来ている間は有効として塗る（`WM_CTLCOLORLISTBOX` は無効でも
            // `WM_CTLCOLORSTATIC` に化けないので、ここで `is_enabled` を見ると無効な LISTBOX の
            // 文字色が #903 から変わってしまう）。
            let enabled = message != WM_CTLCOLORSTATIC || is_enabled(ctl);
            Some(fill_field(hdc, &p, enabled))
        }
        CtlColorFill::Window => {
            unsafe {
                let _ = SetBkMode(hdc, TRANSPARENT);
            }
            if p.is_dark {
                // 文字色を持ち込むのはダークだけ。ライトとハイコントラストでは OS の既定
                // （有効なら `COLOR_WINDOWTEXT`、無効なら `COLOR_GRAYTEXT`）がそのまま正解で、
                // 焼き付け済みのパレットから塗ると設定変更後にずれる余地を作るだけになる。
                unsafe {
                    SetTextColor(
                        hdc,
                        if is_enabled(ctl) {
                            p.text
                        } else {
                            p.text_disabled
                        },
                    );
                    SetBkColor(hdc, p.window_bg);
                }
            }
            Some(LRESULT(static_bg_brush(&p).0 as isize))
        }
        CtlColorFill::Default => None,
    }
}

/// ダイアログの地を塗るブラシ（`WM_CTLCOLORSTATIC` / `WM_CTLCOLORBTN` の戻り値）。
///
/// ライトは [`window_brush`] のキャッシュではなく `GetSysColorBrush` を返す。キャッシュの
/// ブラシは [`publish`] が [`CacheKey`] の変化を見て作り直すまで組み立て時の `GetSysColor` の
/// 値を保持するのに対し、システムブラシは常に現在のシステム色で塗る。ライトの地は
/// `COLOR_WINDOW` そのもの（[`DialogPalette::build`]）なので、追随の遅れる余地がないほうを採る。
/// ダークの地はシステム色から導けないため、キャッシュのブラシを使うほかない。
pub fn static_bg_brush(p: &DialogPalette) -> HBRUSH {
    if p.is_dark {
        window_brush(true)
    } else {
        unsafe { GetSysColorBrush(COLOR_WINDOW) }
    }
}

fn fill_field(hdc: HDC, p: &DialogPalette, enabled: bool) -> LRESULT {
    unsafe {
        SetTextColor(
            hdc,
            if enabled {
                p.field_text
            } else {
                p.text_disabled
            },
        );
        SetBkColor(hdc, p.field_bg);
    }
    LRESULT(field_brush(p.is_dark).0 as isize)
}

fn is_enabled(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(hwnd).as_bool() }
}

// ============================================================
// SetWindowTheme の配布
// ============================================================

/// ダイアログ本体と全子孫コントロールへテーマを適用する。
///
/// `WM_CREATE`（＝各ダイアログの `on_create` でコントロールを作り切ったあと）から 1 回呼ぶ。
/// ここが実効モードを解決する唯一の点で、解決した値はこのダイアログが閉じるまで凍結される
/// （[`freeze_is_dark`]）。
///
/// # ライトでも子孫を辿る（#1263）
///
/// 暗色を持ち込む処理（`SetWindowTheme` の配布・入力欄の枠描画）はダークだけの話だが、
/// **コンテナ用サブクラスの設置は明暗どちらでも要る**。子を抱える `STATIC`（設定ダイアログの
/// パネル）の子が出す `WM_CTLCOLORSTATIC` はダイアログ本体ではなくコンテナへ飛ぶので、
/// ここで辿らないとライトのラベルが既定処理の `COLOR_BTNFACE` で灰色の帯になる。
/// 以前はこの関数がライトで早期 return しており、[`on_ctl_color`] をライト対応させても
/// コンテナにサブクラスが無いままで効かない。
pub fn apply_to_dialog(window: HWND) {
    let is_dark = resolve_current();
    freeze_is_dark(window, is_dark);
    set_immersive_dark_titlebar(window, is_dark);
    if is_dark {
        dark_mode::allow_dark_mode_for_window(window, true);
    }
    theme_children(window, &palette_of(is_dark));
}

/// タイトルバーの明暗をテーマへ揃える。
fn set_immersive_dark_titlebar(window: HWND, is_dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let dark: u32 = u32::from(is_dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// 直下の子を左から順に辿ってテーマを適用する。
fn theme_children(parent: HWND, p: &DialogPalette) {
    let mut child = unsafe { GetWindow(parent, GW_CHILD) }.unwrap_or_default();
    while !child.0.is_null() {
        theme_control(child, p);
        child = unsafe { GetWindow(child, GW_HWNDNEXT) }.unwrap_or_default();
    }
}

/// コントロール 1 個を処理する。暗色化はダークだけ、コンテナの走査は明暗共通。
fn theme_control(hwnd: HWND, p: &DialogPalette) {
    let class = class_name_of(hwnd);
    if p.is_dark {
        darken_control(hwnd, &class, p);
    }

    if is_composite(&class) {
        // COMBOBOX の内側 EDIT へ `SetWindowTheme` を掛けると `WM_CTLCOLOREDIT` が飛ばなくなり
        // 暗色ブラシを返せない（#833 実測）。ListView のヘッダー等も同様に内部構造なので、
        // 複合コントロールの内側へは降りない。
        return;
    }
    if has_children(hwnd) {
        // 設定ダイアログのパネルのように、子を抱える STATIC は「コンテナ」として振る舞う。
        // 子の `WM_CTLCOLOR*` はダイアログではなくこのコンテナへ飛ぶため、サブクラスして
        // 自分で答えさせる（ライトでも要る。#1263）。
        install_container_subclass(hwnd, p.is_dark);
        theme_children(hwnd, p);
    }
}

/// コントロール 1 個へクラス別のダークテーマを適用する。ダークでのみ呼ぶ。
fn darken_control(hwnd: HWND, class: &str, p: &DialogPalette) {
    dark_mode::allow_dark_mode_for_window(hwnd, true);

    match class {
        // 押しボタン・チェック・ラジオ。グリフと文字色はテーマが暗色で描く——**ラジオの
        // ラベルだけは例外**で、テーマがその文字色を持たないので自前で描く（#1671）。
        "Button" | "BUTTON" | "ScrollBar" | "SCROLLBAR" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            if needs_own_label(class, window_style(hwnd)) {
                install_radio_label_subclass(hwnd);
            }
        }
        // 枠付き入力欄。`CFD`（Common File Dialog）のダーク枠を借りる。LISTBOX もファイル
        // ダイアログの一覧と同じ扱いで、`DarkMode_Explorer` では `WS_EX_CLIENTEDGE` が
        // 明色のまま残る（実測）。
        "Edit" | "EDIT" | "ListBox" | "LISTBOX" | "ComboBox" | "COMBOBOX" | "ComboBoxEx32"
        | "SysDateTimePick32" => {
            set_theme(hwnd, w!("DarkMode_CFD"));
            install_field_border_subclass(hwnd);
        }
        "SysListView32" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            use windows::Win32::UI::Controls::{
                LVM_GETHEADER, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
            };
            send_color(hwnd, LVM_SETBKCOLOR, p.field_bg);
            send_color(hwnd, LVM_SETTEXTBKCOLOR, p.field_bg);
            send_color(hwnd, LVM_SETTEXTCOLOR, p.field_text);
            // ヘッダーは ListView が内部で作る別ウィンドウで、親のテーマを継がない。
            // 明示的に取りに行かないと白いまま残る（実測）。
            let header = send_message(hwnd, LVM_GETHEADER);
            if !header.0.is_null() {
                dark_mode::allow_dark_mode_for_window(header, true);
                set_theme(header, w!("DarkMode_ItemsView"));
            }
            install_field_border_subclass(hwnd);
        }
        "SysTreeView32" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            use windows::Win32::UI::Controls::{TVM_SETBKCOLOR, TVM_SETTEXTCOLOR};
            send_color(hwnd, TVM_SETBKCOLOR, p.field_bg);
            send_color(hwnd, TVM_SETTEXTCOLOR, p.field_text);
        }
        // プログレスバーには OS のダークテーマが無い（`DarkMode_*` クラスが存在しない）。
        // 素の見た目のままにする。
        "msctls_progress32" => {}
        _ => {}
    }
}

/// 内部に自前の子ウィンドウを持ち、外から触ってはいけないコントロールか。
fn is_composite(class: &str) -> bool {
    matches!(
        class,
        "ComboBox"
            | "COMBOBOX"
            | "ComboBoxEx32"
            | "SysListView32"
            | "SysTreeView32"
            | "SysDateTimePick32"
            | "SysHeader32"
            | "msctls_updown32"
    )
}

fn set_theme(hwnd: HWND, name: PCWSTR) {
    unsafe {
        let _ = SetWindowTheme(hwnd, name, PCWSTR::null());
    }
}

fn send_color(hwnd: HWND, message: u32, color: COLORREF) {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    unsafe {
        SendMessageW(hwnd, message, None, Some(LPARAM(color.0 as isize)));
    }
}

/// 戻り値がウィンドウハンドルのメッセージ（`LVM_GETHEADER` 等）を送る。
fn send_message(hwnd: HWND, message: u32) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    HWND(unsafe { SendMessageW(hwnd, message, None, None) }.0 as *mut _)
}

fn has_children(hwnd: HWND) -> bool {
    !unsafe { GetWindow(hwnd, GW_CHILD) }
        .unwrap_or_default()
        .0
        .is_null()
}

/// ウィンドウクラス名を取得する。取得できなければ空文字列。
fn class_name_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

// ============================================================
// コンテナ用サブクラス
// ============================================================

/// サブクラス前の wnd_proc を退避するプロパティ名。コンテナ用。
const PROP_OLD_PROC: PCWSTR = w!("nextfiler_dlg_theme_old_proc");
/// 同上。入力欄の枠描画用。
const PROP_FIELD_OLD_PROC: PCWSTR = w!("nextfiler_dlg_field_old_proc");

/// サブクラスを掛け、退避した wnd_proc を返す。すでに掛かっていれば 0 を返す。
fn subclass(
    hwnd: HWND,
    prop: PCWSTR,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> isize {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWLP_WNDPROC, GetPropW, SetPropW, SetWindowLongPtrW,
    };

    unsafe {
        if !GetPropW(hwnd, prop).is_invalid() {
            return 0;
        }
        let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as *const () as usize as isize);
        if old != 0 {
            let _ = SetPropW(hwnd, prop, Some(HANDLE(old as *mut _)));
        }
        old
    }
}

/// 退避した wnd_proc へ転送する。`WM_NCDESTROY` ではサブクラスを外す。
fn forward(hwnd: HWND, prop: PCWSTR, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetPropW, RemovePropW, SetWindowLongPtrW,
        WM_NCDESTROY,
    };

    let old_proc = unsafe { GetPropW(hwnd, prop).0 } as isize;
    if old_proc == 0 {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old_proc);
            let _ = RemovePropW(hwnd, prop);
        }
        release(hwnd);
    }
    // SAFETY: `old_proc` は `SetWindowLongPtrW(GWLP_WNDPROC)` が返した直前の wnd_proc であり、
    //         同一シグネチャの関数ポインタとして呼び出せる。
    unsafe {
        CallWindowProcW(
            Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(old_proc)),
            hwnd,
            message,
            wparam,
            lparam,
        )
    }
}

// ============================================================
// 入力欄の枠
// ============================================================

/// 入力欄の `WS_EX_CLIENTEDGE` の窪み枠をテーマ色の 1px 枠へ差し替えるサブクラスを掛ける。
///
/// 窪み枠は非クライアント領域で `DefWindowProc` が描き、そこはダークテーマを一切見ない
/// （実測: コントロールによって純白 #FFFFFF や #9B9B9B が残る）。かといって
/// `WS_EX_CLIENTEDGE` を外すと枠が完全に消えて入力欄に見えなくなる（`DarkMode_CFD` は
/// 枠なしの EDIT に枠を描かない）ため、窪み枠は残したまま上から塗り替える。
fn install_field_border_subclass(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, WS_EX_CLIENTEDGE,
    };

    // 窪み枠を持たないコントロール（枠なしで置かれている入力欄）は塗る場所が無い。
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if ex & WS_EX_CLIENTEDGE.0 as isize == 0 {
        return;
    }
    if subclass(hwnd, PROP_FIELD_OLD_PROC, field_border_subclass_proc) == 0 {
        return;
    }
    // 枠を描くのは自分の `WM_NCPAINT` なので、モードもこのコントロール自身へ焼き付ける。
    freeze_is_dark(hwnd, true);
    // 枠を描き直させる（サブクラス前に描かれた明色の窪み枠を消す）。
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe extern "system" fn field_border_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::WM_NCPAINT;

    let res = forward(window, PROP_FIELD_OLD_PROC, message, wparam, lparam);
    if message == WM_NCPAINT {
        // 既定の描画（窪み枠とスクロールバー）を通したうえで、外周 2px だけ塗り替える。
        // スクロールバーは枠の内側なので潰さない。
        paint_field_border(window);
    }
    res
}

/// 非クライアント領域の外周 2px を、テーマの枠色（外側 1px）と入力欄の地（内側 1px）で塗る。
fn paint_field_border(window: HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{FrameRect, GetWindowDC, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let p = palette_for(window);
    if !p.is_dark {
        return;
    }
    unsafe {
        let mut wr = RECT::default();
        if GetWindowRect(window, &mut wr).is_err() {
            return;
        }
        let hdc = GetWindowDC(Some(window));
        if hdc.is_invalid() {
            return;
        }
        // GetWindowDC の原点はウィンドウ左上なので、矩形もウィンドウ相対へ畳む。
        let outer = RECT {
            left: 0,
            top: 0,
            right: wr.right - wr.left,
            bottom: wr.bottom - wr.top,
        };
        let border = CreateSolidBrush(p.field_border);
        let _ = FrameRect(hdc, &outer, border);
        let _ = DeleteObject(border.into());

        let inner = RECT {
            left: outer.left + 1,
            top: outer.top + 1,
            right: outer.right - 1,
            bottom: outer.bottom - 1,
        };
        let _ = FrameRect(hdc, &inner, field_brush(true));
        ReleaseDC(Some(window), hdc);
    }
}

/// 子を抱えるコンテナへ `WM_CTLCOLOR*` を処理するサブクラスを掛ける。
///
/// 二重適用は退避プロパティの有無で防ぐ。既存のサブクラス（設定ダイアログの
/// `bm_panel_subclass_proc` 等）が居ても、その手前に挟まって残りを転送するだけなので壊さない。
///
/// ライト（`is_dark == false`）でも掛ける。[`on_ctl_color`] がライトの `WM_CTLCOLORSTATIC` に
/// 答えるのはこのサブクラス経由で、掛けないままだと既定処理の `COLOR_BTNFACE` が返って
/// ラベルが灰色の帯になる（#1263）。ライトで答えない他のメッセージは [`forward`] が退避先へ
/// 素通しするので、サブクラスが増えても振る舞いは変わらない。
fn install_container_subclass(hwnd: HWND, is_dark: bool) {
    if subclass(hwnd, PROP_OLD_PROC, container_subclass_proc) == 0 {
        return;
    }
    // 子の `WM_CTLCOLOR*` に答えるのはこのコンテナなので、モードもここへ焼き付ける。
    freeze_is_dark(hwnd, is_dark);
}

unsafe extern "system" fn container_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(
        message,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) && let Some(res) = on_ctl_color(window, message, wparam, lparam)
    {
        return res;
    }
    forward(window, PROP_OLD_PROC, message, wparam, lparam)
}

// ============================================================
// ラジオボタンのラベル（#1671）
// ============================================================

/// `Button` テーマの `BP_RADIOBUTTON` パート。
const BP_RADIOBUTTON: i32 = 2;
/// `RBS_UNCHECKEDNORMAL`。未選択の基準状態で、ホット / 押下 / 無効が +1 / +2 / +3 と続く。
const RBS_UNCHECKED_NORMAL: i32 = 1;
/// `RBS_CHECKEDNORMAL`。選択済みの基準状態。並びは未選択側と同じ。
const RBS_CHECKED_NORMAL: i32 = 5;

/// サブクラス前の wnd_proc を退避するプロパティ名。ラジオのラベル描画用。
const PROP_RADIO_OLD_PROC: PCWSTR = w!("nextfiler_dlg_radio_old_proc");

/// ラベルを自前で描く必要があるコントロールか。
///
/// # なぜラジオだけなのか（#1671）
///
/// テーマ済みの `BUTTON` はラベルを自分で描き、その文字色は
/// `GetThemeColor(part, state, TMT_TEXTCOLOR)` から取る。ところが **`BP_RADIOBUTTON` パートは
/// この属性を持たない**——`DarkMode_Explorer` / `DarkMode_CFD` / `Explorer` / 既定のどれで開いても
/// `E_ELEMENTNOTFOUND (0x80070490)` が返る（実測）。属性が無いと既定の黒へ落ちるため、ライトでは
/// 正解だがダークでは地に沈む。`BP_CHECKBOX` は `#FFFFFF` を持つので同じテーマ名でも白く出る。
///
/// `WM_CTLCOLORSTATIC` で文字色を渡しても効かない（テーマ済みボタンは DC の色を見ない）。
/// `NM_CUSTOMDRAW` の `CDDS_PREPAINT` で `SetTextColor` しても同じく黒のままで、テーマを外すと
/// 文字色は直る代わりにグリフが古典描画（白い丸）へ落ちる——いずれも実測で潰した。残るのは
/// **グリフはテーマに描かせ、ラベルだけ自前で描く**形だけで、それがこのサブクラスにあたる。
///
/// 判定に明暗を含めないのは、呼ぶ側が [`darken_control`]（ダークでしか通らない）1 か所だからで、
/// ここへ `is_dark` を持ち込むと同じ条件が 2 か所に増える。
fn needs_own_label(class: &str, style: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_AUTORADIOBUTTON, BS_LEFTTEXT, BS_MULTILINE, BS_PUSHLIKE, BS_RADIOBUTTON, BS_TYPEMASK,
    };

    if !class.eq_ignore_ascii_case("BUTTON") {
        return false;
    }
    // 押しボタンとして描かれるラジオ（`BS_PUSHLIKE`）は `BP_PUSHBUTTON` パートで描かれ、
    // そちらはテーマが文字色を持つ（実測 `#FFFFFF`）ので触らない。
    //
    // **[`paint_radio`] が組めない配置も外す**——グリフを右へ置く `BS_LEFTTEXT` と、ラベルを
    // 折り返す `BS_MULTILINE`。引き受けると色が直る代わりに並びが崩れる（前者は左右が逆、
    // 後者は 1 行に潰れて切れる）ので、色より配置を優先して既定描画へ残す。アプリのラジオ
    // 12 個はどれもこの形を使っておらず、使い出したらここと [`paint_radio`] を対で足すことになる。
    if style & (BS_PUSHLIKE as u32 | BS_LEFTTEXT as u32 | BS_MULTILINE as u32) != 0 {
        return false;
    }
    matches!(
        (style & BS_TYPEMASK as u32) as i32,
        BS_RADIOBUTTON | BS_AUTORADIOBUTTON
    )
}

/// テーマのパート状態を決める。`RBS_*` は未選択 4 つ・選択済み 4 つが
/// 「通常 / ホット / 押下 / 無効」の順に並ぶので、基準値からの相対で表せる。
fn radio_part_state(checked: bool, enabled: bool, pushed: bool, hot: bool) -> i32 {
    let base = if checked {
        RBS_CHECKED_NORMAL
    } else {
        RBS_UNCHECKED_NORMAL
    };
    if !enabled {
        base + 3
    } else if pushed {
        base + 2
    } else if hot {
        base + 1
    } else {
        base
    }
}

/// グリフ幅からラベルの左端までの間隔。
///
/// OS の描画を採寸して決めた（144dpi・グリフ幅 20px でラベルの最左インクが x=26、
/// `glyph_w / 4 == 5` を足した位置と一致）。DPI はグリフ幅に乗っているので、比で持てば
/// 別の DPI でも追随する。
fn radio_label_gap(glyph_width: i32) -> i32 {
    glyph_width / 4
}

fn window_style(hwnd: HWND) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW};
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
}

/// ラジオのラベルを自前で描くサブクラスを掛ける。ダークでのみ呼ぶ。
fn install_radio_label_subclass(hwnd: HWND) {
    if subclass(hwnd, PROP_RADIO_OLD_PROC, radio_label_subclass_proc) == 0 {
        return;
    }
    // 描くのはこのコントロール自身なので、モードもここへ焼き付ける（[`palette_for`]）。
    freeze_is_dark(hwnd, true);
}

unsafe extern "system" fn radio_label_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    use windows::Win32::UI::Controls::{CloseThemeData, OpenThemeData};
    use windows::Win32::UI::WindowsAndMessaging::{WM_ERASEBKGND, WM_PAINT, WM_PRINTCLIENT};

    // 描画に関わる 3 つ以外はテーマを開かずに素通しする（`OpenThemeData` はマウス移動の
    // たびに払ってよい値段ではない）。
    if !matches!(message, WM_ERASEBKGND | WM_PAINT | WM_PRINTCLIENT) {
        return forward(window, PROP_RADIO_OLD_PROC, message, wparam, lparam);
    }
    // グリフはテーマにしか描けない。開けないなら自前描画へ入らず既定へ返す——テーマが
    // 無いときは `WM_CTLCOLORSTATIC` の文字色がそのまま効くので、色は既定描画でも正しい（実測）。
    let theme = unsafe { OpenThemeData(Some(window), w!("Button")) };
    if theme.0 == 0 {
        return forward(window, PROP_RADIO_OLD_PROC, message, wparam, lparam);
    }

    let result = match message {
        // 地は `WM_PAINT` で全面塗り直すので、先に消させない（消してから描くまでの間が
        // ちらつきの種になる。`WM_ERASEBKGND` は `WM_PAINT` とは別のメッセージで、そこだけ
        // 合成に載ることがある）。
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let hdc = BeginPaint(window, &mut ps);
                paint_radio(window, hdc, theme);
                let _ = EndPaint(window, &ps);
            }
            LRESULT(0)
        }
        // `PrintWindow` / `WM_PRINTCLIENT` は画面と同じ絵を要求する経路。`WM_PAINT` と
        // 同じ描画を通さないと、実機検証で撮った画像だけが既定描画（黒文字）になる。
        _ => {
            paint_radio(window, HDC(wparam.0 as *mut _), theme);
            LRESULT(0)
        }
    };
    unsafe {
        let _ = CloseThemeData(theme);
    }
    result
}

/// ラジオ 1 個を描く。グリフはテーマ、ラベルはテーマの配色で自前描画する。
fn paint_radio(window: HWND, hdc: HDC, theme: windows::Win32::UI::Controls::HTHEME) {
    use windows::Win32::Foundation::{RECT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        DT_HIDEPREFIX, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect, HFONT, SelectObject,
    };
    use windows::Win32::UI::Controls::{DrawThemeBackground, GetThemePartSize, TS_DRAW};
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_GETSTATE, BST_FOCUS, BST_PUSHED, GetClientRect, SendMessageW, UISF_HIDEACCEL,
        UISF_HIDEFOCUS, WM_GETFONT, WM_QUERYUISTATE,
    };
    // `BST_CHECKED` / `BST_HOT` は `Win32::UI::Controls` 側にある（前者は状態の列挙型）。
    use windows::Win32::UI::Controls::{BST_CHECKED, BST_HOT};

    let p = palette_for(window);
    let mut rc = RECT::default();
    unsafe {
        if GetClientRect(window, &mut rc).is_err() {
            return;
        }
        let _ = FillRect(hdc, &rc, window_brush(p.is_dark));
    }

    let btn_state = unsafe { SendMessageW(window, BM_GETSTATE, None, None) }.0 as u32;
    let enabled = is_enabled(window);
    let state = radio_part_state(
        btn_state & BST_CHECKED.0 != 0,
        enabled,
        btn_state & BST_PUSHED != 0,
        btn_state & BST_HOT != 0,
    );

    // グリフ。テーマが寸法を持たないことは無いが、持たなければラベルだけ描いて済ませる
    // （文字が消えるより丸が消えるほうが軽い）。
    let glyph: SIZE =
        unsafe { GetThemePartSize(theme, Some(hdc), BP_RADIOBUTTON, state, None, TS_DRAW) }
            .unwrap_or(SIZE { cx: 0, cy: 0 });
    if glyph.cx > 0 {
        let top = rc.top + (rc.bottom - rc.top - glyph.cy) / 2;
        let glyph_rect = RECT {
            left: rc.left,
            top,
            right: rc.left + glyph.cx,
            bottom: top + glyph.cy,
        };
        unsafe {
            let _ = DrawThemeBackground(theme, hdc, BP_RADIOBUTTON, state, &glyph_rect, None);
        }
    }

    // ラベル。`&` の下線とフォーカス枠の出し方は OS の既定に合わせる（`WM_QUERYUISTATE`）。
    let ui_state = unsafe { SendMessageW(window, WM_QUERYUISTATE, None, None) }.0 as u32;
    let mut format = DT_LEFT | DT_SINGLELINE | DT_VCENTER;
    if ui_state & UISF_HIDEACCEL != 0 {
        format |= DT_HIDEPREFIX;
    }
    let mut text = window_text(window);
    if text.is_empty() {
        return;
    }
    let mut text_rect = RECT {
        left: rc.left + glyph.cx + radio_label_gap(glyph.cx),
        ..rc
    };

    let font = HFONT(unsafe { SendMessageW(window, WM_GETFONT, None, None) }.0 as *mut _);
    unsafe {
        let old_font = (!font.is_invalid()).then(|| SelectObject(hdc, font.into()));
        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, if enabled { p.text } else { p.text_disabled });
        DrawTextW(hdc, &mut text, &mut text_rect, format);

        if btn_state & BST_FOCUS != 0 && ui_state & UISF_HIDEFOCUS == 0 {
            draw_focus_rect(hdc, &rc, &text_rect, &mut text, format);
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// ラベルの実寸を測ってフォーカス枠を描く。
fn draw_focus_rect(
    hdc: HDC,
    client: &windows::Win32::Foundation::RECT,
    text_rect: &windows::Win32::Foundation::RECT,
    text: &mut [u16],
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{DT_CALCRECT, DrawFocusRect, DrawTextW};

    let mut measured = *text_rect;
    unsafe {
        DrawTextW(hdc, text, &mut measured, format | DT_CALCRECT);
    }
    let width = measured.right - measured.left;
    let height = measured.bottom - measured.top;
    let top = client.top + (client.bottom - client.top - height) / 2;
    let focus = RECT {
        left: text_rect.left - 1,
        top: top - 1,
        right: text_rect.left + width + 1,
        bottom: top + height + 1,
    };
    unsafe {
        let _ = DrawFocusRect(hdc, &focus);
    }
}

/// ウィンドウテキストを終端 NUL 抜きで読む。
fn window_text(window: HWND) -> Vec<u16> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    let len = unsafe { GetWindowTextLengthW(window) };
    if len <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let read = unsafe { GetWindowTextW(window, &mut buf) };
    buf.truncate(read.max(0) as usize);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_CTLCOLORDLG;

    #[test]
    fn explicit_modes_ignore_the_system_setting() {
        assert!(resolve_is_dark(ThemeMode::Dark, false));
        assert!(!resolve_is_dark(ThemeMode::Light, false));
    }

    #[test]
    fn system_mode_follows_the_registry() {
        assert_eq!(
            resolve_is_dark(ThemeMode::System, false),
            is_system_dark_mode()
        );
    }

    #[test]
    fn high_contrast_overrides_every_theme_setting() {
        // ハイコントラストではライト経路（＝`GetSysColor` そのまま）だけを使う。設定が Dark でも
        // 暗色パレットへ行かせない（#905）。
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            assert!(
                !resolve_is_dark(mode, true),
                "{mode:?} でダークへ倒れている"
            );
        }
    }

    /// ハイコントラスト黒に近い合成ライトパレット。`GetSysColor` に依存せずキーの比較だけを見る。
    fn hc_black_palette() -> DialogPalette {
        DialogPalette {
            is_dark: false,
            window_bg: COLORREF(0x00_00_00_00),
            text: COLORREF(0x00_FF_FF_FF),
            text_disabled: COLORREF(0x00_3F_F2_3F),
            field_bg: COLORREF(0x00_00_00_00),
            field_text: COLORREF(0x00_FF_FF_FF),
            field_border: COLORREF(0x00_FF_FF_FF),
            field_selection: COLORREF(0x00_FF_EB_1A),
            field_selection_text: COLORREF(0x00_00_00_00),
            button_area_bg: COLORREF(0x00_00_00_00),
            separator: COLORREF(0x00_FF_FF_FF),
            emphasis: COLORREF(0x00_FF_EB_1A),
        }
    }

    fn hc_black_key() -> CacheKey {
        CacheKey {
            accent: AccentColors::DEFAULT,
            high_contrast: true,
            light: hc_black_palette(),
        }
    }

    #[test]
    fn cache_key_notices_a_palette_swap_within_high_contrast() {
        // ハイコントラストを有効にしたまま黒系→白系のテーマへ移ると、`high_contrast` も
        // accent も変わらないまま配色だけが変わる。ここを取りこぼすと、閉じて開き直した
        // ダイアログまで旧配色のブラシで塗られ続ける（PR#1107 のレビュー指摘）。
        let black = hc_black_key();
        let white = CacheKey {
            light: DialogPalette {
                window_bg: COLORREF(0x00_EF_FA_FF),
                text: COLORREF(0x00_3D_3D_3D),
                ..hc_black_palette()
            },
            ..black
        };
        assert_ne!(black, white, "配色の入れ替えを検出できていない");
    }

    #[test]
    fn cache_key_notices_the_button_area_colors_alone() {
        // `COLOR_BTNFACE` / `COLOR_BTNSHADOW` は `window_bg` とは別に
        // `button_area_bg` / `field_border` / `separator` へ焼き込まれる。キーへ「読んでいる
        // はずのシステム色」を並べる作りだとこの 2 色を書き漏らし、ボタン帯と枠だけ旧色で
        // 残る（PR#1107 レビューの再指摘）。パレットそのものをキーにしていれば検出できる。
        let base = hc_black_key();
        for changed in [
            DialogPalette {
                button_area_bg: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                field_border: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                separator: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                emphasis: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
        ] {
            assert_ne!(
                base,
                CacheKey {
                    light: changed,
                    ..base
                },
                "ボタン帯／枠の色だけの変化を検出できていない: {changed:?}"
            );
        }
    }

    #[test]
    fn cache_key_covers_every_system_color_the_light_palette_reads() {
        // キーが「導出後のパレットそのもの」であることを固定する。ここが個々のシステム色の
        // 写しへ戻ると、`DialogPalette::build` が読む色が増えたときに取りこぼしが復活する。
        let key = CacheKey::current(AccentColors::DEFAULT);
        assert_eq!(
            key.light,
            DialogPalette::build(false, AccentColors::DEFAULT)
        );
    }

    #[test]
    fn cache_key_is_stable_when_nothing_changed() {
        // 逆に、何も変わっていなければ作り直さない（開いているダイアログのブラシを
        // 差し替えてしまわないため）。
        let key = CacheKey {
            high_contrast: false,
            ..hc_black_key()
        };
        assert_eq!(key, key);
        // 変わる入力それぞれで作り直しが起きること。
        assert_ne!(
            key,
            CacheKey {
                high_contrast: true,
                ..key
            }
        );
        assert_ne!(
            key,
            CacheKey {
                accent: AccentColors {
                    accent: 0xC30052,
                    ..AccentColors::DEFAULT
                },
                ..key
            }
        );
    }

    #[test]
    fn light_palette_is_the_high_contrast_palette() {
        // ハイコントラスト対応の土台は「ライト分岐がシステム色の写しであること」。ここが
        // 固定値へ変わると、ハイコントラストでダイアログだけ白地に戻る（#905）。
        let p = DialogPalette::build(false, AccentColors::DEFAULT);
        let sys = |i| COLORREF(unsafe { GetSysColor(i) });
        assert_eq!(p.window_bg, sys(COLOR_WINDOW));
        assert_eq!(p.text, sys(COLOR_WINDOWTEXT));
        assert_eq!(p.field_selection, sys(COLOR_HIGHLIGHT));
        assert_eq!(p.field_selection_text, sys(COLOR_HIGHLIGHTTEXT));
    }

    #[test]
    fn both_surfaces_stay_available_at_once() {
        // 表示中のダイアログが作成時モードのまま塗り続けられるよう、明暗の配色とブラシは
        // 同時に生きている必要がある（片方を実効モードで差し替える作りだと混在する）。
        let dark = palette_of(true);
        let light = palette_of(false);
        assert!(dark.is_dark);
        assert!(!light.is_dark);
        assert_ne!(dark.window_bg, light.window_bg);
        assert!(!window_brush(true).is_invalid());
        assert!(!window_brush(false).is_invalid());
        assert_ne!(window_brush(true), window_brush(false));
        assert_ne!(field_brush(true), field_brush(false));
    }

    #[test]
    fn dark_palette_comes_from_the_color_tokens() {
        let accent = AccentColors::DEFAULT;
        let tokens = ColorTokens::new(true, accent);
        let p = DialogPalette::build(true, accent);

        assert!(p.is_dark);
        assert_eq!(p.window_bg, tokens.solid_background_base);
        assert_eq!(p.text, tokens.text_primary);
        assert_eq!(p.field_bg, tokens.layer_fill_default);
        assert_eq!(p.separator, tokens.divider_stroke_default);
    }

    #[test]
    fn dark_palette_separates_the_field_from_the_dialog_ground() {
        // 入力欄が地に溶けると枠のない EDIT が見えなくなる。面が分かれていることを固定する。
        let p = DialogPalette::build(true, AccentColors::DEFAULT);
        assert_ne!(p.field_bg, p.window_bg);
        assert_ne!(p.button_area_bg, p.window_bg);
        // 枠は入力欄の地からも背景からも見分けが付くこと（`WS_EX_CLIENTEDGE` の窪み枠を
        // これで塗り替える。同色だと入力欄の輪郭が消える）。
        assert_ne!(p.field_border, p.field_bg);
        assert_ne!(p.field_border, p.window_bg);
    }

    #[test]
    fn dark_field_selection_stays_readable() {
        // 日時入力欄の選択フィールド（#996）。地と同色だと選択が見えず、文字が地に沈むと
        // 値が読めなくなる。どちらも起きないことを固定する。
        let p = DialogPalette::build(true, AccentColors::DEFAULT);
        assert_ne!(p.field_selection, p.field_bg);
        assert_ne!(p.field_selection_text, p.field_selection);
    }

    #[test]
    fn readable_text_follows_the_background_brightness() {
        // 明るいアクセントには黒、暗いアクセントには白。
        assert_eq!(readable_on(COLORREF(0x00FFFFFF)), COLORREF(0x000000));
        assert_eq!(readable_on(COLORREF(0x00000000)), COLORREF(0x00FFFFFF));
    }

    #[test]
    fn light_palette_keeps_the_current_system_colors() {
        // ライトは現行描画の写し。ここが崩れると既存ダイアログの見た目が変わる。
        let p = DialogPalette::build(false, AccentColors::DEFAULT);
        assert!(!p.is_dark);
        assert_eq!(p.window_bg, COLORREF(unsafe { GetSysColor(COLOR_WINDOW) }));
        assert_eq!(p.field_bg, p.window_bg);
        assert_eq!(
            p.field_selection,
            COLORREF(unsafe { GetSysColor(COLOR_HIGHLIGHT) })
        );
        assert_eq!(
            p.button_area_bg,
            COLORREF(unsafe { GetSysColor(COLOR_BTNFACE) })
        );
        assert_eq!(
            p.separator,
            COLORREF(unsafe { GetSysColor(COLOR_BTNSHADOW) })
        );
        // 強調テキスト（#801）はハイコントラストでも読める前景色を借りる。固定色へ変えると
        // ハイコントラストで地に沈む。
        assert_eq!(p.emphasis, COLORREF(unsafe { GetSysColor(COLOR_HOTLIGHT) }));
    }

    #[test]
    fn emphasis_is_distinguishable_from_the_plain_text() {
        // 強調が通常文字と同色だと、色による補助が消えて文言だけが頼りになる（文言だけでも
        // 意味は通るが、色を持つ以上は見分けが付くこと）。
        for is_dark in [true, false] {
            let p = DialogPalette::build(is_dark, AccentColors::DEFAULT);
            assert_ne!(p.emphasis, p.text, "is_dark={is_dark}");
            assert_ne!(p.emphasis, p.window_bg, "is_dark={is_dark}");
        }
    }

    /// `ctl_color_fill` の入力と期待値。`(is_dark, message, is_edit) -> fill`。
    fn fill_cases() -> Vec<(bool, u32, bool, CtlColorFill, &'static str)> {
        vec![
            // --- #1263 の本題: ライトの STATIC には答える ---
            (
                false,
                WM_CTLCOLORSTATIC,
                false,
                CtlColorFill::Window,
                "ライトのラベル: 既定処理へ落とすと COLOR_BTNFACE の灰色の帯になる",
            ),
            (
                false,
                WM_CTLCOLORSTATIC,
                true,
                CtlColorFill::Window,
                "ライトの読み取り専用/無効 EDIT: ライトは field_bg == window_bg なので地の色で答える",
            ),
            // --- ライトの残りは OS の既定描画がそのまま正解 ---
            (
                false,
                WM_CTLCOLOREDIT,
                false,
                CtlColorFill::Default,
                "ライトの入力欄",
            ),
            (
                false,
                WM_CTLCOLORLISTBOX,
                false,
                CtlColorFill::Default,
                "ライトのリストボックス",
            ),
            (
                false,
                WM_CTLCOLORBTN,
                false,
                CtlColorFill::Default,
                "ライトのボタン",
            ),
            // --- ダークは #903 の従来どおり ---
            (
                true,
                WM_CTLCOLORSTATIC,
                false,
                CtlColorFill::Window,
                "ダークのラベル",
            ),
            (
                true,
                WM_CTLCOLORSTATIC,
                true,
                CtlColorFill::Field,
                "ダークの読み取り専用/無効 EDIT: 地に溶けると入力欄に見えない",
            ),
            (
                true,
                WM_CTLCOLOREDIT,
                false,
                CtlColorFill::Field,
                "ダークの入力欄",
            ),
            (
                true,
                WM_CTLCOLORLISTBOX,
                false,
                CtlColorFill::Field,
                "ダークのリストボックス",
            ),
            (
                true,
                WM_CTLCOLORBTN,
                false,
                CtlColorFill::Window,
                "ダークのボタン",
            ),
        ]
    }

    #[test]
    fn ctl_color_fill_answers_per_mode_and_message() {
        for (is_dark, message, is_edit, expected, what) in fill_cases() {
            assert_eq!(
                ctl_color_fill(is_dark, message, is_edit),
                expected,
                "{what} (is_dark={is_dark}, is_edit={is_edit})"
            );
        }
    }

    #[test]
    fn light_never_falls_back_for_a_label() {
        // #1263 の退行ガード。ライトの `WM_CTLCOLORSTATIC` を `Default` へ戻すと、
        // 既定処理がクラスの背景ブラシ（`COLOR_BTNFACE`）を返してラベルが灰色の帯になる。
        // EDIT かどうかに関わらず答えること（ライトで EDIT だけ落とすと無効な入力欄が退行する）。
        for is_edit in [false, true] {
            assert_ne!(
                ctl_color_fill(false, WM_CTLCOLORSTATIC, is_edit),
                CtlColorFill::Default,
                "ライトの STATIC が既定処理へ落ちている (is_edit={is_edit})"
            );
        }
    }

    #[test]
    fn unrelated_messages_are_left_alone() {
        // `WM_CTLCOLOR*` 以外を掴むと、コンテナ用サブクラスが無関係なメッセージまで奪う。
        for is_dark in [true, false] {
            assert_eq!(
                ctl_color_fill(is_dark, WM_CTLCOLORDLG, false),
                CtlColorFill::Default,
                "is_dark={is_dark}"
            );
        }
    }

    #[test]
    fn composite_controls_are_not_descended_into() {
        // COMBOBOX の内側 EDIT へテーマを掛けると WM_CTLCOLOREDIT が止まる（#833）。
        for class in [
            "COMBOBOX",
            "ComboBoxEx32",
            "SysListView32",
            "SysTreeView32",
            "SysDateTimePick32",
        ] {
            assert!(is_composite(class), "{class} は複合コントロール扱いのはず");
        }
        for class in ["EDIT", "BUTTON", "STATIC", "LISTBOX"] {
            assert!(!is_composite(class), "{class} は複合コントロールではない");
        }
    }

    // ============================================================
    // ラジオボタンのラベル（#1671）
    // ============================================================

    #[test]
    fn only_radio_buttons_draw_their_own_label() {
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_LEFTTEXT, BS_MULTILINE, BS_PUSHBUTTON,
            BS_PUSHLIKE, BS_RADIOBUTTON,
        };

        let radio = BS_AUTORADIOBUTTON as u32;
        assert!(needs_own_label("BUTTON", radio));
        assert!(needs_own_label("Button", BS_RADIOBUTTON as u32));
        // 押しボタンとして描かれるラジオは `BP_PUSHBUTTON` パートで描かれ、そちらはテーマが
        // 文字色を持つ。奪うと押しボタンの見た目を自前で作り直す羽目になる。
        assert!(!needs_own_label("BUTTON", radio | BS_PUSHLIKE as u32));
        // グリフ右・ラベル左の並びも、折り返しも `paint_radio` が組めない。
        // 色より並びのほうが壊れるので引き受けない。
        assert!(!needs_own_label("BUTTON", radio | BS_LEFTTEXT as u32));
        assert!(!needs_own_label("BUTTON", radio | BS_MULTILINE as u32));
        // チェックボックスと押しボタンはテーマの文字色が効いている（#1671 の症状が出ない側）。
        assert!(!needs_own_label("BUTTON", BS_AUTOCHECKBOX as u32));
        assert!(!needs_own_label("BUTTON", BS_PUSHBUTTON as u32));
        // BUTTON 以外は「ラジオのスタイル値」に見える bit が立っていても対象外。
        assert!(!needs_own_label("STATIC", radio));
        assert!(!needs_own_label("ScrollBar", radio));
    }

    #[test]
    fn the_radio_part_state_follows_the_button_state() {
        // `RBS_*` は未選択 4 つ・選択済み 4 つが「通常 / ホット / 押下 / 無効」の順に並ぶ。
        // 優先順位（無効 > 押下 > ホット）も含めて固定する。
        assert_eq!(radio_part_state(false, true, false, false), 1);
        assert_eq!(radio_part_state(false, true, false, true), 2);
        assert_eq!(radio_part_state(false, true, true, true), 3);
        assert_eq!(radio_part_state(false, false, true, true), 4);
        assert_eq!(radio_part_state(true, true, false, false), 5);
        assert_eq!(radio_part_state(true, true, false, true), 6);
        assert_eq!(radio_part_state(true, true, true, true), 7);
        assert_eq!(radio_part_state(true, false, true, true), 8);
    }

    #[test]
    fn the_label_gap_matches_the_os_layout() {
        // OS の描画を採寸して決めた比（144dpi・グリフ幅 20px でラベル左端 +5px）。
        assert_eq!(radio_label_gap(20), 5);
        assert_eq!(radio_label_gap(13), 3);
    }

    /// 検証用のダイアログ相当。親はダイアログ本体と同じく暗色で答えるようにしておく。
    fn dark_host() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                120,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        freeze_is_dark(host, true);
        install_container_subclass(host, true);
        host
    }

    fn button(host: HWND, style_bits: u32, text: PCWSTR, y: i32) -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
        };
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style_bits),
                0,
                y,
                400,
                28,
                Some(host),
                None,
                None,
                None,
            )
        }
        .expect("検証用ボタンを作れない")
    }

    fn has_radio_subclass(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetPropW;
        !unsafe { GetPropW(hwnd, PROP_RADIO_OLD_PROC) }.is_invalid()
    }

    #[test]
    fn theming_installs_the_label_subclass_on_radios_only() {
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, DestroyWindow,
        };

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("radio"), 0);
        let check = button(host, BS_AUTOCHECKBOX as u32, w!("check"), 30);

        theme_children(host, &palette_of(true));

        assert!(
            has_radio_subclass(radio),
            "ラジオにラベル描画のサブクラスが載っていない"
        );
        assert!(
            !has_radio_subclass(check),
            "チェックボックスまで奪っている（テーマの文字色が効く側）"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn theming_leaves_light_mode_untouched() {
        // ライト（とハイコントラスト）では既定描画の黒が正解。自前描画へ入れてはいけない。
        use windows::Win32::UI::WindowsAndMessaging::{BS_AUTORADIOBUTTON, DestroyWindow};

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("radio"), 0);

        theme_children(host, &palette_of(false));

        assert!(!has_radio_subclass(radio), "ライトでも自前描画へ入っている");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// グリフの幅。ここが取れない＝ `Button` テーマが開けていないということで、そのときは
    /// 既定描画へ落ちて症状自体が出ない（＝何も測れていない）ので、黙って通さず落とす。
    fn radio_glyph_width(radio: HWND) -> i32 {
        use windows::Win32::UI::Controls::{
            CloseThemeData, GetThemePartSize, OpenThemeData, TS_DRAW,
        };
        unsafe {
            let theme = OpenThemeData(Some(radio), w!("Button"));
            assert_ne!(
                theme.0, 0,
                "Button テーマを開けない。この検証はテーマ済みボタンの描画を見るもので、\
                 開けない環境では症状が再現しない"
            );
            let size = GetThemePartSize(
                theme,
                None,
                BP_RADIOBUTTON,
                RBS_UNCHECKED_NORMAL,
                None,
                TS_DRAW,
            )
            .expect("グリフの寸法を取れない");
            let _ = CloseThemeData(theme);
            size.cx
        }
    }

    #[test]
    fn the_dark_radio_label_is_drawn_in_the_palette_text_color() {
        // #1671 の本体。テーマの `BP_RADIOBUTTON` は文字色を持たないため、既定描画のままだと
        // ラベルが黒で出て地（#202020）に沈む。実際に描かせて画素で見る——判定を
        // `SetWindowTheme` の呼び方や `GetThemeColor` の戻り値で代用すると、OS 側の事情が
        // 変わったときに「緑のまま沈む」ことになる。
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, GetDC, ReleaseDC, SelectObject,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTORADIOBUTTON, DestroyWindow, SendMessageW, WM_PRINTCLIENT,
        };

        const WIDTH: i32 = 400;
        const HEIGHT: i32 = 28;
        /// `PRF_CLIENT`。
        const PRF_CLIENT: isize = 0x0000_0004;

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("MMMMMMMM"), 0);
        theme_children(host, &palette_of(true));

        let p = palette_of(true);
        let expected = p.text.0 & 0x00FF_FFFF;
        let expected_ground = p.window_bg.0 & 0x00FF_FFFF;
        // グリフは見ない。選択中の丸はアクセント色、未選択の輪は明るい灰で、どちらも
        // 文字色に近い画素を含みうるため、ここを混ぜると「ラベルが黒でも緑」になる
        // （変異検証で実際に踏んだ）。
        let label_left = radio_glyph_width(radio);

        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: WIDTH,
                    // 上から下へ並ぶ DIB（走査線の向きを気にせず添字で引けるようにする）。
                    biHeight: -HEIGHT,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("DIB を作れない");
            let old = SelectObject(mem, dib.into());

            SendMessageW(
                radio,
                WM_PRINTCLIENT,
                Some(WPARAM(mem.0 as usize)),
                Some(LPARAM(PRF_CLIENT)),
            );

            let pixels = std::slice::from_raw_parts(bits as *const u32, (WIDTH * HEIGHT) as usize);
            let mut hits = 0usize;
            let mut histogram: std::collections::HashMap<u32, u32> = Default::default();
            for y in 0..HEIGHT {
                for x in label_left..WIDTH {
                    let color = pixels[(y * WIDTH + x) as usize] & 0x00FF_FFFF;
                    *histogram.entry(color).or_insert(0) += 1;
                    if color == expected {
                        hits += 1;
                    }
                }
            }
            let ground = histogram
                .iter()
                .max_by_key(|(_, count)| **count)
                .map(|(color, _)| *color)
                .unwrap_or_default();

            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            let _ = DestroyWindow(host);

            // 地と文字の両方を見る。片方だけだと「地が白で文字が黒」（＝既定描画に戻った
            // 状態）を通してしまう——実際に変異検証で踏んだ。
            assert_eq!(
                ground, expected_ground,
                "ラベルの地がダイアログの地ではない（既定描画に戻っている）"
            );
            assert!(
                hits > 0,
                "ダークのラジオのラベルがパレットの文字色 #{expected:06X} で描かれていない\
                 （地に沈んでいる）"
            );
        }
    }
}
