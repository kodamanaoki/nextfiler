//! `ItemListView` のラバーバンド（ドラッグ矩形）選択（#838）。
//!
//! 余白で左ボタンを押してドラッグすると選択矩形が伸び、矩形と交差する項目が選択される
//! （Explorer / KDE Dolphin 相当）。List / Grid 共通で、幾何は
//! [`Layouter::indices_in_rect`] が、選択集合への反映は
//! [`ItemListController::on_rubber_band`] が担い、ここは Win32 側の状態遷移
//! （開始判定・キャプチャ・追従・端の自動スクロール・確定/中断）だけを持つ。
//!
//! 内部 D&D（#587, [`dnd`](super::dnd)）との切り分けは押下位置で決まる。行の上なら D&D、
//! 行の無い余白ならラバーバンド。どちらも `DragDetect` で閾値超えを待ってから始めるため、
//! 閾値未満で離した場合は従来どおり単なるクリック（余白なら選択解除）になる。

use super::*;
use crate::presentation::itemviews::layouter::rect_from_points;
use crate::presentation::itemviews::selection_manager::SelectionSnapshot;

/// ラバーバンドの進行状態（#838）。非アクティブなら `active` が `None`。
#[derive(Default)]
pub(super) struct RubberBand {
    pub active: Option<ActiveBand>,
}

/// 進行中の矩形。座標系の扱いに注意（下のフィールド doc を参照）。
pub(super) struct ActiveBand {
    /// 起点の x（クライアント座標）。本ビューは横スクロールを持たないためスクロールの影響を
    /// 受けない。
    anchor_x: i32,
    /// 起点の y（ヘッダー直下を 0 とする**コンテンツ座標**）。端の自動スクロールで内容が動いても
    /// 掴んだ位置が項目に対して固定されるよう、スクロール量を畳み込んで持つ。クライアント座標へ
    /// 戻すのは [`Self::anchor_client_y`]。
    anchor_content_y: i32,
    /// 直近のカーソル位置（クライアント座標）。自動スクロールのティックでも使うため保持する。
    cur: POINT,
    /// Ctrl 併用（加算）のときだけ `Some`。ドラッグ開始時点の選択・チェックを基準に矩形を加える。
    base: Option<SelectionSnapshot>,
    /// 中断（Esc / キャプチャ喪失）で戻すための開始時点の選択状態一式。
    restore: SelectionSnapshot,
    /// 開始時点の並びの版数（[`SelectionManager::structure_epoch`]）。
    ///
    /// `base` / `restore` が持つのは**表示 index** なので、ドラッグ中に行の挿入・削除・並べ替え
    /// （監視の差分適用・一覧の差し替え・ソート）が起きた時点で別の項目を指すようになる。live
    /// selection のほうは安定 ID で再マップされるため、ズレるのはこの写しだけ。版数が変わったら
    /// [`discard`] でドラッグを打ち切る（構造を変える側に「ラバーバンドを覚える」責務を持たせない
    /// ため、経路を列挙せず `set_count` / `remap` が必ず進めるこの値で検出する）。
    structure_epoch: u64,
    /// 端ホバーの自動スクロール方向（`-1`＝上 / `+1`＝下 / `0`＝停止）。向きが変わった瞬間だけ
    /// `AUTOSCROLL_TIMER_ID` を張り直す。
    autoscroll_dir: i32,
}

impl ActiveBand {
    /// 起点のクライアント y。現在のスクロール量から復元する。
    fn anchor_client_y(&self, state: &ViewState) -> i32 {
        self.anchor_content_y + state.metrics.header_height - state.layouter.scroll_offset()
    }
}

/// このビューがラバーバンド進行中か。
pub(super) fn is_active(state: &ViewState) -> bool {
    state.rubber.active.is_some()
}

/// `(x, y)` がラバーバンドを開始できる余白かを返す。
///
/// 対象は List / Grid のみ（ツリーは単独選択のビューなので矩形選択を持たない）。行の上
/// （チェックボックス・`..` を含む）とヘッダー領域は除く。詳細表示で列幅より右の余白は
/// [`Layouter::hit_test`] が `None` を返すため、ここで余白として拾われる。
pub(super) fn can_start(state: &ViewState, x: i32, y: i32) -> bool {
    if !matches!(state.mode, ViewMode::List | ViewMode::Grid) {
        return false;
    }
    if y < state.metrics.header_height {
        return false;
    }
    state.layouter.hit_test(x, y).is_none()
}

/// ラバーバンドを開始する。`DragDetect` で閾値超えを確認した後に呼ぶこと。
///
/// `ctrl` が真なら開始時点の選択へ**加算**するモードで始める（矩形から外れた項目は開始時点の
/// 状態へ戻る）。偽なら矩形の内容で置き換える。
pub(super) fn begin(hwnd: HWND, x: i32, y: i32, ctrl: bool) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let snapshot = state.selection.snapshot();
        state.rubber.active = Some(ActiveBand {
            anchor_x: x,
            anchor_content_y: y - state.metrics.header_height + state.layouter.scroll_offset(),
            cur: POINT { x, y },
            base: ctrl.then(|| snapshot.clone()),
            restore: snapshot,
            structure_epoch: state.selection.structure_epoch(),
            autoscroll_dir: 0,
        });
    }
    // キーフィルター（`keyboard::navigation`）がビューの `WM_KEYDOWN` より前に Esc を解決するため、
    // 「ドラッグ中の Esc は終了確認を出さない」はプロセスグローバルで伝える（#587 と同じ仕組み）。
    set_rubber_band_in_progress(true);
    unsafe {
        SetCapture(hwnd);
    }
    // 初回の矩形は**押下点ではなく現在のカーソル位置**で作る。`DragDetect` はカーソルが閾値を
    // 越えるまで待ってから戻るので、この時点でカーソルは既に押下点から離れている。押下点のまま
    // だと、閾値を越えた直後に離された場合（追従の `WM_MOUSEMOVE` が 1 度も来ない）に 1px の
    // 矩形で確定してしまい、実際に横切った行を取りこぼす。
    let (cx, cy) = cursor_client(hwnd).unwrap_or((x, y));
    on_mouse_move(hwnd, cx, cy);
}

/// 現在のカーソル位置をこのビューのクライアント座標で返す。取得できなければ `None`。
fn cursor_client(hwnd: HWND) -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            return None;
        }
    }
    Some((pt.x, pt.y))
}

/// `ViewState` の借用を手放した**あと**に行う Win32 側の後始末（#838）。
///
/// タイマー API とキャプチャ解放を借用中に呼ばないための受け渡し。とくに `ReleaseCapture` は
/// **同期で `WM_CAPTURECHANGED` を送る**ため、`&mut ViewState` を持ったまま呼ぶとハンドラーが
/// `state_mut` で同じ状態への 2 本目の可変参照を作ってしまう。
#[derive(PartialEq, Eq, Clone, Copy)]
enum Post {
    /// 何もしない。
    Nothing,
    /// 端に入った: 自動スクロールタイマーを張る。
    StartScroll,
    /// 端から出た: 自動スクロールタイマーを止める。
    StopScroll,
    /// ドラッグを破棄した: タイマー停止・キャプチャ解放・再描画。
    Discarded,
}

/// [`Post`] を実行する。借用スコープを抜けてから呼ぶこと。
fn run_post(hwnd: HWND, post: Post) {
    unsafe {
        match post {
            Post::Nothing => {}
            Post::StartScroll => {
                SetTimer(
                    Some(hwnd),
                    AUTOSCROLL_TIMER_ID,
                    AUTOSCROLL_INTERVAL_MS,
                    None,
                );
            }
            Post::StopScroll => {
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
            }
            Post::Discarded => {
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                // 誘発される `WM_CAPTURECHANGED`→[`cancel`] は `active` が既に `None` なので no-op。
                let _ = ReleaseCapture();
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

/// ドラッグ中のマウス移動。矩形を更新して選択へ反映し、端では自動スクロールを回す。
pub(super) fn on_mouse_move(hwnd: HWND, x: i32, y: i32) {
    let post = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // 方向の判定はビュー全体（スクロール量・寸法）を見るため、`active` を可変で掴む前に済ませる。
        let dir = edge_scroll_dir(state, y);
        let Some(band) = state.rubber.active.as_mut() else {
            return;
        };
        band.cur = POINT { x, y };
        let prev_dir = std::mem::replace(&mut band.autoscroll_dir, dir);
        // 破棄したらタイマーは張らない（`active` が無いのに共有タイマーだけが回り続けるため）。
        if apply(hwnd, state) {
            Post::Discarded
        } else if dir != 0 && dir != prev_dir {
            Post::StartScroll
        } else if dir == 0 && prev_dir != 0 {
            Post::StopScroll
        } else {
            Post::Nothing
        }
    };
    run_post(hwnd, post);
}

/// `AUTOSCROLL_TIMER_ID` の発火をラバーバンドとして処理したなら `true`。進行中でなければ
/// `false` を返し、呼び出し側は D&D の自動スクロール（[`dnd::on_autoscroll_tick`]）へ回す。
pub(super) fn on_autoscroll_tick(hwnd: HWND) -> bool {
    let post = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let Some(dir) = state.rubber.active.as_ref().map(|b| b.autoscroll_dir) else {
            return false;
        };
        if dir == 0 {
            return true; // ラバーバンド中ではあるが端から離れている（タイマーは次の移動で止まる）。
        }
        let cmd = if dir < 0 {
            SB_LINEUP.0 as u32
        } else {
            SB_LINEDOWN.0 as u32
        };
        handle_vscroll(hwnd, state, cmd);
        // 内容が動いた＝起点（コンテンツ座標に固定）に対する矩形が伸びる。カーソルは動いていない
        // ので `cur` はそのまま使う。
        if apply(hwnd, state) {
            Post::Discarded
        } else {
            Post::Nothing
        }
    };
    run_post(hwnd, post);
    // 通常スクロールと同じ scroll activity として扱い、ロール解決の pause/resume に乗せる。
    on_scroll_activity(hwnd);
    true
}

/// 現在の矩形から選択を作り直し、再描画を要求する。
///
/// ドラッグ中に一覧の並びが変わっていたら `active` を落として `true`（＝破棄した）を返す。
/// Win32 側の後始末（タイマー停止・キャプチャ解放）は呼び出し側が借用を手放してから
/// [`run_post`] で行う。
fn apply(hwnd: HWND, state: &mut ViewState) -> bool {
    // 並びが変わっていたら、この先の `base` / `restore` はもう別の項目を指す。
    if take_if_list_changed(state) {
        return true;
    }
    let Some(band) = state.rubber.active.as_ref() else {
        return false;
    };
    let rect = rect_from_points(
        (band.anchor_x, band.anchor_client_y(state)),
        (band.cur.x, band.cur.y),
    );
    // 大きな矩形では交差 index が件数ぶんまで膨らむ（1 回の移動ごとに集合を作り直す）。件数に
    // 比例するのは矩形が実際に覆っている範囲だけで、一覧全体の走査は行わない。
    let indices = state.layouter.indices_in_rect(rect);
    let base = band.base.clone();
    // モデルが未設定（一覧の差し替え直後など）でも矩形は伸ばして描く。選択は変えようがないが、
    // ここで抜けると再描画されず「ドラッグに反応しない」ように見える。
    if let Some(model) = state.model.as_deref() {
        ItemListController::on_rubber_band(&mut state.selection, model, &indices, base.as_ref());
    }
    // **戻り値（変わった項目, #1695）は使わず、必ず全面を無効化する。** 矩形そのものが
    // 前のコマの位置から動いており、選択が 1 件も変わらないコマでも消し跡が残るため。
    // ここを「変わった項目だけ」に絞ると、選択が変わらない間だけ矩形が伸びない形で壊れる
    // （`scroll_shift` がラバーバンド中の画素ずらしを禁じているのと同じ理由）。
    //
    // `InvalidateRect` は `WM_PAINT` をキューに積むだけで再入しないため、借用中でも安全。
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    false
}

/// ドラッグを確定する（`WM_LBUTTONUP`）。選択はそのまま残す。`(x, y)` は離した位置
/// （クライアント座標）。
pub(super) fn finish(hwnd: HWND, x: i32, y: i32) {
    if unsafe { state_mut(hwnd) }.is_none_or(|s| s.rubber.active.is_none()) {
        return;
    }
    // 離した位置を最後に反映してから畳む。`DragDetect` の直後に離された場合など、追従の
    // `WM_MOUSEMOVE` を 1 度も受けていないことがあるため（`begin` の初回反映と対）。
    on_mouse_move(hwnd, x, y);
    stop_autoscroll(hwnd);
    // `ReleaseCapture` は `WM_CAPTURECHANGED`→[`cancel`] を誘発するため、先に状態を畳む
    // （`cancel` は `active` が `None` なら no-op）。
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.rubber.active = None;
    }
    set_rubber_band_in_progress(false);
    unsafe {
        let _ = ReleaseCapture();
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// ドラッグを中断する（Esc / キャプチャ喪失）。開始時点の選択・フォーカスへ戻す。
/// 進行中でなければ何もしない（`ReleaseCapture` 由来の再入で二重実行されても安全）。
pub(super) fn cancel(hwnd: HWND) {
    // `WM_CAPTURECHANGED` は D&D の終了でも届くため、**進行中を確かめてからタイマーへ触れる**。
    // 先に止めると、ラバーバンドと共有している `AUTOSCROLL_TIMER_ID` を D&D の自動スクロール
    // 中に横から止めてしまう。
    let was_active = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        match state.rubber.active.take() {
            Some(band) => {
                // 並びが変わった後は復元しない（写しは古い表示 index なので、別項目を選択・
                // チェックしてしまう）。live selection は安定 ID で再マップ済みなのでそのまま
                // 残すのが正しい。
                if band.structure_epoch == state.selection.structure_epoch() {
                    state.selection.restore(&band.restore);
                }
                true
            }
            None => false,
        }
    };
    if !was_active {
        return;
    }
    set_rubber_band_in_progress(false);
    // 借用を手放してからタイマーを止める。`ReleaseCapture` はここでは呼ばない: この関数は
    // キャプチャ喪失後（`WM_CAPTURECHANGED`）か、呼び出し側が解放済みの Esc から来るため、
    // ここで解放すると**キャプチャを奪った側**のキャプチャを落としかねない。
    stop_autoscroll(hwnd);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// ドラッグ中に一覧の並びが変わっていたら `active` を落とす（#838）。落としたら `true`。
///
/// **現在の選択には触らない。** live selection は安定 ID で再マップ済みで正しく、ズレているのは
/// `base` / `restore`（開始時点の表示 index の写し）だけだからで、ここで復元・加算すると
/// ユーザーが見ていない項目を選択・チェックしてしまう（チェックはそのままコピー・削除の対象に
/// なる）。
///
/// ここでは**状態を落とすだけ**で Win32 には触れない。タイマー停止・キャプチャ解放は
/// 呼び出し側が借用を手放してから [`run_post`] で行う（`Post::Discarded`）。
fn take_if_list_changed(state: &mut ViewState) -> bool {
    let changed = state
        .rubber
        .active
        .as_ref()
        .is_some_and(|b| b.structure_epoch != state.selection.structure_epoch());
    if changed {
        state.rubber.active = None;
        set_rubber_band_in_progress(false);
    }
    changed
}

/// 自動スクロールのタイマーを止める。確定・中断の双方から呼ぶ。
fn stop_autoscroll(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
    }
}

/// 描画用の選択矩形（クライアント座標）。進行中でなければ `None`。
pub(super) fn band_rect(state: &ViewState) -> Option<Rect> {
    let band = state.rubber.active.as_ref()?;
    Some(rect_from_points(
        (band.anchor_x, band.anchor_client_y(state)),
        (band.cur.x, band.cur.y),
    ))
}

/// クライアント Y 座標に応じた自動スクロール方向（`-1`＝上 / `+1`＝下 / `0`＝停止）。帯幅は 1 行分。
///
/// [`dnd`](super::dnd) 側の同名判定と違い、**ビューの外へ出た座標も端として扱う**。ラバーバンドは
/// マウスをキャプチャしており、ビュー外へ引っ張ったままのドラッグでもスクロールを続けたいため
/// （D&D 側はカーソル直下のビューにしか座標が来ないので、この差は挙動に影響しない）。
fn edge_scroll_dir(state: &ViewState, y: i32) -> i32 {
    if state.layouter.max_scroll_offset() <= 0 {
        return 0;
    }
    let header = state.metrics.header_height;
    let edge = state.metrics.row_height.max(16);
    let bottom = state.viewport_height;
    if y < header + edge {
        -1
    } else if y > bottom - edge {
        1
    } else {
        0
    }
}
