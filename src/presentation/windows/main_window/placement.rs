//! ウィンドウ位置の画面外復帰（#1419）。
//!
//! 保存済みのウィンドウ矩形（`[window]` の `x` / `y` / `width` / `height`）は、次の起動までに
//! モニター構成が変わりうる。ノート PC を外部ディスプレイから外した／会議室のプロジェクターを
//! 抜いた、という日常の操作で、前回の位置が**どのモニターにも載っていない**状態になる。
//! そのまま `CreateWindowExW` へ渡すと、ウィンドウは見えない場所で生き続けて操作できない。
//!
//! ここは「どこに置き直すか」を決める層で、次の 3 つの入口から使う。
//!
//! - 起動時（[`restore_saved_placement`] → [`ensure_window_reachable`]）: 窓を作った直後。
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
//! # 座標系 —— 保存値をスクリーン座標として扱わない
//!
//! **判定は必ず `GetWindowRect`（スクリーン座標）に対して行い、設定ファイルの `x` / `y` は
//! 直接見ない。** 保存値の出どころは `LayoutController::save_config` の `GetWindowPlacement`
//! の `rcNormalPosition` で、これは**ワークスペース座標**——主モニター作業領域の原点基準
//! なので、タスクバーを上端／左端に置いた環境ではスクリーン座標と食い違う。判定に持ち込むと
//! 「作業領域の上端に置いて終了した窓」が毎回画面外と誤判定され、起動のたびに中央へ飛ぶ。
//! 同じ理由で復元も `SetWindowPos` 系では行わず [`restore_saved_placement`] が
//! `SetWindowPlacement` を使う（Microsoft も `WINDOWPLACEMENT` の座標は
//! `GetWindowPlacement` / `SetWindowPlacement` の間でだけ使うよう明記している）。
//! **この 2 つを守れば座標系の変換は 1 か所も要らない**——原点がどこかを知らずに済む。
//!
//! 判定と移動に出てくる値はすべて仮想スクリーンの**実ピクセル**（マニフェストは
//! PerMonitorV2）。サイズは前回のモニターの DPI で決まった実ピクセルなので、DPI の違う
//! モニターへ引き戻すと物理的な大きさは保たれる（見かけの相対サイズは変わる）。作業領域より
//! 大きい場合は [`centered_in`] がクランプする。

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, MONITORINFOF_PRIMARY, SHOW_WINDOW_CMD, SW_HIDE, SW_RESTORE,
    SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPlacement,
    SetWindowPos, ShowWindow, WINDOWPLACEMENT,
};
use windows::core::BOOL;

/// 到達可能性を見るウィンドウ上端の帯の高さ（実ピクセル）。タイトルバー 1 本ぶんの目安。
pub const TITLE_BAND_PX: i32 = 32;

/// 帯が作業領域と重なっていなければならない最小の水平幅（実ピクセル）。
/// これを下回るとタイトルバーを掴む余地が無く、実質操作できない。
pub const MIN_VISIBLE_WIDTH_PX: i32 = 96;

/// モニター構成のスナップショット。
pub struct Monitors {
    /// 各モニターの作業領域（`MONITORINFO.rcWork`、スクリーン座標）。
    pub work_areas: Vec<RECT>,
    /// 主モニターの作業領域。引き戻し先はここで固定する（「いちばん近いモニター」だと
    /// 構成変更のたびに行き先が変わり、利用者が探す場所を決められない）。
    pub primary: RECT,
}

// 幅・高さと重なりの計算はすべて飽和演算で行う。壊れた設定ファイル（`x = 2147483647` 等）が
// `CreateWindowExW` へ渡ると、`GetWindowRect` が極端な矩形を返しうる。素の減算だと debug
// ビルドでオーバーフロー panic になり、**設定ファイルを手で直すまで起動できない**。
fn width_of(rect: &RECT) -> i32 {
    rect.right.saturating_sub(rect.left)
}

fn height_of(rect: &RECT) -> i32 {
    rect.bottom.saturating_sub(rect.top)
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
    let band_bottom = rect.top.saturating_add(TITLE_BAND_PX.min(rect_height));

    work_areas.iter().any(|work| {
        let overlap_w = rect
            .right
            .min(work.right)
            .saturating_sub(rect.left.max(work.left));
        let overlap_h = band_bottom
            .min(work.bottom)
            .saturating_sub(rect.top.max(work.top));
        overlap_w >= needed && overlap_h > 0
    })
}

/// `width` × `height` を `work` の中央へ置いた矩形。`work` に収まらないサイズはクランプする。
pub fn centered_in(width: i32, height: i32, work: &RECT) -> RECT {
    let work_w = width_of(work).max(1);
    let work_h = height_of(work).max(1);
    let w = width.clamp(1, work_w);
    let h = height.clamp(1, work_h);
    let left = work.left.saturating_add((work_w - w) / 2);
    let top = work.top.saturating_add((work_h - h) / 2);
    RECT {
        left,
        top,
        right: left.saturating_add(w),
        bottom: top.saturating_add(h),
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

/// 保存済みの `[window]` の矩形を、作ったばかりの窓へ**保存したときと同じ座標系で**戻す。
///
/// 保存側（`LayoutController::save_config`）は `GetWindowPlacement` の `rcNormalPosition` を
/// 書いている。同じ構造体を `SetWindowPlacement` へ返せば、その座標がスクリーン座標なのか
/// ワークスペース座標なのかを**こちらが知らなくても**往復が閉じる。`CreateWindowExW` や
/// `SetWindowPos` に渡すとタスクバーが上端／左端にある環境で原点ぶんずれ、Microsoft の言う
/// 「ウィンドウが起動のたびに画面を這い上がる」になる。
///
/// 最大化状態の復元はここでは行わない（呼び出し側が `ShowWindow` で行う既存の経路のまま）。
/// `showCmd` に `SW_SHOWMAXIMIZED` を入れると `ptMaxPosition` の扱いまで抱え込むことになり、
/// 「復元位置を戻す」というこの関数の役割から外れる。
///
/// # 保存位置が画面外だったことの検出
///
/// `SetWindowPlacement` は画面外の矩形を**そのまま受け付けず、画面内へ寄せる**（実測: 保存値
/// `(-30000, -30000)` は主モニターの左上 `(0, 0)` に着地した）。つまり復元後の窓は既に
/// 「どこかのモニターに載っている」状態で、[`ensure_window_reachable`] の判定には引っかからない。
///
/// そこで復元後に `GetWindowPlacement` を読み直し、**要求した `rcNormalPosition` の左上と
/// 違っていれば OS が寄せた＝保存位置はどのモニターにも載っていなかった**と判定して、改めて
/// 主モニター中央へ置き直す。比較はワークスペース座標どうしなので、ここでも座標系の変換は要らない。
/// 大きさ（`right` / `bottom`）は比べない——最小サイズ（`WM_GETMINMAXINFO`）で広げられただけの
/// 場合まで「画面外だった」と読んでしまうため。
///
/// `show_cmd` は `SetWindowPlacement` が内部で `ShowWindow` に渡す値。通常起動は
/// `SW_SHOWNORMAL`、トレイ格納状態で建てる `--tray` 起動（#2191）は `SW_HIDE`——`showCmd` を
/// 通さない形が無いので、ここで隠したまま矩形だけを戻す。**隠したまま建てる窓では上の
/// 「主モニター中央へ置き直す」を行わない**——[`center_window_on_primary`] は最大化中なら
/// `SW_RESTORE`（表示してしまう）し、隠れた最大化窓（`WS_MAXIMIZE` スタイルで建てる。`showCmd`
/// は `SW_HIDE` を返す）ならスタイルを残したまま通常サイズの矩形へ動かす。OS が寄せた位置は
/// 既にどこかのモニターに載っているので、そのまま受け入れてログだけ残す。
pub fn restore_saved_placement(
    hwnd: HWND,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    show_cmd: SHOW_WINDOW_CMD,
) {
    let requested = RECT {
        left: x,
        top: y,
        right: x.saturating_add(width),
        bottom: y.saturating_add(height),
    };
    let placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: show_cmd.0 as u32,
        rcNormalPosition: requested,
        ..Default::default()
    };
    if let Err(e) = unsafe { SetWindowPlacement(hwnd, &placement) } {
        log::warn!("保存されたウィンドウ位置の復元に失敗: {e:?}");
        return;
    }
    let Some(restored) = window_placement(hwnd) else {
        return;
    };
    if restored.rcNormalPosition.left == requested.left
        && restored.rcNormalPosition.top == requested.top
    {
        return;
    }
    if show_cmd == SW_HIDE {
        log::warn!(
            "保存されたウィンドウ位置がどのモニターにも載っていない。隠したまま建てる窓なので \
             OS が寄せた位置をそのまま使う: {requested:?} -> {:?}",
            restored.rcNormalPosition
        );
        return;
    }
    log::warn!(
        "保存されたウィンドウ位置がどのモニターにも載っていないため主モニター中央へ復帰: \
         {requested:?} -> OS が {:?} へ寄せた",
        restored.rcNormalPosition
    );
    center_window_on_primary(hwnd);
}

/// `hwnd` が画面外なら主モニター中央へ引き戻す。
///
/// 入口は起動直後（[`restore_saved_placement`] の後）と `WM_DISPLAYCHANGE`。判定は
/// `GetWindowRect` が返す**スクリーン座標**に対して行うので、設定ファイルの座標系に依存しない。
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
    let Some(target) = ensure_reachable(&rect, &monitors) else {
        return;
    };
    log::warn!(
        "ウィンドウがどのモニターにも載っていないため主モニター中央へ移動: {rect:?} -> {target:?}"
    );
    move_and_center(hwnd, &target, &monitors.primary);
}

/// カスケードのずらし幅。単位は `rcNormalPosition` のもの（保存値と同じ）。Explorer / Files の
/// 新規窓と同程度。実測（#798、主モニター 150%）では画面上 27px＝40 DIP ずれた——
/// `SetWindowPlacement` へ渡す値は保存値と同じ規則で扱われるので、物理 px を期待しない。
pub const CASCADE_OFFSET_PX: i32 = 40;

/// `source` の**通常時の矩形**を右下へ [`CASCADE_OFFSET_PX`] ずらした矩形を返す（#798）。
///
/// 純粋関数。画面内へ収める判断は含めない——建てた後に [`ensure_window_reachable`] が
/// 見る（元の窓がモニターの端にあっても、新しい窓が消えるのはそれで防げる）。
pub fn cascaded(source: &RECT) -> RECT {
    RECT {
        left: source.left + CASCADE_OFFSET_PX,
        top: source.top + CASCADE_OFFSET_PX,
        right: source.right + CASCADE_OFFSET_PX,
        bottom: source.bottom + CASCADE_OFFSET_PX,
    }
}

/// 新しい窓を `source` からカスケードで置くときの `(x, y, width, height)`。
///
/// **ワークスペース座標**（`GetWindowPlacement` の `rcNormalPosition`）で返す。使う側は
/// 保存値と同じく [`restore_saved_placement`]（`SetWindowPlacement`）へ渡すこと——
/// `CreateWindowExW` / `SetWindowPos` にそのまま渡すと、タスクバーを上端／左端に置いた
/// 環境でその厚みぶんずれる（モジュール冒頭の「座標系」節）。`rcNormalPosition` を採るのは
/// 元の窓が最大化中でも「復元したときの大きさ」で建てるため。矩形が取れない（壊れた窓）
/// なら `None`。
pub fn cascade_from(source: HWND) -> Option<(i32, i32, i32, i32)> {
    let r = cascaded(&window_placement(source)?.rcNormalPosition);
    Some((r.left, r.top, width_of(&r), height_of(&r)))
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
    let Some(before) = window_rect(hwnd) else {
        return;
    };
    let target = centered_in(width_of(&before), height_of(&before), &monitors.primary);
    move_and_center(hwnd, &target, &monitors.primary);
}

/// `target` へ移動し、DPI 差でウィンドウの大きさが付け替わったら一度だけ中央を取り直す
/// （[`recentered`] 参照）。
fn move_and_center(hwnd: HWND, target: &RECT, work: &RECT) {
    move_window(hwnd, target);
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

    /// 極端な矩形（壊れた設定ファイルが `CreateWindowExW` まで届いた場合）でも panic しない。
    ///
    /// 重なりや幅の計算を素の減算で書くと debug ビルドでオーバーフロー panic になり、
    /// **設定ファイルを手で直すまで起動できない**。
    #[test]
    fn extreme_rects_do_not_overflow() {
        let extremes = [
            RECT {
                left: i32::MIN,
                top: i32::MIN,
                right: i32::MAX,
                bottom: i32::MAX,
            },
            RECT {
                left: i32::MAX,
                top: i32::MAX,
                right: i32::MIN,
                bottom: i32::MIN,
            },
            RECT {
                left: i32::MAX - 1,
                top: i32::MAX - 1,
                right: i32::MAX,
                bottom: i32::MAX,
            },
        ];
        let monitors = Monitors {
            work_areas: vec![primary(), secondary_right()],
            primary: primary(),
        };
        for r in extremes {
            // 判定・補正・中央取り直しのどれも panic しない。補正されたなら掴める位置になる。
            if let Some(fixed) = ensure_reachable(&r, &monitors) {
                assert!(is_reachable(&fixed, &monitors.work_areas), "{fixed:?}");
                assert!(recentered(&fixed, &monitors.primary).is_none(), "{fixed:?}");
            }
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
