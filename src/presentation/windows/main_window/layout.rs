use crate::presentation::constants::layout;
use crate::presentation::glass_buffer::GlassBuffer;
use crate::presentation::theme::ColorTokens;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, MINMAXINFO, SIZE_MAXIMIZED, SIZE_RESTORED, SPI_SETCLIENTAREAANIMATION,
    SPI_SETHIGHCONTRAST, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_GETMINMAXINFO, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED,
};

/// 親ウィンドウの `WM_PAINT` が下地に対して行う 2 つの塗りの割り振り。
///
/// ヘッダー帯（#822）は延長フレームのグラスなので**アルファ 0**、その下はテーマトークンの
/// **不透明**と、同じ更新矩形の中で塗り方が変わる。Win32 に触れないので単体テストできる。
#[derive(Debug, Clone, Copy, PartialEq)]
struct BackdropPlan {
    /// アルファ 0 へ戻す（Mica を透かす）矩形。
    glass: Option<RECT>,
    /// `solid_background_base` で塗る矩形。
    opaque: Option<RECT>,
}

impl BackdropPlan {
    /// Mica が実効でないとき（非対応 OS・Omnibar 編集中 #833）の割り振り。全部が不透明側。
    fn all_opaque(rc_paint: RECT) -> Self {
        Self {
            glass: None,
            opaque: non_empty(rc_paint),
        }
    }

    /// `rc_paint`（`BeginPaint` の更新矩形）を帯とその下へ割り振る。`header_height` は
    /// `WindowState::header_band_height()`（ツールバー非表示ぶんの縮みを含む）。
    ///
    /// **帯の内側だけが無効なとき（隙間 2〜3px だけの更新）も glass を返す**のが要点。ここを
    /// 「帯なら何も塗らない」にすると、子が縮んだあとの隙間が誰にも塗り直されず残像になる（#2034）。
    fn of(rc_paint: RECT, header_height: i32, mica_effective: bool) -> Self {
        if !mica_effective {
            return Self::all_opaque(rc_paint);
        }
        let glass = RECT {
            bottom: rc_paint.bottom.min(header_height),
            ..rc_paint
        };
        let opaque = RECT {
            top: rc_paint.top.max(header_height),
            ..rc_paint
        };
        Self {
            glass: non_empty(glass),
            opaque: non_empty(opaque),
        }
    }
}

/// 面積を持つ矩形だけを返す。空なら `None`（`FillRect` も `BitBlt` も呼ばない）。
fn non_empty(rc: RECT) -> Option<RECT> {
    (rc.right > rc.left && rc.bottom > rc.top).then_some(rc)
}

/// # Safety
///
/// This function is unsafe because it handles Win32 layout messages and performs window coordinate operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    match msg {
        WM_SIZE => {
            // 本体は [`LayoutController::apply_size`]。レイアウトを能動的に引き直したい側
            // （ペイン数・タブ枚数の変更）は自窓へ `WM_SIZE` を送らず同じ関数を直に呼ぶ
            // （#1896。送ると呼び出し元の `&mut WindowState` とここで作る借用が重なる）。
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_size(
                    state,
                    hwnd,
                    (lparam.0 & 0xFFFF) as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i32,
                );
                // 最小化からの復元（#2206）。トレイ格納が無効なら `SC_MINIMIZE` は普通に
                // 最小化し、その間のトーストは `ToastManager` が保留している。復元は
                // `WS_VISIBLE` を変えないので `WM_SHOWWINDOW`（#2200 の合図）は届かず、
                // タスクバー（`SC_RESTORE`）・`ShowWindow(SW_RESTORE)`（`resident::bring_to_front`）・
                // `SetWindowPlacement` のどれで戻してもここ `WM_SIZE(SIZE_RESTORED)`（最大化中
                // から最小化していたなら `SIZE_MAXIMIZED`）へ合流する（実測。
                // `WM_SYSCOMMAND(SC_RESTORE)` はタスクバー経路にしか届かない）。届いた時点で
                // `IsIconic` は偽・矩形は復元済みなので、この場で `flush_pending` を呼んでも動く。
                // それでも `WM_SHOWWINDOW` と同じく**投函**するのは、受け口を `ToastsFlushRequested`
                // の 1 腕に揃えるため（借用を避ける目的ではない——この腕は `apply_size` のために
                // 既に `&mut *state_ptr` を作っている。#1896 で受容済みの形）。ドラッグリサイズ中
                // にも毎フレーム届くので、保留が無ければ投函しない。
                let size_kind = wparam.0 as u32;
                if (size_kind == SIZE_RESTORED || size_kind == SIZE_MAXIMIZED)
                    && state
                        .ui
                        .toast_manager
                        .as_ref()
                        .is_some_and(|toast| toast.has_pending())
                {
                    post_app_message(hwnd, AppMessage::ToastsFlushRequested);
                }
            }
            Some(LRESULT(0))
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            // 子コントロールの隙間に覗く下地。フレームの Mica と隣り合うため、システム色ではなく
            // テーマ追従のトークン（`SolidBackgroundFillColorBase`）で塗る。
            let bg = if state_ptr.is_null() {
                ColorTokens::default().solid_background_base
            } else {
                unsafe { (*state_ptr).ui.theme_state.theme.colors() }.solid_background_base
            };
            let brush = unsafe { CreateSolidBrush(bg) };
            let plan = if state_ptr.is_null() {
                BackdropPlan::all_opaque(ps.rcPaint)
            } else {
                let state = unsafe { &*state_ptr };
                // Omnibar 編集中（#833）は実効 Mica が false になり、帯を塗って不透明化する。
                // ツールバー非表示（#1505）ぶんの縮みも同じアクセサから引く。ここだけ古い高さだと、
                // 消えたコマンドバー行がグラスのまま塗り残る。
                BackdropPlan::of(
                    ps.rcPaint,
                    state.header_band_height(),
                    state.header_mica_effective(),
                )
            };
            // 帯（#822）はアルファ 0 へ**戻す**。「塗らずに飛ばす」だけでは足りない——生成直後の
            // ゼロ初期化に寄りかかった形なので、DPI が変わって子が縮むと、前の DPI で子が書いた
            // アルファ 255 の画素が隙間（上下余白・行間・左右余白）に取り残されて二度と消えない
            // （#2034。全面 `InvalidateRect` でも消えないのはここを誰も塗らないため）。
            // GDI の `FillRect` はアルファを書かないので、透明へ戻せるのは 32bpp どうしの
            // `BitBlt`＝ゼロ初期化バッファの転送だけ（`glass_buffer` のモジュール doc の表）。
            if let Some(glass) = plan.glass {
                let (w, h) = (glass.right - glass.left, glass.bottom - glass.top);
                if let Some(buf) = unsafe { GlassBuffer::begin(hdc, w, h) } {
                    unsafe { buf.commit_at(hdc, glass.left, glass.top) };
                }
            }
            if let Some(opaque) = plan.opaque {
                let _ = unsafe { FillRect(hdc, &opaque, brush) };
            }
            let _ = unsafe { DeleteObject(brush.into()) };
            let _ = unsafe { EndPaint(hwnd, &ps) };
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            if state_ptr.is_null() {
                return None;
            }
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let rect_ptr = lparam.0 as *const RECT;
            let state = unsafe { &mut *state_ptr };

            // 1. Update state
            state.ui.theme_state.update_dpi(dpi);

            // 1b. タイトルバー・タスクバーのアイコンを新しい DPI の大きさで付け直す（#2193）。
            // 付け直さないと 144→96 DPI で 24px を 16px へ縮めた（逆なら拡大した）絵になる。
            unsafe { crate::presentation::icon_helper::apply_app_icon(hwnd, dpi) };

            // 2. Re-create fonts
            if let Some(h_font) = state.ui.theme_state.h_font {
                unsafe {
                    let _ = DeleteObject(h_font.into());
                }
            }
            if let Some(ui_font) = state.ui.theme_state.ui_font {
                unsafe {
                    let _ = DeleteObject(ui_font.into());
                }
            }
            state.ui.theme_state.h_font =
                Some(state.ui.theme_state.theme.create_font().unwrap_or_default());
            state.ui.theme_state.ui_font = Some(
                state
                    .ui
                    .theme_state
                    .theme
                    .create_system_menu_font()
                    .unwrap_or_default(),
            );

            // 3. Update window position/size (suggested by Windows)
            if !rect_ptr.is_null() {
                let rect = unsafe { *rect_ptr };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            // 4. Update child window fonts（Toolbar アイコンも apply_theme_all で再生成される）
            LayoutController::apply_theme_all(state, hwnd);

            // 5c. Update cloud status icons
            if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                icons.on_dpi_change(dpi);
            }

            // 5b. Update toast manager DPI
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.update_dpi(dpi);
            }

            // 6. Re-layout
            let mut client_rect = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client_rect);
                MainWindowLayout::layout(
                    hwnd,
                    state,
                    client_rect.right - client_rect.left,
                    client_rect.bottom - client_rect.top,
                );
            }

            // 6b. Recompute cloud icon positions and trigger redraw at new DPI
            if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                icons.update_state(&state.services);
            }

            Some(LRESULT(0))
        }
        // モニターの着脱・解像度変更（#1419）。取り残されたウィンドウをその場で救う。
        // 起動時（`placement::startup_rect`）と同じ判定を、動作中のこの 1 点でも通す。
        // 判定は「載っていない」ときだけ動かすので、正常な配置には触れない（`DefWindowProc` へ
        // 落として OS 既定の処理も続けさせる）。
        WM_DISPLAYCHANGE => {
            super::placement::ensure_window_reachable(hwnd);
            None
        }
        // ハイコントラストの切り替えはテーマの入れ替えを伴い、`WM_THEMECHANGED` として届く
        // （#905）。`WM_SETTINGCHANGE(SPI_SETHIGHCONTRAST)` と二重に来ることもあるが、
        // `apply_theme_all` は冪等なので重ねて呼んで構わない。
        WM_THEMECHANGED => {
            if state_ptr.is_null() {
                return None;
            }
            let state = unsafe { &mut *state_ptr };
            LayoutController::apply_theme_all(state, hwnd);
            None
        }
        WM_SETTINGCHANGE => {
            if state_ptr.is_null() {
                return None;
            }
            // ハイコントラストの切り替えは wparam が `SPI_SETHIGHCONTRAST`（#905）。
            // lparam の文字列は付かないため、下の "ImmersiveColorSet" 判定では拾えない。
            if wparam.0 as u32 == SPI_SETHIGHCONTRAST.0 {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_theme_all(state, hwnd);
                return None;
            }
            // 「アニメーションを表示する」の切り替え（#679 / #682）。子ウィンドウには
            // `WM_SETTINGCHANGE` が届かないので、ここが唯一の入口になる。
            // テーマとは無関係なので `apply_theme_all` は通さない。
            if wparam.0 as u32 == SPI_SETCLIENTAREAANIMATION.0 {
                // hover のフェード（#682）は全コントロールがこの写しを見るので、まず更新する。
                // 各コントロールへ bool を配る配線は要らない（次の hover から新しい値で動く）。
                crate::presentation::motion::refresh_from_system();
                // タイマーを張り直す必要があるスピナー（#679）だけは個別に配る。
                let state = unsafe { &mut *state_ptr };
                LayoutController::refresh_animation_setting(state);
                return None;
            }
            // lparam が "ImmersiveColorSet" を指す場合のみダークモード変更として処理する
            let is_immersive_color_set = if lparam.0 != 0 {
                let ptr = lparam.0 as *const u16;
                let mut len = 0usize;
                while unsafe { *ptr.add(len) } != 0 {
                    len += 1;
                }
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                String::from_utf16_lossy(slice) == "ImmersiveColorSet"
            } else {
                false
            };
            if is_immersive_color_set {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_theme_all(state, hwnd);
            }
            None
        }
        WM_GETMINMAXINFO => {
            let minmax = lparam.0 as *mut MINMAXINFO;
            if !minmax.is_null() && !state_ptr.is_null() {
                unsafe {
                    let state = &*state_ptr;
                    (*minmax).ptMinTrackSize.x =
                        state.ui.theme_state.theme.scale(layout::MIN_WINDOW_WIDTH);
                    (*minmax).ptMinTrackSize.y =
                        state.ui.theme_state.theme.scale(layout::MIN_WINDOW_HEIGHT);
                }
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// クライアント幅 800 の窓で、帯の高さは 96 DPI の既定（68px）とする。
    const BAND: i32 = 68;

    fn rc(top: i32, bottom: i32) -> RECT {
        RECT {
            left: 0,
            top,
            right: 800,
            bottom,
        }
    }

    /// **帯の隙間だけが無効になったときも、そこはグラスへ戻す（#2034）。**
    ///
    /// パンくず行とコマンドバー行の行間（`HEADER_ROW_GAP`）は 96 DPI で 2px しかなく、DPI を
    /// 下げると子が縮んでここが露出する。旧実装は「更新矩形が帯の中なら塗る所が無い」として
    /// 何もせず、前の DPI で子が書いたアルファ 255 の画素が残り続けた。全面 `InvalidateRect` でも
    /// 消えなかったのはこれが理由なので、**帯の内側だけの更新でも glass が返ること**を固定する。
    #[test]
    fn the_band_is_cleared_to_glass_even_when_only_a_gap_is_invalid() {
        let gap = rc(28, 30); // HEADER_ROW_GAP（96 DPI）
        let plan = BackdropPlan::of(gap, BAND, true);

        assert_eq!(plan.glass, Some(gap), "帯の隙間がグラスへ戻されていない");
        assert_eq!(plan.opaque, None, "帯より下は無効になっていない");
    }

    /// 帯をまたぐ更新矩形は、帯の下端で 2 つに割れる。
    #[test]
    fn the_backdrop_splits_at_the_band_bottom() {
        let plan = BackdropPlan::of(rc(0, 400), BAND, true);

        assert_eq!(plan.glass, Some(rc(0, BAND)));
        assert_eq!(plan.opaque, Some(rc(BAND, 400)));
    }

    /// 帯より下だけの更新では、帯へは触らない（毎回の全帯転送を避ける）。
    #[test]
    fn the_backdrop_leaves_the_band_alone_below_it() {
        let below = rc(BAND, 400);
        let plan = BackdropPlan::of(below, BAND, true);

        assert_eq!(plan.glass, None, "帯の外なのにクリアしている");
        assert_eq!(plan.opaque, Some(below));
    }

    /// Mica が実効でないとき（非対応 OS、および Omnibar 編集中 #833）は全部が不透明。
    /// ここで glass が返ると、不透明にしたはずの帯へ穴が開いて COMBOBOX の背後が抜ける。
    #[test]
    fn the_whole_backdrop_is_opaque_without_mica() {
        for r in [rc(0, 400), rc(28, 30), rc(BAND, 400)] {
            let plan = BackdropPlan::of(r, BAND, false);
            assert_eq!(plan.glass, None, "Mica 無効なのにグラスへ戻している: {r:?}");
            assert_eq!(plan.opaque, Some(r), "{r:?}");
        }
    }

    /// 面積の無い更新矩形では何も塗らない（`FillRect` も `BitBlt` も呼ばせない）。
    #[test]
    fn an_empty_update_rect_paints_nothing() {
        let empty = rc(30, 30);
        for mica in [true, false] {
            let plan = BackdropPlan::of(empty, BAND, mica);
            assert_eq!(plan.glass, None, "mica={mica}");
            assert_eq!(plan.opaque, None, "mica={mica}");
        }
    }
}
