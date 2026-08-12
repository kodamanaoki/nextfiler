//! ウィンドウ位置の画面外復帰（#1419）。
//!
//! 保存済みのウィンドウ矩形（`[window]` の `x` / `y` / `width` / `height`）は、次の起動までに
//! モニター構成が変わりうる。ノート PC を外部ディスプレイから外した／会議室のプロジェクターを
//! 抜いた、という日常の操作で、前回の位置が**どのモニターにも載っていない**状態になる。
//! そのまま `CreateWindowExW` へ渡すと、ウィンドウは見えない場所で生き続けて操作できない。
//!
//! ここは「どこに置き直すか」を決める層で、次の 3 つの入口から使う。
//!
//! - 起動時（[`startup_rect`]）: `CreateWindowExW` の直前に保存値を検証する。
//! - `WM_DISPLAYCHANGE`（[`ensure_window_reachable`]）: 動作中のモニター着脱・解像度変更。
//! - `center-window` コマンド（[`center_window_on_primary`]）: 手動の復帰手段。
//!
//! # 到達可能性の判定
//!
//! 「矩形がどれかの作業領域と交差するか」だけでは足りない。下端 1 px だけ載っている窓も、
//! タイトルバーが上辺の外へ出た窓も交差はするが、**掴んで動かせない**（Windows はドラッグで
//! 上辺の外へ出せないので、そこにあるのは異常な設定ファイルか構成変更の結果だけ）。
//! そこで判定対象を**ウィンドウ上端の帯**（[`TITLE_BAND_PX`]）に絞り、その帯が作業領域と
//! 水平に [`MIN_VISIBLE_WIDTH_PX`] 以上重なることを求める（[`is_reachable`]）。
//!
//! # 座標系
//!
//! すべて仮想スクリーンの**実ピクセル**（マニフェストは PerMonitorV2）。保存値の出どころは
//! `GetWindowPlacement` の `rcNormalPosition` で、これは厳密にはワークスペース座標
//! （主モニター作業領域の原点基準）だが、ずれるのはタスクバーを上端／左端に置いた場合の
//! 数十 px だけで、「どのモニターにも載っていない」の判定には効かない。
//!
//! サイズは前回のモニターの DPI で決まった実ピクセルなので、DPI の違うモニターへ引き戻すと
//! 物理的な大きさは保たれる（見かけの相対サイズは変わる）。作業領域より大きい場合は
//! [`centered_in`] がクランプする。

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, MONITORINFOF_PRIMARY, SW_RESTORE, SW_SHOWMAXIMIZED,
    SW_SHOWMINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WINDOWPLACEMENT,
};
use windows::core::BOOL;

/// 到達可能性を見るウィンドウ上端の帯の高さ（実ピクセル）。タイトルバー 1 本ぶんの目安。
pub const TITLE_BAND_PX: i32 = 32;

/// 帯が作業領域と重なっていなければならない最小の水平幅（実ピクセル）。
/// これを下回るとタイトルバーを掴む余地が無く、実質操作できない。
pub const MIN_VISIBLE_WIDTH_PX: i32 = 96;

/// 設定ファイル由来の座標・サイズを丸める上限（実ピクセル）。
///
/// `[window]` の `x` / `width` は `i32` なので、壊れた設定ファイルには `i32::MAX` も入りうる。
/// `x + width` のような素直な式は debug ビルドで**オーバーフロー panic** になり、起動そのものが
/// できなくなる（元の実装は保存値をそのまま `CreateWindowExW` へ渡すだけで算術が無かった）。
/// 入口で丸めておけば、以降の計算は ±2^21 の範囲に収まる。実在するどのマルチモニター構成の
/// 仮想スクリーンよりも広いので、正常な値が丸められることはない。
const COORD_LIMIT_PX: i32 = 1 << 20;

/// モニター構成のスナップショット。
pub struct Monitors {
    /// 各モニターの作業領域（`MONITORINFO.rcWork`、スクリーン座標）。
    pub work_areas: Vec<RECT>,
    /// 主モニターの作業領域。引き戻し先はここで固定する（「いちばん近いモニター」だと
    /// 構成変更のたびに行き先が変わり、利用者が探す場所を決められない）。
    pub primary: RECT,
}

fn width_of(rect: &RECT) -> i32 {
    rect.right - rect.left
}

fn height_of(rect: &RECT) -> i32 {
    rect.bottom - rect.top
}

/// `rect` のタイトルバー帯が、いずれかの作業領域から掴める位置にあるか。
///
/// `work_areas` が空（列挙に失敗）のときは `true`（＝補正しない）。モニター構成が分からない
/// まま動かすと、正常な位置の窓まで動かしてしまう。
pub fn is_reachable(rect: &RECT, work_areas: &[RECT]) -> bool {
    if work_areas.is_empty() {
        return true;
    }
    let rect_width = width_of(rect);
    let rect_height = height_of(rect);
    if rect_width <= 0 || rect_height <= 0 {
        return false;
    }
    // 幅が閾値に満たない窓（壊れた設定ファイル）でも、全幅が見えていれば掴めるとみなす。
    let needed = MIN_VISIBLE_WIDTH_PX.min(rect_width);
    let band_bottom = rect.top + TITLE_BAND_PX.min(rect_height);

    work_areas.iter().any(|work| {
        let overlap_w = rect.right.min(work.right) - rect.left.max(work.left);
        let overlap_h = band_bottom.min(work.bottom) - rect.top.max(work.top);
        overlap_w >= needed && overlap_h > 0
    })
}

/// `width` × `height` を `work` の中央へ置いた矩形。`work` に収まらないサイズはクランプする。
pub fn centered_in(width: i32, height: i32, work: &RECT) -> RECT {
    let work_w = width_of(work).max(1);
    let work_h = height_of(work).max(1);
    let w = width.clamp(1, work_w);
    let h = height.clamp(1, work_h);
    let left = work.left + (work_w - w) / 2;
    let top = work.top + (work_h - h) / 2;
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// `rect` が `work` の中央に無ければ、**いまの大きさで**中央へ置き直した矩形を返す。
///
/// DPI の異なるモニターへ移すと、Windows は `WM_DPICHANGED` でウィンドウの大きさを付け替える。
/// 移動前の大きさで計算した中央位置は、その付け替えのぶんだけずれる（実測: 96 DPI の副モニターに
/// あった 900x700 の窓を 144 DPI の主モニター中央 (1470, 694) へ送ると、大きさが 1350x1050 に
/// なって左上はそのまま＝中央から 225 px ずれる）。移動は同期なので、戻ってきた大きさで
/// もう一度だけ取り直せば収束する（2 回目は同じモニター内の移動なので DPI は変わらない）。
pub fn recentered(rect: &RECT, work: &RECT) -> Option<RECT> {
    let target = centered_in(width_of(rect), height_of(rect), work);
    (target.left != rect.left || target.top != rect.top).then_some(target)
}

/// `rect` が到達可能ならそのまま（`None`）、そうでなければ主モニター中央へ寄せた矩形を返す。
///
/// 補正の有無を戻り値の形で表すのは、呼び出し側が「動かした」ときだけログを出したり
/// `SetWindowPos` を呼んだりできるようにするため。
pub fn ensure_reachable(rect: &RECT, monitors: &Monitors) -> Option<RECT> {
    if is_reachable(rect, &monitors.work_areas) {
        return None;
    }
    Some(centered_in(
        width_of(rect),
        height_of(rect),
        &monitors.primary,
    ))
}

unsafe extern "system" fn enum_monitor_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let monitors = unsafe { &mut *(lparam.0 as *mut Monitors) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        monitors.work_areas.push(mi.rcWork);
        if mi.dwFlags & MONITORINFOF_PRIMARY != 0 {
            monitors.primary = mi.rcWork;
        }
    }
    // 途中で打ち切らない（全モニターを見ないと「どこにも載っていない」を判定できない）。
    BOOL(1)
}

/// 現在のモニター構成を取得する。1 台も取れなければ `None`（呼び出し側は何もしない）。
pub fn query_monitors() -> Option<Monitors> {
    let mut monitors = Monitors {
        work_areas: Vec::new(),
        primary: RECT::default(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut monitors as *mut Monitors as isize),
        );
    }
    if monitors.work_areas.is_empty() {
        return None;
    }
    // `MONITORINFOF_PRIMARY` が取れなかった場合の保険。主が分からなくても、列挙できた
    // どれかへ引き戻すほうが画面外に置き去るよりよい。
    if width_of(&monitors.primary) <= 0 || height_of(&monitors.primary) <= 0 {
        monitors.primary = monitors.work_areas[0];
    }
    Some(monitors)
}

/// 起動時（`CreateWindowExW` の直前）に、保存済み矩形から**実際に使う矩形**を決める。
///
/// 設定ファイルは書き換えない。この起動の位置だけを直し、次の `save_config` で新しい位置が
/// 入る（構成が戻れば元の位置がまた保存されるので、片方のモニターを外しただけで配置の記憶が
/// 消える、という副作用を持たせない）。
pub fn startup_rect(x: i32, y: i32, width: i32, height: i32) -> RECT {
    let left = x.clamp(-COORD_LIMIT_PX, COORD_LIMIT_PX);
    let top = y.clamp(-COORD_LIMIT_PX, COORD_LIMIT_PX);
    let saved = RECT {
        left,
        top,
        right: left + width.clamp(0, COORD_LIMIT_PX),
        bottom: top + height.clamp(0, COORD_LIMIT_PX),
    };
    let Some(monitors) = query_monitors() else {
        return saved;
    };
    match ensure_reachable(&saved, &monitors) {
        Some(fixed) => {
            log::warn!(
                "保存されたウィンドウ位置がどのモニターにも載っていないため主モニター中央へ復帰: \
                 {saved:?} -> {fixed:?}"
            );
            fixed
        }
        None => saved,
    }
}

/// `hwnd` が画面外なら主モニター中央へ引き戻す（`WM_DISPLAYCHANGE` から呼ぶ）。
///
/// 最大化・最小化中は何もしない。最大化された窓は必ずどこかのモニターへ載っており、
/// 復元位置の面倒は次の復元時（＝この関数がまた呼ばれる機会）に見ればよい。
pub fn ensure_window_reachable(hwnd: HWND) {
    let Some(monitors) = query_monitors() else {
        return;
    };
    let Some(placement) = window_placement(hwnd) else {
        return;
    };
    if placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || placement.showCmd == SW_SHOWMINIMIZED.0 as u32
    {
        return;
    }
    let Some(rect) = window_rect(hwnd) else {
        return;
    };
    if is_reachable(&rect, &monitors.work_areas) {
        return;
    }
    log::warn!("ウィンドウがどのモニターにも載っていないため主モニター中央へ移動: {rect:?}");
    center_within(hwnd, &monitors.primary);
}

/// 主モニターの作業領域中央へ移動する（`center-window` コマンド）。
///
/// 最大化・最小化中は先に復元する。「中央へ」と言われて最大化のままでは何も起きないため。
pub fn center_window_on_primary(hwnd: HWND) {
    let Some(monitors) = query_monitors() else {
        return;
    };
    if let Some(placement) = window_placement(hwnd)
        && (placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || placement.showCmd == SW_SHOWMINIMIZED.0 as u32)
    {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    center_within(hwnd, &monitors.primary);
}

/// `work` の中央へ移動する。DPI 差でウィンドウの大きさが付け替わったら一度だけ取り直す
/// （[`recentered`] 参照）。
fn center_within(hwnd: HWND, work: &RECT) {
    let Some(before) = window_rect(hwnd) else {
        return;
    };
    move_window(
        hwnd,
        &centered_in(width_of(&before), height_of(&before), work),
    );
    let Some(after) = window_rect(hwnd) else {
        return;
    };
    if let Some(fixed) = recentered(&after, work) {
        move_window(hwnd, &fixed);
    }
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok().map(|_| rect)
}

fn window_placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .ok()
        .map(|_| placement)
}

fn move_window(hwnd: HWND, rect: &RECT) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            width_of(rect),
            height_of(rect),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1920x1080 の主モニター（タスクバーぶん下端 40px を除いた作業領域）。
    fn primary() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    /// 主の右隣に置いた副モニター（1600x900）。
    fn secondary_right() -> RECT {
        RECT {
            left: 1920,
            top: 0,
            right: 3520,
            bottom: 900,
        }
    }

    /// 主の左隣に置いた副モニター（座標が負になる配置）。
    fn secondary_left() -> RECT {
        RECT {
            left: -1600,
            top: 0,
            right: 0,
            bottom: 900,
        }
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    #[test]
    fn window_on_the_primary_monitor_is_left_alone() {
        assert!(is_reachable(&rect(100, 100, 1024, 768), &[primary()]));
    }

    #[test]
    fn windows_on_real_secondary_monitors_are_not_flagged() {
        let works = [primary(), secondary_right(), secondary_left()];
        // 右の副モニター。
        assert!(is_reachable(&rect(2000, 50, 1024, 768), &works));
        // 左の副モニター（負座標）。
        assert!(is_reachable(&rect(-1500, 50, 1024, 768), &works));
    }

    #[test]
    fn window_left_on_a_detached_monitor_is_flagged() {
        // 副モニターが 1 台になった構成へ、以前 右の副モニターにいた窓の座標を持ち込む。
        assert!(!is_reachable(&rect(2000, 50, 1024, 768), &[primary()]));
        // 左の副モニターにいた場合（負座標）。
        assert!(!is_reachable(&rect(-1500, 50, 1024, 768), &[primary()]));
    }

    #[test]
    fn window_whose_title_bar_is_above_the_work_area_is_flagged() {
        // 高さ 768 の窓の下端 20px だけが作業領域に入る位置。矩形としては交差しているが、
        // タイトルバーは上辺の外なのでドラッグで戻せない。
        let r = rect(400, -748, 1024, 768);
        assert!(
            r.bottom > primary().top,
            "前提: 矩形自体は作業領域と交差する"
        );
        assert!(!is_reachable(&r, &[primary()]));
    }

    #[test]
    fn window_with_only_a_sliver_on_screen_is_flagged() {
        // 左端 40px だけが主モニターへ入る位置（MIN_VISIBLE_WIDTH_PX 未満）。
        assert!(!is_reachable(&rect(1880, 100, 1024, 768), &[primary()]));
        // 閾値ちょうどなら掴める。
        assert!(is_reachable(&rect(1824, 100, 1024, 768), &[primary()]));
    }

    #[test]
    fn oversized_window_is_clamped_to_the_work_area() {
        let r = centered_in(3000, 2000, &primary());
        assert_eq!(width_of(&r), 1920);
        assert_eq!(height_of(&r), 1040);
        assert_eq!((r.left, r.top), (0, 0));
    }

    #[test]
    fn centering_is_relative_to_the_work_area_origin() {
        // 下端タスクバーではなく上端タスクバー（作業領域の原点が (0, 40)）の構成。
        let work = RECT {
            left: 0,
            top: 40,
            right: 1920,
            bottom: 1080,
        };
        let r = centered_in(1024, 768, &work);
        assert_eq!(r.left, (1920 - 1024) / 2);
        assert_eq!(r.top, 40 + (1040 - 768) / 2);
    }

    #[test]
    fn correction_centers_on_the_primary_monitor_and_keeps_the_size() {
        // 主モニターを列挙の先頭に置かない。`primary` ではなく `work_areas[0]` を使う実装だと
        // ここで行き先が副モニターへずれる。
        let monitors = Monitors {
            work_areas: vec![secondary_right(), primary()],
            primary: primary(),
        };
        let fixed = ensure_reachable(&rect(-5000, 50, 1024, 768), &monitors)
            .expect("画面外なので補正されるはず");
        assert_eq!(width_of(&fixed), 1024);
        assert_eq!(height_of(&fixed), 768);
        assert!(is_reachable(&fixed, &monitors.work_areas));
        // 引き戻し先は「いちばん近いモニター」ではなく主モニター。
        assert_eq!(fixed.left, (1920 - 1024) / 2);
        assert_eq!(fixed.top, (1040 - 768) / 2);
    }

    #[test]
    fn dpi_change_during_the_move_is_corrected_by_a_second_pass() {
        // 実測（主 144 DPI / 副 96 DPI）: 副モニターの 900x700 の窓を主モニター中央
        // (1470, 694) へ送ると、`WM_DPICHANGED` で 1350x1050 に付け替わり左上はそのまま残る。
        let after = RECT {
            left: 1470,
            top: 694,
            right: 1470 + 1350,
            bottom: 694 + 1050,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2088,
        };
        let fixed = recentered(&after, &work).expect("中央からずれているので取り直すはず");
        assert_eq!(fixed.left, (3840 - 1350) / 2);
        assert_eq!(fixed.top, (2088 - 1050) / 2);
        // 大きさは変えない（取り直すのは位置だけ）。
        assert_eq!(width_of(&fixed), 1350);
        assert_eq!(height_of(&fixed), 1050);
        // 取り直した位置ではもう動かない＝2 回目で収束する。
        assert!(recentered(&fixed, &work).is_none());
    }

    #[test]
    fn reachable_window_needs_no_correction() {
        let monitors = Monitors {
            work_areas: vec![primary(), secondary_right()],
            primary: primary(),
        };
        assert!(ensure_reachable(&rect(2000, 50, 1024, 768), &monitors).is_none());
    }

    #[test]
    fn no_correction_when_monitors_cannot_be_enumerated() {
        // 列挙に失敗した状態で動かすと、正常な位置の窓まで動かしてしまう。
        assert!(is_reachable(&rect(-30000, -30000, 1024, 768), &[]));
    }

    /// 壊れた設定ファイル（`x = 2147483647` 等）でも起動時に panic しない。
    ///
    /// `x + width` を素で書くと debug ビルドでオーバーフロー panic になり、**設定ファイルを
    /// 手で直すまで起動できない**。元の実装は保存値をそのまま `CreateWindowExW` へ渡すだけで
    /// 算術が無かったので、この経路はこの変更が持ち込んだもの。
    ///
    /// モニターが 1 台も取れない環境（ヘッドレス CI）では補正されず丸めた値がそのまま返るので、
    /// 「どちらの環境でも成り立つこと」＝ panic しないことと値が有限に収まることを見る。
    #[test]
    fn corrupt_config_values_do_not_overflow_at_startup() {
        for (x, y, w, h) in [
            (i32::MAX, i32::MAX, i32::MAX, i32::MAX),
            (i32::MIN, i32::MIN, i32::MIN, i32::MIN),
            (i32::MAX, i32::MIN, 1024, 768),
        ] {
            let r = startup_rect(x, y, w, h);
            assert!(width_of(&r) >= 0 && width_of(&r) <= COORD_LIMIT_PX, "{r:?}");
            assert!(
                height_of(&r) >= 0 && height_of(&r) <= COORD_LIMIT_PX,
                "{r:?}"
            );
        }
    }

    #[test]
    fn degenerate_saved_rect_is_still_brought_back() {
        let monitors = Monitors {
            work_areas: vec![primary()],
            primary: primary(),
        };
        // 幅ゼロ・完全に画面外という「あり得ない」値でも、必ず掴める矩形になる。
        let fixed = ensure_reachable(&rect(-30000, -30000, 0, 0), &monitors)
            .expect("画面外なので補正されるはず");
        assert!(is_reachable(&fixed, &monitors.work_areas));
    }
}
