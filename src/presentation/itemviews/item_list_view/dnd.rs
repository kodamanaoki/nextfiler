//! `ItemListView` の内部 D&D プロトコル（#587）と、ドラッグ中の自動スクロール・スプリング
//! ローディング（#590 / #902）。
//!
//! ソース側（マウスキャプチャ保持・カーソル直下の対象ビュー追跡・ドロップ確定）と対象側
//! （`ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE` 受信・ドロップ先ハイライト判定・端ホバー自動スクロール・
//! フォルダー上滞留での自動展開/画面遷移）の双方をここへ集約する。ローカルは `CF_HDROP`、非ローカルは
//! 遅延レンダリングの独自 `IDataObject` で OLE ドラッグへ委ね（#597）、いずれも作れない場合だけ手動
//! 内部 D&D へ落ちる。
//!
//! ドラッグ進行フラグ・カーソルのプロセスグローバル（`DRAG_IN_PROGRESS` / `DRAG_CURSOR`）と、
//! 外部 D&D 向けの入口（[`send_external_drag_over`](super::send_external_drag_over) 等）は親モジュール
//! 側に残す。`wnd_proc` からは `pub(super)` の各ハンドラーを呼ぶ。

use super::*;
use crate::presentation::components::specs::DragStartPlan;

/// ドラッグ滞留で発火するスプリングローディングの対象（#590 / #902）。`ILVM_DRAG_OVER` で
/// カーソル直下から求め、変わるたび `SPRING_TIMER_ID` を張り直す。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SpringTarget {
    /// ツリーの折り畳みフォルダー行を展開する（#590）。値は表示インデックス。
    TreeExpand(usize),
    /// List/Grid のフォルダー行（`..` を含む）へ画面遷移する（#902）。値は表示インデックス。
    ListNavigate(usize),
}

/// 内部/外部 D&D（#587/#588/#590）の進行状態。ドラッグ元（マウスキャプチャ・対象ビュー追跡・
/// ドロップ確定・右ドラッグ保留）とドロップ先（ハイライト・端ホバー自動スクロール・スプリング
/// ローディング）の両役割で使うフィールドを 1 箇所へ集約する。`ViewState` から括り出すことで、#838
/// （ラバーバンド矩形選択）がドラッグ状態と衝突せずここへ状態を追加できる。
#[derive(Default)]
pub(super) struct DndState {
    /// 内部 D&D（#587）でこのビューがドラッグ元として進行中か。`true` の間はマウスキャプチャを
    /// 保持し、`WM_MOUSEMOVE`/`WM_LBUTTONUP` をドラッグ処理へ回す。
    pub dragging: bool,
    /// 手動内部 D&D が開始時に取ったマークの控え（#1394）。`finish_drag`/`cancel_drag` が後始末
    /// する（何も運ばなければ取り消す。#2463）。
    pub mark_capture: Option<CaptureUndo>,
    /// ドラッグ中に最後に `ILVM_DRAG_OVER` を送った対象ビュー（ソース側のみ使用）。対象が変わった
    /// ら旧対象へ `ILVM_DRAG_LEAVE` を送ってハイライトを消すための追跡。
    pub last_over_view: Option<HWND>,
    /// このビューが受けているドロップ先ハイライト（対象側で設定・描画）。
    pub drop_highlight: DropHighlight,
    /// ドロップ確定情報（#587）。`WM_LBUTTONUP` で確定し、親が `take_pending_drop` で引き取る。
    pub pending_drop: Option<PendingDrop>,
    /// 端ホバー自動スクロールの方向（#590）。`-1`＝上 / `+1`＝下 / `0`＝停止。`ILVM_DRAG_OVER`
    /// で更新し、`AUTOSCROLL_TIMER_ID` の発火で 1 行ずつスクロールする。対象側で使う。
    pub autoscroll_dir: i32,
    /// 自動スクロール発火時にハイライトを再計算するための、最後のドラッグオーバー位置
    /// （クライアント座標）。スクロールで内容が動いてもカーソル直下の行を追従させる。
    pub drag_over_pt: POINT,
    /// スプリングローディングタイマーが狙っている対象（#590 ツリー展開 / #902 リスト遷移）。
    /// `ILVM_DRAG_OVER` で対象が変わるたびタイマーを張り直す。`SPRING_TIMER_ID` 発火で実行。
    pub spring_target: Option<SpringTarget>,
    /// リストのスプリング遷移（#902）を発火したあと、再武装を止めているか。遷移は非同期（列挙
    /// ジョブ）なので、これが無いと**遷移前の古い一覧**の上で連続発火し、意図しない階層まで
    /// 潜ってしまう。[`ItemListView::set_model`](super::ItemListView::set_model)（＝遷移先の一覧が
    /// 届いた）と `ILVM_DRAG_LEAVE` で解除する。
    pub spring_disarmed: bool,
    /// スプリング遷移（#902）の遷移先の表示インデックス。`SPRING_TIMER_ID` 発火で立て、親が
    /// `ILVN_SPRING_NAVIGATE` 受信時に `take_pending_spring` で引き取る。
    pub pending_spring: Option<usize>,
    /// 直近のドラッグオーバー位置がドロップ可能だったか（#590）。自動スクロールはドロップ可否に
    /// 依らず動くが、ハイライトは可能なときだけ出すため、スクロール中のハイライト再計算で参照する。
    pub drag_over_droppable: bool,
    /// 右ボタンドラッグの保留状態（#590）。`WM_RBUTTONDOWN` で `(開始スクリーン座標, 掴んだ行)` を
    /// 立て `SetCapture`、`WM_MOUSEMOVE` で閾値超えなら右ドラッグ開始、`WM_RBUTTONUP` で未移動なら
    /// 通常の右クリック（コンテキストメニュー）へ。`DragDetect` は左ボタン専用のため自前で検出する。
    pub rdrag: Option<(POINT, usize)>,
}

/// `(x, y)` がドラッグ開始候補の行か判定し、対象の表示インデックスを返す。チェックボックス /
/// 展開トグル glyph 上、`..`、行外は対象外（`None`）。
pub(super) fn drag_candidate_index(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    let index = state.layouter.hit_test(x, y)?;
    if state.mode == ViewMode::Tree {
        if input::click_in_expander(state, index, x, y) {
            return None;
        }
    } else if input::click_in_checkbox(state, index, x, y) {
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

/// ドラッグ開始点。スプリング遷移（#902）が残した凍結ドラッグソースを捨て、掴んだノードが
/// ツリーのピンなら並べ替えの武装を立てる（#1899）。
///
/// **どちらもドラッグを 1 つ始めるたびにここで決め直す。** 前のドラッグの値が残っていると、
/// 凍結は別のファイルを転送し、武装は外部からのドラッグを並べ替えに化けさせる。
///
/// `allow_pinned_reorder` が偽なら武装せず畳む。右ボタンドラッグ（#590）がそれで、あちらは
/// ドロップ時にコピー / 移動 / ショートカットのメニューを出す——並べ替えにはその 3 択が無いので、
/// 「押せるのに何も起きない項目」を見せないためにジェスチャーごと従来の転送に残す。
///
/// 戻り値は直前のマークの控え（#1394）の取り消し口。ドラッグが始まらなかったら
/// [`try_begin_external_drag`] がこれで控えを取り消す（#2448）。控えなかった（ツリーから・
/// 状態が引けない）ら `None`。
fn begin_drag_source(view: HWND, allow_pinned_reorder: bool) -> Option<CaptureUndo> {
    with_window_state(view, |_parent, state| {
        // 一覧からのドラッグもマークを対象に取る操作なので、直前のマークを控える（#1394）。
        // ツリーも同じ `ItemListView`（tree モード）でここを通るが、運ぶのはツリーのノードで
        // 一覧のマークではないので控えない——控えると、マークを使っていない操作が前の世代を潰す。
        let from_tree = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.get_handle() == view);
        let undo = (!from_tree).then(|| MarkMemoryController::capture(state));
        FileOperationController::clear_drag_source(state);
        if allow_pinned_reorder {
            FileOperationController::arm_pinned_drag(state, view);
        } else {
            FileOperationController::disarm_pinned_drag(state);
        }
        undo
    })
    .flatten()
}

/// いま掴んでいる行がツリーのピン（＝ドラッグの意味が並べ替えになる行）か（#1899）。
///
/// `WM_LBUTTONDOWN` の `DragDetect` 分岐が既に掴んだ行を単独選択しているので、武装
/// （[`begin_drag_source`]）とまったく同じ導出＝ビューの選択ノードを読む。
pub(super) fn grabbed_pinned_row(view: HWND) -> bool {
    with_window_state(view, |_parent, state| {
        FileOperationController::is_pinned_row_selected(state, view)
    })
    .unwrap_or(false)
}

/// ドラッグの終端。ピン留めの並べ替えの武装を畳む（#1899）。
fn disarm_pinned_drag(view: HWND) {
    with_window_state(view, |_parent, state| {
        FileOperationController::disarm_pinned_drag(state);
    });
}

/// NextFiler → 外部ドラッグ（#589 / #597）を試みる。ローカルソースは `CF_HDROP` でシェル製
/// `IDataObject`、非ローカル（クラウド/アーカイブ）は遅延レンダリングの独自 `IDataObject` で
/// `DoDragDrop`（モーダル）を起動し、外部・内部いずれへのドロップも OS／登録済み `IDropTarget` に
/// 振り分けさせる。外部 move 確定なら元を削除する（ローカル＝完全削除 / クラウド＝delete ジョブ）。
/// OLE ドラッグを行ったなら `true`、何もできなければ `false`（呼び出し側は手動内部 D&D へ
/// フォールバック）。
///
/// **始まらなかった／何も運ばずに終わったドラッグは直前のマークの控え（#1394）を残さない**
/// （#2448 / #2463）。控えはモーダルのドロップでマークが変わる前に取る必要があるので先に取り、
/// 始まらなかった（`false`）か、始まっても何も運ばなかった（Esc・ドロップ先なし・自前ドロップ先の
/// 右メニューのキャンセル）なら取り消す。始まらなかった右ドラッグはそこで何もせず終わり、左ドラッグは
/// 続く手動内部 D&D の [`begin_drag`] が控え直す。
pub(super) fn try_begin_external_drag(hwnd: HWND, right: bool) -> bool {
    // 新しいドラッグの開始。前のドラッグが残した凍結ソース（#902）を捨て、ピン留めの
    // 並べ替え（#1899）を武装する。
    let mark_capture = begin_drag_source(hwnd, !right);
    let outcome = run_external_drag(hwnd, right);
    let started = !matches!(outcome, ExternalDragOutcome::NotStarted);
    if started {
        // OLE ドラッグ（`SHDoDragDrop`）はモーダルなので、ここへ戻った時点でドロップまで
        // 済んでいる＝ドラッグの終端。**`false` のときは畳まない**——手動内部 D&D へ
        // フォールバックしてドラッグが続くため（そちらは `finish_drag`/`cancel_drag` が畳む）。
        disarm_pinned_drag(hwnd);
    }
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_parent, state| {
            settle_mark_capture(state, outcome.keeps_mark_capture(), undo);
        });
    }
    started
}

/// [`begin_drag_source`] が取ったマークの控え（#1394）の後始末。`keep` は「この控えを直前のマークと
/// して残すか」。ドラッグが何かを運んだなら残し、始まらなかった／何も運ばずに終わったなら取り消して
/// 前の世代へ戻す（#2448 / #2463）。
fn settle_mark_capture(state: &mut WindowState, keep: bool, undo: CaptureUndo) {
    if !keep {
        undo.revert(state);
    }
}

/// [`run_external_drag`] の結果。
#[derive(Clone, Copy, Debug)]
enum ExternalDragOutcome {
    /// OLE ドラッグを始められなかった（呼び出し側は手動内部 D&D へフォールバック）。
    NotStarted,
    /// OLE ドラッグを行った。`transferred` は何かを運んだか。
    Started { transferred: bool },
}

impl ExternalDragOutcome {
    /// ドラッグ開始で取ったマークの控え（#1394）を直前のマークとして残すか。始まって何かを
    /// 運んだときだけ残す（#2448 / #2463）。始まらなかった左ドラッグは続く手動内部 D&D が
    /// 控え直す。
    fn keeps_mark_capture(self) -> bool {
        matches!(self, Self::Started { transferred: true })
    }
}

/// [`try_begin_external_drag`] の本体（武装の管理を除いた部分）。
fn run_external_drag(hwnd: HWND, right: bool) -> ExternalDragOutcome {
    // 運び方（とドラッグ元として許す効果）は選択から決める（#2447。同期ルートはコピーと
    // リンクだけ）。判断は `drag_start_plan` に集め、ここは従うだけ。
    let Some(plan) = with_window_state(hwnd, |_p, state| {
        FileOperationController::drag_start_plan(state)
    }) else {
        return ExternalDragOutcome::NotStarted;
    };
    match plan {
        DragStartPlan::Manual => return ExternalDragOutcome::NotStarted,
        // ローカルソース: `CF_HDROP`（物理パス）でシェル製 IDataObject を起動（#589）。
        DragStartPlan::Local { paths, ok_effects } => {
            // 始められなかった（親フォルダーの違う項目の混在などでシェル製 `IDataObject` を
            // 作れない）ら `false` で手動の内部 D&D へ回す。黙って何も起きないよりよい。
            let Some(outcome) = crate::presentation::itemviews::drag_source::run_file_drag(
                hwnd, &paths, right, ok_effects,
            ) else {
                return ExternalDragOutcome::NotStarted;
            };
            if outcome.delete_source {
                FileOperationController::remove_moved_out_sources(&paths);
            }
            return ExternalDragOutcome::Started {
                transferred: outcome.transferred,
            };
        }
        DragStartPlan::Virtual => {}
    }

    // 非ローカルソース（クラウド／アーカイブ）: 遅延レンダリングの独自 IDataObject を起動（#597）。
    // 内部ペインへのドロップは ExternalDropTarget が自インスタンス由来と認識してクロス FS 転送へ
    // 合流する。**エントリ列の収集はここでは待たない**（#1521）。フォルダーを含む選択の再帰列挙は
    // 背景で走り、記述子が要求された時点でドロップ先のスレッドが待ち合わせる。したがってここで
    // 列挙の失敗を理由に手動内部 D&D へ落ちることはもう無い（失敗はトーストで伝える）。
    if let Some((main_hwnd, Some((fs, entries, items)))) =
        with_window_state(hwnd, |parent, state| {
            (
                parent,
                FileOperationController::drag_source_virtual_entries(state, parent),
            )
        })
    {
        // move_sources（top-level）は外部 move 完了時の元削除対象。非同期転送なら EndOperation が
        // AppMessage::VirtualMoveDelete を投函し、同期フォールバックなら**戻り値の対象**をここで
        // 投入する。戻り値は「消してよい top-level」に絞り込まれている——配下のリンクを省略した
        // 項目は運びきっていないので含まれない（#1535）。手元の `items` を復元して渡してはいけない。
        let fallback_fs = fs.clone();
        let outcome = crate::presentation::itemviews::virtual_data_object::run_virtual_file_drag(
            main_hwnd, fs, entries, items, right,
        );
        let moved_out = outcome.delete_targets;
        if !moved_out.is_empty() {
            with_window_state(hwnd, |parent, state| {
                FileOperationController::submit_virtual_move_delete(
                    state,
                    parent,
                    fallback_fs,
                    moved_out,
                );
            });
        }
        return ExternalDragOutcome::Started {
            transferred: outcome.transferred,
        };
    }

    ExternalDragOutcome::NotStarted
}

/// 右ボタンドラッグの保留中（`WM_RBUTTONDOWN` で立てた状態）に呼ばれ、閾値を超えていれば右ドラッグを
/// 開始する（#590）。`SHDoDragDrop` は右ボタン解放で確定し、ドロップ先がコピー/移動/ショートカットの
/// メニューを出す。非ローカルソースも遅延レンダリングの独自 `IDataObject`（#597）で右ドラッグする。
/// 始められなかった（運べる項目が無い・データオブジェクトを作れない）か、始めても何も運ばなかった
/// ら何もせず、マークの控え（#1394）も残さない（#2448 / #2463）。
pub(super) fn maybe_begin_right_drag(hwnd: HWND) {
    let Some((start, grabbed)) = (unsafe { state_mut(hwnd) }).and_then(|s| s.dnd.rdrag) else {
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
        state.dnd.rdrag = None;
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
pub(super) fn begin_drag(hwnd: HWND, grabbed: usize) {
    // 新しいドラッグの開始。前のドラッグが残した凍結ソース（#902）を必ず捨て、ピン留めの
    // 並べ替え（#1899）を武装する（`try_begin_external_drag` が false を返してここへ落ちた
    // 場合は二重に呼ばれるが冪等）。マークの控え（#1394）は終端（`finish_drag`/`cancel_drag`）
    // まで持ち越し、何も運ばなければ取り消す（#2463）。
    let mark_capture = begin_drag_source(hwnd, true);
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            // ビューの状態が引けずドラッグに入れない。何も運ばないので控えを取り消す。
            if let Some(undo) = mark_capture {
                with_window_state(hwnd, |_p, state| settle_mark_capture(state, false, undo));
            }
            return;
        };
        if !state.selection.has_any_checked() {
            state.selection.select_single(grabbed);
        }
        // 前のドラッグの控えは `finish_drag`/`cancel_drag` が必ず取り出す（`dragging` を下ろす
        // のはその 2 つだけ）ので、ここで残っていることはない。
        debug_assert!(state.dnd.mark_capture.is_none());
        state.dnd.mark_capture = mark_capture;
        state.dnd.dragging = true;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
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
pub(super) fn on_drag_move(hwnd: HWND, mk: usize) {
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
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.dnd.last_over_view);
    if prev != target {
        if let Some(p) = prev {
            unsafe {
                SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
            }
        }
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.dnd.last_over_view = target;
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
    FileOperationController::drop_effect_at(
        state,
        DropDestination::View { view: target, x, y },
        ctrl,
        shift,
    )
}

/// ドロップ確定。確定情報を保存してドラッグ状態を畳み、ハイライト消去・カーソル復帰の後に
/// 親へ `ILVN_DROP` を通知する。`mk` は `WM_LBUTTONUP` の wparam（修飾キービット）。
pub(super) fn finish_drag(hwnd: HWND, mk: usize) {
    let mut screen = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen);
    }
    let target = drop_view_at(screen);
    let effect = drag_effect_from_modifiers(mk);
    let prev = unsafe { state_mut(hwnd) }.and_then(|s| s.dnd.last_over_view);

    // ReleaseCapture は `WM_CAPTURECHANGED`→`cancel_drag` を誘発するため、先に状態を畳む
    // （`cancel_drag` は `dragging=false` で no-op になる）。
    let mut notify = false;
    let mut mark_capture = None;
    if let Some(state) = unsafe { state_mut(hwnd) } {
        mark_capture = state.dnd.mark_capture.take();
        if let Some(t) = target {
            let mut c = screen;
            unsafe {
                let _ = ScreenToClient(t, &mut c);
            }
            state.dnd.pending_drop = Some(PendingDrop {
                target: DropDestination::View {
                    view: t,
                    x: c.x,
                    y: c.y,
                },
                effect,
            });
            notify = true;
        }
        state.dnd.dragging = false;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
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
    // 受理（LRESULT 1）されたときだけ直前のマークの控えを残す。ドロップ先なし・黙殺されたドロップは
    // 何も運ばなかったので取り消す（#2463）。
    let accepted = notify && notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_DROP).0 != 0;
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_p, state| settle_mark_capture(state, accepted, undo));
    }
    // ドラッグの終端。`notify_parent` は `SendMessage` なので、ここへ来た時点でドロップの
    // 処理（並べ替えを含む）は済んでいる（#1899）。
    disarm_pinned_drag(hwnd);
}

/// ドラッグを中断する（キャプチャ喪失・Esc）。状態を畳み、ハイライト/カーソルを元へ戻す。
/// `dragging` でなければ何もしない（`ReleaseCapture` 由来の再入で二重実行されても安全）。
pub(super) fn cancel_drag(hwnd: HWND) {
    let prev = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.dnd.dragging {
            return;
        }
        let prev = state.dnd.last_over_view;
        state.dnd.dragging = false;
        state.dnd.last_over_view = None;
        state.dnd.drop_highlight = DropHighlight::None;
        (prev, state.dnd.mark_capture.take())
    };
    let (prev, mark_capture) = prev;
    set_drag_in_progress(false);
    set_global_drag_cursor(None);
    if let Some(p) = prev {
        unsafe {
            SendMessageW(p, ILVM_DRAG_LEAVE, None, None);
        }
    }
    set_default_cursor();
    // 何も運ばずに終わったので、直前のマークの控えを取り消す（#2463）。
    if let Some(undo) = mark_capture {
        with_window_state(hwnd, |_p, state| settle_mark_capture(state, false, undo));
    }
    // ドラッグの終端（Esc・キャプチャ喪失）。ドロップに至らなかった経路もここで武装を畳む
    // ——畳み損ねると次の外部ドラッグが並べ替えに化ける（#1899）。
    disarm_pinned_drag(hwnd);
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
pub(super) fn pack_point(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

/// 座標からこのビューのドロップ先ハイライトを決める。List はフォルダー行→`Row`、ファイル/余白→
/// `View`（現在ディレクトリ）。Tree はノード行→`Row`、ノード外→`None`。
fn compute_drop_highlight(state: &ViewState, x: i32, y: i32) -> DropHighlight {
    match state.mode {
        // List/Grid（#535）はコンテンツペイン。フォルダー→Row、ファイル/余白→View（現在ディレクトリ）。
        ViewMode::List | ViewMode::Grid => match list_folder_index_at(state, x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::View,
        },
        ViewMode::Tree => match state.layouter.hit_test(x, y) {
            Some(i) => DropHighlight::Row(i),
            None => DropHighlight::None,
        },
    }
}

/// List/Grid のクライアント座標 `(x, y)` がフォルダー項目なら表示インデックス（`..` 除外, #535）。
pub(super) fn list_folder_index_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    if !matches!(state.mode, ViewMode::List | ViewMode::Grid) {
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

/// ピン留めセクション内の並べ替え（#1899）なら、行の枠ではなく**挿入線**のハイライト。
///
/// 「掴んだのがピンか」はビューが知らない（`WindowState` の武装にしかない）ので、判断は
/// 可否・投入とまったく同じ述語（`pinned_insertion_row`）へ問い合わせる。
///
/// **`ViewState` を借りる前に呼ぶこと。** この中でツリー自身の `state_mut` を通るため、
/// 借用を持ったまま呼ぶと同じ `ViewState` への `&mut` が二重になる。
fn pinned_insertion_at(view: HWND, x: i32, y: i32) -> Option<DropHighlight> {
    with_window_state(view, |_parent, state| {
        FileOperationController::pinned_insertion_row(state, view, x, y)
    })
    .flatten()
    .map(|(row, below)| DropHighlight::Insertion { row, below })
}

/// Tree のクライアント座標 `(x, y)` のノードハンドル。
pub(super) fn tree_node_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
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
// ドラッグ中の自動スクロール・スプリングローディング（#590 / #902）
// ============================================================

/// 対象ビューが `ILVM_DRAG_OVER` を受けたときの処理。ビュー端ホバーでの自動スクロールはドロップ
/// 可否に依らず駆動し（`droppable=false` の余白でも端で止まらずスクロールできるようにする, #590）、
/// ハイライトとスプリングローディングは `droppable` のときだけ行う。タイマー API は `ViewState`
/// の借用を手放してから呼ぶ。
pub(super) fn on_drag_over_target(hwnd: HWND, x: i32, y: i32, droppable: bool) {
    // ピン留めの並べ替え（#1899）は `WindowState` を読むので `ViewState` の借用より前に求める。
    let insertion = pinned_insertion_at(hwnd, x, y);
    let (start_scroll, stop_scroll, expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let hl = if droppable {
            insertion.unwrap_or_else(|| compute_drop_highlight(state, x, y))
        } else {
            DropHighlight::None
        };
        if state.dnd.drop_highlight != hl {
            state.dnd.drop_highlight = hl;
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
        }
        state.dnd.drag_over_pt = POINT { x, y };
        state.dnd.drag_over_droppable = droppable;

        // 端ホバーの自動スクロール方向。向きが変わった瞬間だけタイマーを張り直す（滞留中は
        // 張り直さず連続発火させる）。可否に依らず評価する。
        let prev_dir = state.dnd.autoscroll_dir;
        let dir = edge_scroll_dir(state, y);
        state.dnd.autoscroll_dir = dir;
        let start_scroll = dir != 0 && dir != prev_dir;
        let stop_scroll = dir == 0 && prev_dir != 0;

        // スプリング候補（ドロップ可能なときだけ）。候補が変わったらタイマーをリセット。
        // 挿入線が出ている間はスプリング展開（#590）を止める（#1899）。並べ替えの最中に
        // ホバー先のピンが展開されると、カーソルの下で行がずれて狙った位置に落とせなくなる。
        let candidate = spring_candidate_if_armed(state, x, y, droppable && insertion.is_none());
        let changed = candidate != state.dnd.spring_target;
        state.dnd.spring_target = candidate;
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
                SetTimer(Some(hwnd), SPRING_TIMER_ID, SPRING_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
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

/// クライアント座標 `(x, y)` のスプリングローディング候補（#590 / #902）。ヒットテストとロール
/// 取得だけを担い、判定そのものは純関数 [`spring_target_for`] に委ねる。`ILVM_DRAG_OVER` と自動
/// スクロールティックの双方がこの 1 経路を通る。
fn spring_candidate_if_armed(
    state: &ViewState,
    x: i32,
    y: i32,
    droppable: bool,
) -> Option<SpringTarget> {
    let armed = droppable && !state.dnd.spring_disarmed;
    let index = state.layouter.hit_test(x, y)?;
    let roles = state.model.as_deref()?.data(index)?;
    spring_target_for(state.mode, armed, index, &roles)
}

/// 行ロールとビューモードからスプリングローディング対象を決める（#590 / #902）。
///
/// Tree は「折り畳み中で展開可能」なノード行だけを展開対象にする（展開済み・葉は `None`）。
/// List/Grid はフォルダー行を遷移対象にし、**`..` も含める**——含めないとスプリングで潜る一方に
/// なり、ドラッグを中止せずに戻る手段が無くなる（ツリーは親ノードが見えているのでこの穴が無い）。
/// アーカイブ行は `is_dir` が false なので対象外（読み取り専用で宛先として意味を持たない）。
///
/// `armed` はドロップ可能（`droppable`）かつ再武装済み（[`DndState::spring_disarmed`] が false）か。
/// ドロップできない位置で展開・遷移が起きないこと、スプリング遷移の直後に古い一覧の上で連続発火
/// しないことを、この 1 つの引数で表す。
fn spring_target_for(
    mode: ViewMode,
    armed: bool,
    index: usize,
    roles: &crate::application::item_model::ItemRoles,
) -> Option<SpringTarget> {
    if !armed {
        return None;
    }
    match mode {
        ViewMode::Tree => {
            (roles.expandable && !roles.expanded).then_some(SpringTarget::TreeExpand(index))
        }
        ViewMode::List | ViewMode::Grid => {
            roles.is_dir.then_some(SpringTarget::ListNavigate(index))
        }
    }
}

/// 自動スクロールタイマー発火。方向に応じて 1 行スクロールし、カーソル直下へハイライトと自動展開
/// 対象を追従させる。
pub(super) fn on_autoscroll_tick(hwnd: HWND) {
    let (pt, droppable) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.dnd.autoscroll_dir == 0 {
            return;
        }
        let cmd = if state.dnd.autoscroll_dir < 0 {
            SB_LINEUP.0 as u32
        } else {
            SB_LINEDOWN.0 as u32
        };
        handle_vscroll(hwnd, state, cmd);
        (state.dnd.drag_over_pt, state.dnd.drag_over_droppable)
    };
    // ピン留めの並べ替え（#1899）は `WindowState` を読むので `ViewState` の借用の外で求める。
    // スクロールで内容が動いた**後**に求めること（行が 1 つずれる）。
    let insertion = droppable
        .then(|| pinned_insertion_at(hwnd, pt.x, pt.y))
        .flatten();
    let (expand_changed, has_candidate) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // 内容が動いたので、固定のカーソル位置直下の行へハイライトと自動展開対象を更新する（ドロップ
        // 可能なときだけ。不可の余白でスクロール中にハイライト・展開が起きるのを防ぐ）。スクロール中は
        // カーソル直下の行が毎ティック変わるため、対象が変わったら自動展開タイマーを張り直して、
        // カーソルから外れた古い行を展開してしまうのを防ぐ。
        if droppable {
            state.dnd.drop_highlight =
                insertion.unwrap_or_else(|| compute_drop_highlight(state, pt.x, pt.y));
        }
        // 挿入線が出ている間はスプリング展開を止める（`on_drag_over_target` と同じ理由, #1899）。
        let candidate =
            spring_candidate_if_armed(state, pt.x, pt.y, droppable && insertion.is_none());
        let changed = candidate != state.dnd.spring_target;
        state.dnd.spring_target = candidate;
        (changed, candidate.is_some())
    };
    unsafe {
        if has_candidate {
            if expand_changed {
                SetTimer(Some(hwnd), SPRING_TIMER_ID, SPRING_DELAY_MS, None);
            }
        } else {
            let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
        }
    }
    // 自動スクロールも通常スクロールと同じ scroll activity として扱い、ロール解決の pause/resume
    // （`ILVN_SCROLL_BEGIN`/`END`）に乗せる。80ms ごとに投入/キャンセルが走るのを防ぎ、停止後に
    // `SCROLL_END_TIMER` 経由で再開させる（借用解放後）。
    on_scroll_activity(hwnd);
}

/// スプリングローディングのタイマー発火（一度きり）。
///
/// ツリー（#590）は対象がまだ折り畳みフォルダーなら展開し、子の遅延ロード要求とツリー監視の再追従を
/// 親へ通知する。List/Grid（#902）は対象がまだフォルダー行なら遷移先を保留に立て、親へ
/// `ILVN_SPRING_NAVIGATE` を送る（遷移そのものは親が駆動する）。いずれも借用を手放してから通知する。
pub(super) fn on_spring_tick(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), SPRING_TIMER_ID) };
    let fired = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let Some(target) = state.dnd.spring_target.take() else {
            return;
        };
        match target {
            SpringTarget::TreeExpand(index) => {
                let still = state
                    .model
                    .as_deref()
                    .and_then(|m| m.data(index))
                    .is_some_and(|r| r.expandable && !r.expanded);
                if !still {
                    return;
                }
                input::on_tree_toggle(hwnd, state, index, false);
                SpringTarget::TreeExpand(index)
            }
            SpringTarget::ListNavigate(index) => {
                // タイマーを張ってから一覧が入れ替わっている可能性があるので、対象がまだフォルダー行か
                // 確かめてから親へ渡す。
                let still = state
                    .model
                    .as_deref()
                    .and_then(|m| m.data(index))
                    .is_some_and(|r| r.is_dir);
                if !still {
                    return;
                }
                state.dnd.pending_spring = Some(index);
                // 遷移先の一覧が届く（`set_model`）まで再武装しない。古い一覧の上で連続発火するのを
                // 防ぐ唯一のガード。
                state.dnd.spring_disarmed = true;
                SpringTarget::ListNavigate(index)
            }
        }
    };
    match fired {
        SpringTarget::TreeExpand(_) => {
            notify_expand_if_pending(hwnd);
            notify_tree_expansion_changed_if_pending(hwnd);
        }
        SpringTarget::ListNavigate(_) => {
            notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_SPRING_NAVIGATE);
        }
    }
}

/// スプリング遷移（#902）の遷移先の表示インデックスを取り出す（取り出すとクリア）。
pub(super) fn take_pending_spring(state: &mut ViewState) -> Option<usize> {
    state.dnd.pending_spring.take()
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
// 2=Drag(移動: 矢印＋点線枠) / 3=Drag Copy(コピー: 矢印＋枠＋「＋」) /
// 4=Drag Link(リンク: 矢印＋枠＋曲がり矢印)。不可はストック IDC_NO を使う。
const OLE_CURSOR_MOVE: u16 = 2;
const OLE_CURSOR_COPY: u16 = 3;
const OLE_CURSOR_LINK: u16 = 4;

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
        // ショートカット作成（#590）とタグの付与（#1770）はどちらもコピー / 移動ではないので
        // リンクの絵（OLE 経路で OS が出すものと同じ）。合成のフォールバックはリンク用を
        // 持たないので移動と同じ枠だけのバッジへ落ちる。
        Some(DropEffectKind::Link) => load_ole_cursor(OLE_CURSOR_LINK, size)
            .or_else(|| badge_cursor(false))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::ItemRoles;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    /// 一覧に `a.txt` / `b.txt` を並べ、`a.txt` の世代を控えたうえで `b.txt` をマークした状態。
    fn state_with_previous_generation() -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let items = ["a.txt", "b.txt"].iter().map(|n| mk_item(n)).collect();
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
        mark_only(&state, "a.txt");
        let _ = MarkMemoryController::capture(&mut state);
        mark_only(&state, "b.txt");
        state
    }

    fn mark_only(state: &WindowState, name: &str) {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .set_checks_by_path(&[mk_item(name).path].into_iter().collect());
    }

    fn saved_paths(state: &WindowState) -> Vec<std::path::PathBuf> {
        state
            .ui
            .mark_memory
            .as_ref()
            .expect("控えがある")
            .paths
            .iter()
            .cloned()
            .collect()
    }

    /// 何も運ばなかったドラッグ（#2448: 始められなかった／#2463: Esc・ドロップ先なし・右メニューの
    /// キャンセル）は、ドラッグ開始で取った控えを取り消し、前の世代を残す。
    #[test]
    fn drag_that_transferred_nothing_keeps_the_previous_mark_generation() {
        let mut state = state_with_previous_generation();
        let undo = MarkMemoryController::capture(&mut state);

        settle_mark_capture(&mut state, false, undo);

        assert_eq!(saved_paths(&state), vec![mk_item("a.txt").path]);
    }

    /// 何かを運んだドラッグはマークを対象に取った操作なので、取った控えを残す（#1394）。
    #[test]
    fn drag_that_transferred_keeps_the_new_mark_generation() {
        let mut state = state_with_previous_generation();
        let undo = MarkMemoryController::capture(&mut state);

        settle_mark_capture(&mut state, true, undo);

        assert_eq!(saved_paths(&state), vec![mk_item("b.txt").path]);
    }

    /// 控えを残すのは「始まって何かを運んだ」OLE ドラッグだけ（#2463）。**落ちる条件**:
    /// 始まっただけで残す（Esc・ドロップ先なしでも上書きされる）、運んだのに取り消す。
    #[test]
    fn only_a_transferring_ole_drag_keeps_the_mark_capture() {
        assert!(ExternalDragOutcome::Started { transferred: true }.keeps_mark_capture());
        assert!(!ExternalDragOutcome::Started { transferred: false }.keeps_mark_capture());
        assert!(!ExternalDragOutcome::NotStarted.keeps_mark_capture());
    }

    /// 一覧のファイル行（`is_dir=false`）。
    fn file_row() -> ItemRoles {
        ItemRoles {
            name: "a.txt".to_string(),
            ..Default::default()
        }
    }

    /// 一覧のフォルダー行。
    fn dir_row() -> ItemRoles {
        ItemRoles {
            name: "sub".to_string(),
            is_dir: true,
            ..Default::default()
        }
    }

    /// 一覧の `..`（親ディレクトリ）行。`FileType::ParentDir` も `is_dir` は真。
    fn parent_row() -> ItemRoles {
        ItemRoles {
            name: "..".to_string(),
            is_dir: true,
            ..Default::default()
        }
    }

    /// ツリーの折り畳み中ノード（展開可能）。
    fn collapsed_node() -> ItemRoles {
        ItemRoles {
            name: "node".to_string(),
            is_dir: true,
            expandable: true,
            expanded: false,
            ..Default::default()
        }
    }

    /// ツリーの展開済みノード。
    fn expanded_node() -> ItemRoles {
        ItemRoles {
            expanded: true,
            ..collapsed_node()
        }
    }

    /// ツリーの葉ノード（展開できない）。
    fn leaf_node() -> ItemRoles {
        ItemRoles {
            expandable: false,
            ..collapsed_node()
        }
    }

    /// モード × 行種別の全組み合わせ。ツリーは折り畳みノードだけを展開し、List/Grid は
    /// フォルダー行（`..` 含む）だけを遷移対象にする。
    #[test]
    fn spring_target_for_covers_mode_and_row_kind() {
        let cases: &[(ViewMode, ItemRoles, Option<SpringTarget>, &str)] = &[
            // ツリー: 折り畳みノードのみ展開する。
            (
                ViewMode::Tree,
                collapsed_node(),
                Some(SpringTarget::TreeExpand(3)),
                "ツリーの折り畳みノード",
            ),
            (
                ViewMode::Tree,
                expanded_node(),
                None,
                "ツリーの展開済みノード",
            ),
            (ViewMode::Tree, leaf_node(), None, "ツリーの葉ノード"),
            // List: フォルダー行と `..` が遷移対象、ファイル行は対象外。
            (
                ViewMode::List,
                dir_row(),
                Some(SpringTarget::ListNavigate(3)),
                "List のフォルダー行",
            ),
            (
                ViewMode::List,
                parent_row(),
                Some(SpringTarget::ListNavigate(3)),
                "List の `..`（戻る手段なので対象に含める）",
            ),
            (ViewMode::List, file_row(), None, "List のファイル行"),
            // Grid も List と同じ規則（同じコンテンツを別幾何で見せているだけ）。
            (
                ViewMode::Grid,
                dir_row(),
                Some(SpringTarget::ListNavigate(3)),
                "Grid のフォルダー行",
            ),
            (ViewMode::Grid, file_row(), None, "Grid のファイル行"),
        ];
        for (mode, roles, expected, label) in cases {
            assert_eq!(
                spring_target_for(*mode, true, 3, roles),
                *expected,
                "{label}"
            );
        }
    }

    /// ツリーの折り畳みノードは `is_dir` でもあるが、モードで対象が排他に決まる
    /// （ツリーが遷移を、List が展開を起こすことはない）。
    #[test]
    fn spring_target_for_never_crosses_modes() {
        let node = collapsed_node();
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 0, &node),
            Some(SpringTarget::TreeExpand(0))
        );
        // 同じロールでも List なら遷移側になる。
        assert_eq!(
            spring_target_for(ViewMode::List, true, 0, &node),
            Some(SpringTarget::ListNavigate(0))
        );
        // 逆に、展開済み（＝ツリーでは対象外）でもフォルダー行なら List では遷移対象。
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 0, &expanded_node()),
            None
        );
        assert_eq!(
            spring_target_for(ViewMode::List, true, 0, &expanded_node()),
            Some(SpringTarget::ListNavigate(0))
        );
    }

    /// `armed=false`（ドロップ不可の位置、またはスプリング遷移直後で再武装前）ではどの行でも
    /// 発火しない。これが無いと、遷移が非同期なぶん**遷移前の古い一覧**の上で連続発火する。
    #[test]
    fn spring_target_for_is_silent_while_disarmed() {
        for roles in [
            collapsed_node(),
            dir_row(),
            parent_row(),
            file_row(),
            leaf_node(),
        ] {
            for mode in [ViewMode::Tree, ViewMode::List, ViewMode::Grid] {
                assert_eq!(
                    spring_target_for(mode, false, 1, &roles),
                    None,
                    "{mode:?} / {}",
                    roles.name
                );
            }
        }
    }

    /// 対象は表示インデックスをそのまま持ち回る（タイマー発火時の再確認に使う）。
    #[test]
    fn spring_target_for_carries_display_index() {
        assert_eq!(
            spring_target_for(ViewMode::List, true, 42, &dir_row()),
            Some(SpringTarget::ListNavigate(42))
        );
        assert_eq!(
            spring_target_for(ViewMode::Tree, true, 7, &collapsed_node()),
            Some(SpringTarget::TreeExpand(7))
        );
    }
}
