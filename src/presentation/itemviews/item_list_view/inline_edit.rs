//! ビュー内のインラインリネーム（#899 リスト/グリッド、#1050 ツリー）。
//!
//! Explorer の `F2` 相当。名前セルの矩形へ `EDIT` コントロールを重ね、拡張子を除く basename を
//! 選択した状態で編集させる。確定すると親へ [`ILVN_RENAME_COMMIT`] を送り、親が
//! [`ItemListView::take_pending_rename`](super::ItemListView::take_pending_rename) で
//! `(表示 index, 新しい名前)` を引き取って既存の改名ジョブ経路（Undo 登録込み）へ流す。
//! ツリーモードでは表示 index の代わりに**安定なノードハンドル**を返す
//! （[`ItemListView::take_pending_rename_node`](super::ItemListView::take_pending_rename_node)）。
//! ビュー側はファイルシステムを一切知らない。
//!
//! 設計上のポイント:
//! - EDIT の位置は [`renderer::name_cell_geometry`] / [`renderer::grid_label_rect`] が返す
//!   **描画と同一の矩形**から求める。描画側と計算式が分かれると 1px ずれる。
//! - 終了（確定/取消）は必ず [`ILVM_INLINE_FINISH`] の**ポスト**を経由する。`WM_KEYDOWN` や
//!   `WM_KILLFOCUS` のハンドラー内で当の EDIT を `DestroyWindow` しないための緩衝。
//! - EDIT には枠を付けない。非クライアント枠は OS 既定色でダークモードに追随しないため、
//!   枠はビュー側が [`renderer::paint`] でテーマ色の 1px として描く。

use super::*;

use windows::Win32::Graphics::Gdi::{HBRUSH, InvalidateRect};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F2, VK_TAB};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_CENTER, GetWindowTextLengthW, GetWindowTextW, PostMessageW, WM_CHAR,
    WM_NCDESTROY, WM_SETFONT,
};

/// EDIT サブクラスの識別子。
const EDIT_SUBCLASS_ID: usize = 1;
/// EDIT 子ウィンドウの子 ID。ビュー自身の `WM_NOTIFY` とは無関係で、識別用。
const EDIT_CTRL_ID: i32 = 1;
/// 名前セルの矩形から EDIT を左右へ広げる量（96 DPI 基準）。テキストの左端が枠に張り付かない
/// ようにする。上下は行高いっぱいを使うため広げない。
const EDIT_PAD_X: i32 = 2;
/// 編集中の行がスクロールでヘッダーの下へ潜り込んだときに EDIT を退避させる y 座標。
///
/// `ShowWindow(SW_HIDE)` は使えない。**フォーカスを持つウィンドウを隠すとフォーカスが外れ**、
/// フォーカス喪失＝確定の経路を誘発して編集が勝手に終わってしまう（実機で確認）。位置を動かす
/// だけならフォーカスは保たれる。
const PARKED_Y: i32 = -30000;

/// インラインリネームの進行状態（[`ViewState`] が 1 つ持つ）。
#[derive(Default)]
pub(super) struct InlineEdit {
    /// 重ねている EDIT。編集中のみ `Some`。
    hwnd: Option<HWND>,
    /// 編集対象の表示 index。
    index: usize,
    /// 編集対象のノードハンドル（ツリーモードのみ `Some`, #1050）。
    ///
    /// ツリーは差分更新（#549）や遅延ロードで表示 index が動くため、確定を表示 index で親へ
    /// 渡すと別ノードを改名しかねない。展開/折り畳みで不変なアリーナ index を確定キーにする。
    node: Option<usize>,
    /// 編集開始時の名前。無変更なら改名を投げないための基準。
    original: String,
    /// 行を表示名でなく**実名（パス末尾）で編集する一覧**か（Shell 一覧, #2414）。
    ///
    /// 無変更の `Tab` 続行（[`reveal_and_begin`]）は親を通らずビューの中で隣の行を開くので、
    /// 親が渡す上書きが届かない。この旗が立っていれば、隣の行も行のパス末尾から始める——
    /// 立てないと隣の行が表示名（拡張子が落ちる）で開き、そのまま Enter で拡張子を落とす改名になる。
    ///
    /// **一覧の性質であって、その行で実名が取れたかではない**（PR#2425 レビュー P2）。続行が
    /// パス末尾の無い行（「PC」のドライブ `C:\`）を通っても落とさない——落とすと、そこから
    /// `Shift+Tab` で戻った実体の行が表示名で始まる。
    named_by_path: bool,
    /// 編集対象がディレクトリか（#1453 の `F2` 巡回で拡張子を持たない扱いにするため）。
    is_dir: bool,
    /// `F2` 再押下での選択範囲の段（#1453）。0 = 幹 / 1 = 拡張子 / 2 = 全体。開始直後は
    /// 幹が選ばれている（[`basename_selection_end`]）ので 0 から始め、押すたびに 1 つ進める。
    cycle: u8,
    /// EDIT の背景ブラシ（`WM_CTLCOLOREDIT` で返す）。編集終了時に破棄する。
    brush: Option<HBRUSH>,
    /// 終了処理の再入防止。`DestroyWindow` が誘発する `WM_KILLFOCUS` で二重に走らせない。
    finishing: bool,
    /// アプリの非アクティブ化でフォーカスを手放したまま編集を続けている状態。
    ///
    /// 別アプリへ切り替えると EDIT は `WM_KILLFOCUS`（`wparam` = NULL）を受けるが、編集は
    /// 畳まない。戻ってきたとき Windows がフォーカスを**リストビュー側**へ戻すことがあり、
    /// そのままだとキー入力が一覧のコマンド（`A` = 属性変更 等）として食われる。この旗が
    /// 立っている間の `WM_SETFOCUS` は EDIT へ委譲する（[`refocus_if_parked`]）。
    focus_parked: bool,
    /// 確定した `(表示 index, ノードハンドル, 新しい名前)`。親が `take_pending_rename`
    /// （リスト/グリッド）または `take_pending_rename_node`（ツリー）で引き取る。
    pending: Option<(usize, Option<usize>, String)>,
    /// `Tab` / `Shift+Tab` で続けて編集したい**隣の行の表示 index**（#1453）。
    ///
    /// 改名を伴う `Tab` では、確定した改名が着地した時点で再列挙・監視差分がモデルを作り直し、
    /// その経路がことごとく [`cancel`] を呼ぶ。そのため隣の行の編集は**ここで開くのではなく**、
    /// 親へ渡して「一覧が落ち着いた最後に開く」既存の保留機構（#884）へ載せる。表示 index は
    /// 再列挙で意味を失うので、**親が確定の時点で名前と実体パスへ解決してから**積む。
    /// 改名を伴わない `Tab` はモデルが動かないので [`finish`] がその場で開く。
    advance: Option<usize>,
}

// ============================================================
// 問い合わせ
// ============================================================

/// EDIT を重ねているか（編集中か）。
pub(super) fn is_editing(state: &ViewState) -> bool {
    state.inline.hwnd.is_some()
}

/// 表示順 `index` の行を編集中か（描画側が名前テキストを省くのに使う）。
pub(super) fn is_editing_index(state: &ViewState, index: usize) -> bool {
    is_editing(state) && state.inline.index == index
}

/// EDIT の背景ブラシ（`WM_CTLCOLOREDIT` 用）。
pub(super) fn brush(state: &ViewState) -> Option<HBRUSH> {
    state.inline.brush
}

/// 編集中の `EDIT` が乗る**その行の地**（#1430）。交互行色で帯を敷いた行なら帯の色。
///
/// # ブラシと DC の背景色の両方がこれを使う
///
/// `WM_CTLCOLOREDIT` は**戻り値のブラシ**と `SetBkColor` で入れた**DC の背景色**の 2 つを返す。
/// EDIT は文字を不透明背景で描くので、行矩形のほぼ全面を塗るのは**後者**であり、ブラシの色は
/// 文字の下端にわずかに残るだけになる。片方だけ帯の色にすると「ブラシは正しいのに枠の中だけ
/// 地色に戻る」という形で静かに外れる（#1430 の実機検証で実際に踏み、EDIT 3980 画素のうち
/// 帯の色は 199 画素＝走査線 1 本ぶんしか残っていなかった）。**採る口をここ 1 つにする。**
pub(super) fn ground(state: &ViewState) -> COLORREF {
    row_ground(
        renderer::view_stripe_color(state.mode, state.alternating_fill),
        state.inline.index,
        state.palette.bg,
    )
}

/// [`ground`] の判断そのもの（Win32 非依存）。`stripe` は
/// [`renderer::view_stripe_color`] の結果で、`None` は帯を敷かないビュー。
fn row_ground(stripe: Option<COLORREF>, index: usize, bg: COLORREF) -> COLORREF {
    stripe
        .filter(|_| renderer::row_is_striped(index))
        .unwrap_or(bg)
}

/// 背景ブラシの所有権を取り出す（`WM_DESTROY` での解放用）。編集中にビューが破棄されると
/// [`finish`] を通らないため、破棄側がここで引き取って `DeleteObject` する。
pub(super) fn take_brush(state: &mut ViewState) -> Option<HBRUSH> {
    state.inline.brush.take()
}

/// 編集中の EDIT を縁取る 1px 枠の矩形（EDIT の外側 1px）。編集していなければ `None`。
pub(super) fn frame_rect(state: &ViewState) -> Option<RECT> {
    state.inline.hwnd?;
    let r = edit_rect(state, state.inline.index)?;
    Some(RECT {
        left: r.left - 1,
        top: r.top - 1,
        right: r.right + 1,
        bottom: r.bottom + 1,
    })
}

/// 確定した `(表示 index, 新しい名前)` を取り出す（取り出すとクリアする）。ツリーの確定
/// （ノードハンドル基準）はここでは返さない（[`take_pending_node`] が受け持つ）。
pub(super) fn take_pending(state: &mut ViewState) -> Option<(usize, String)> {
    match state.inline.pending.take()? {
        (index, None, name) => Some((index, name)),
        // ツリーの確定を表示 index で流すと別ノードを改名しかねない。取り違えても捨てず戻す。
        other => {
            state.inline.pending = Some(other);
            None
        }
    }
}

/// `Tab` / `Shift+Tab` で続けて編集したい隣の行の**表示 index** を取り出す（取り出すとクリア
/// する、#1453）。改名の確定と対で親が引き取り、**その場で名前と実体パスへ解決してから**
/// 保留値として積む（再列挙をまたぐと表示 index は別の行を指す）。
pub(super) fn take_pending_advance(state: &mut ViewState) -> Option<usize> {
    state.inline.advance.take()
}

/// 確定した `(ノードハンドル, 新しい名前)` を取り出す（取り出すとクリアする、#1050）。
/// ツリーモード以外の確定はここでは返さない。
pub(super) fn take_pending_node(state: &mut ViewState) -> Option<(usize, String)> {
    match state.inline.pending.take()? {
        (_, Some(node), name) => Some((node, name)),
        other => {
            state.inline.pending = Some(other);
            None
        }
    }
}

// ============================================================
// 開始 / 追従 / 終了
// ============================================================

/// 表示順 `index` の行でインライン編集を開始する。開始できたら `true`。
///
/// 範囲外・`..`（親ディレクトリ）では開始しない（呼び出し側がダイアログへフォールバックする）。
/// ツリーモードでは確定キーにするノードハンドルを控える（#1050）。**改名してよいノードかの
/// 判断はここでは行わない**（ビューは FS もセクション構成も知らない）。呼び出し側の責務。
///
/// `initial` があれば EDIT の初期テキスト・basename の選択範囲・`state.inline.original`（無変更判定）に
/// 行の表示名の代わりにそれを使う（#2414）。`..` の判定は行の表示名のまま。`named_by_path` は
/// 続行へ引き継ぐ「実名で編集する一覧か」（[`InlineEdit::named_by_path`]）。
pub(super) fn begin(hwnd: HWND, index: usize, initial: Option<&str>, named_by_path: bool) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    // 既に編集中なら「その場編集が効いている」として `true` を返す。`false`（＝開始できない）に
    // すると呼び出し側がダイアログへフォールバックし、`F2` の二度押しで編集中の EDIT の上に
    // 改名ダイアログが開いてしまう（実機で確認）。
    if state.inline.hwnd.is_some() {
        return true;
    }
    let node = if state.mode == ViewMode::Tree {
        // ツリーは確定までにノードが動き得るのでハンドルが要る。引けないなら開始しない。
        let Some(node) = state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_at_visible(index))
        else {
            return false;
        };
        Some(node)
    } else {
        None
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    // `..` はカレントの親そのものを指すため改名対象にしない（一括リネームと同じ扱い）。
    if roles.name == ".." {
        return false;
    }
    let Some(rect) = edit_rect(state, index) else {
        return false;
    };

    // 名前を編集対象にし、拡張子を除く basename を選択する。
    let edit_name = initial.map_or_else(|| roles.name.clone(), str::to_string);
    let text: Vec<u16> = edit_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut style = WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32;
    if state.mode == ViewMode::Grid {
        // グリッドのラベルは中央寄せなので、編集中も揃えたままにする。
        style |= ES_CENTER as u32;
    }
    let edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            PCWSTR(text.as_ptr()),
            WINDOW_STYLE(style),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            Some(hwnd),
            Some(HMENU(EDIT_CTRL_ID as isize as *mut _)),
            None,
            None,
        )
    };
    let Ok(edit) = edit else {
        return false;
    };

    unsafe {
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(state.font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(edit, Some(edit_subclass_proc), EDIT_SUBCLASS_ID, 0);
        // 拡張子を除く部分を選択（Explorer と同じ）。ディレクトリ・先頭ドットは全選択。
        let sel_end = basename_selection_end(&edit_name, roles.is_dir);
        SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(0)),
            Some(LPARAM(sel_end as isize)),
        );
    }

    state.inline.hwnd = Some(edit);
    state.inline.index = index;
    state.inline.node = node;
    state.inline.is_dir = roles.is_dir;
    state.inline.cycle = 0;
    state.inline.original = edit_name;
    state.inline.named_by_path = named_by_path;
    state.inline.finishing = false;
    // `EDIT` の地は**その行の地**（#1430）。`state.inline.index` は上で入れてあるので
    // `ground` がそこから引く（`WM_CTLCOLOREDIT` の `SetBkColor` も同じ口を使う）。
    state.inline.brush = Some(unsafe { CreateSolidBrush(ground(state)) });

    // ここから先は [`ViewState`] の借用を手放してから。`SetFocus` はリストビューへ
    // `WM_KILLFOCUS` を**同期で**送り、その中で `state_mut` が再取得される。
    unsafe {
        let _ = SetFocus(Some(edit));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// スクロール・リサイズで行が動いたとき EDIT を追従させる。編集していなければ何もしない。
///
/// 行が Explorer と同じくスクロールアウトしても編集は続く。ビューポート下端より下へ出た分は
/// 親のクライアント領域で自然にクリップされるが、**ヘッダーより上**へ来た行はそのままだと
/// 列ヘッダーの上に EDIT が重なって見えるため、[`PARKED_Y`] へ退避させる。
pub(super) fn reposition(hwnd: HWND) {
    // 位置の算出までで [`ViewState`] の借用を閉じる（ウィンドウ操作は借用の外で行う）。
    let Some((edit, rect, parked)) = ({
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        state.inline.hwnd.and_then(|edit| {
            let rect = edit_rect(state, state.inline.index)?;
            Some((edit, rect, rect.top < state.metrics.header_height))
        })
    }) else {
        return;
    };
    unsafe {
        let _ = MoveWindow(
            edit,
            rect.left,
            if parked { PARKED_Y } else { rect.top },
            rect.right - rect.left,
            rect.bottom - rect.top,
            true,
        );
    }
}

/// 編集を終了する。`commit` なら入力内容を確定して親へ通知し、そうでなければ破棄する。
///
/// 確定しても「空 / 前後空白を除いて元と同じ」なら通知しない（無変更＝取消と同じ）。
///
/// `advance` は `Tab` / `Shift+Tab` の続行要求（#1453）。`0` = 移らない / 正 = 次の行 /
/// 負 = 前の行。改名を投げるなら隣の行の**名前**を [`InlineEdit::advance`] へ控えて親に委ね、
/// 投げないならここでそのまま次の編集を開く。
pub(super) fn finish(hwnd: HWND, commit: bool, advance: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    if state.inline.finishing {
        return;
    }
    let Some(edit) = state.inline.hwnd else {
        return;
    };
    state.inline.finishing = true;
    let typed = if commit {
        Some(window_text(edit))
    } else {
        None
    };
    let index = state.inline.index;
    let node = state.inline.node.take();
    let original = std::mem::take(&mut state.inline.original);
    // 隣の行は**モデルが動く前**に決める。改名が着地すると再列挙で表示順が変わり、
    // 「Tab を押した時点の隣」ではなくなる。
    //
    // ツリー（#1050）では移らない——可視順にはセクション見出し・ドライブ・クラウドルート・
    // ピン留めといった**改名できない疑似ノード**が混じるが、どれがそれかの判断はビューには
    // 書けない（ビューは FS もセクション構成も知らない）。`Tab` は `Enter` と同じ確定終了。
    let next = if advance != 0 && state.mode != ViewMode::Tree {
        next_editable(state, index, advance > 0)
    } else {
        None
    };
    state.inline.hwnd = None;
    state.inline.focus_parked = false;
    let brush = state.inline.brush.take();

    unsafe {
        // フォーカスをビューへ戻すのは **EDIT がまだフォーカスを持っているときだけ**（`Enter` /
        // `Esc` 経路）。フォーカス喪失で確定した場合はユーザーが既に他のコントロール（他ペイン・
        // ツリー・アドレスバー）を選んでいるので、そこから奪い返してはいけない。
        let had_focus = GetFocus() == edit;
        if had_focus {
            let _ = SetFocus(Some(hwnd));
        }
        let _ = DestroyWindow(edit);
        if let Some(b) = brush {
            let _ = DeleteObject(b.into());
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    // 借用を手放してから親へ通知する（親は `take_pending_rename` でこのビューを読み返す）。
    let commit_name = typed.and_then(|t| {
        let trimmed = t.trim();
        (!trimmed.is_empty() && trimmed != original).then(|| trimmed.to_string())
    });
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    state.inline.finishing = false;
    state.inline.advance = None;
    let notify = commit_name.is_some();
    if let Some(name) = commit_name {
        state.inline.pending = Some((index, node, name));
    }
    let start_now = match advance_plan(notify, next) {
        AdvancePlan::None => None,
        AdvancePlan::Now(next_index) => Some(next_index),
        AdvancePlan::Deferred(next_index) => {
            state.inline.advance = Some(next_index);
            None
        }
    };

    // ここから先は [`ViewState`] の借用の外。`notify_parent` は親を同期で呼び、親はこのビューを
    // 読み返す。`reveal_and_begin` も `state_mut` を取り直す。
    if notify {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_RENAME_COMMIT);
    } else if let Some(next_index) = start_now {
        reveal_and_begin(hwnd, next_index);
    }
}

/// 続行先の行を選択し、見える位置まで送ってからその場編集を開く（#1453）。
///
/// **[`begin`] を直に呼んではいけない。** [`Layouter::row_rect`](crate::presentation::itemviews::layouter::Layouter::row_rect)
/// はビューポートの外でもスクロール量を引いただけの座標を返すため、画面の外に——見えないのに
/// フォーカスだけ持つ——EDIT ができてしまう。最下端の行から `Tab` を押すと必ずそうなる。
///
/// 遅延経路（`FileOperationController::try_begin_pending_inline_rename`）が「選択 →
/// `ensure_visible` → 開始」の 3 手を踏むのと同じ手順をここでも踏む。カーソルを動かすのは
/// 画面のためだけではない: 動かさないと `Tab` で送った後に `Esc` で抜けたとき、カーソルが
/// 編集していた行ではなく最初の行に残り、以後の `Delete` などが別の行に当たる。
fn reveal_and_begin(hwnd: HWND, index: usize) {
    let (scrolled, initial, named_by_path) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // 実名で編集する一覧なら隣の行も実名で（#2414、`named_by_path` の doc）。旗は行に
        // よらず引き継ぐ。
        let named_by_path = state.inline.named_by_path;
        let initial = continuation_initial(
            named_by_path,
            state
                .model
                .as_deref()
                .and_then(|m| m.item_at(index))
                .map(|item| item.path.as_path()),
        );
        state.selection.select_single(index);
        let offset = state.layouter.offset_to_reveal(index);
        let scrolled = offset != state.layouter.scroll_offset();
        if scrolled {
            state.layouter.set_scroll_offset(offset);
            // スクロールバーの反映と再描画。`begin` の `edit_rect` はこの後の位置で計算される。
            sync_scroll_pos(hwnd, state);
        }
        (scrolled, initial, named_by_path)
    };
    // 借用の外で、可視範囲が動いたことを親へ知らせる（#1116）。`sync_scroll_pos` が合わせるのは
    // スクロールバーと再描画だけで、通知は送らない。送らないと `Tab` を繰り返して初期の先読み
    // 範囲より先へ出たとき、新しく現れた行のアイコン／サムネイルが投入されず仮表示のまま残る。
    // 遅延経路も同じ理由で `update_roles_viewport_for_active_tab` を明示的に呼んでいる。
    if scrolled {
        notify_viewport_changed(hwnd);
    }
    begin(hwnd, index, initial.as_deref(), named_by_path);
}

/// 無変更の `Tab` 続行で隣の行（パス `row_path`）を開くときの初期テキスト（#2414）。
///
/// 直前の編集が実名で始まっていなければ `None`（行の表示名のまま）。始まっていたなら、その行の
/// パス末尾。パス末尾が取れない行も `None` へ倒す——確定時の門番（親の `commit_inline_rename`）が
/// 行を検証するので、ここで開始を止める必要は無い。
fn continuation_initial(named_by_path: bool, row_path: Option<&std::path::Path>) -> Option<String> {
    if !named_by_path {
        return None;
    }
    row_path
        .and_then(|path| path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
}

/// `Tab` の続行先をどう開くか（#1453）。どちらも表示 index だが、**その index が意味を持つ
/// 期間**が違う: `Now` はこの場で使い切る一方、`Deferred` は親が確定の時点で名前と実体パスへ
/// 解決してから預かる（再列挙をまたいだ index は別の行を指す）。
#[derive(Debug, PartialEq, Eq)]
enum AdvancePlan {
    /// 移らない（端に達した / `Tab` ではなかった / ツリー）。
    None,
    /// **今ここで**この表示 index の編集を開く。
    Now(usize),
    /// この表示 index を親へ預け、一覧が落ち着いてから開いてもらう。
    Deferred(usize),
}

/// `Tab` の続行を「今ここで開く」か「親へ預けて待つ」かに振り分ける（#1453）。
///
/// 分かれ目は**改名を投げるか**。投げるなら完了後の再列挙と監視差分がモデルを作り直し、その
/// 経路が軒並み [`cancel`] を呼ぶので、ここで開いた編集は数百 ms で消える。投げないなら
/// （名前が無変更・空白のみ）一覧は動かないので、その場で開いてよい。
fn advance_plan(renaming: bool, next: Option<usize>) -> AdvancePlan {
    match (renaming, next) {
        (_, None) => AdvancePlan::None,
        (false, Some(index)) => AdvancePlan::Now(index),
        (true, Some(index)) => AdvancePlan::Deferred(index),
    }
}

/// `Tab` / `Shift+Tab` の移動先の表示 index（#1453）。移れないときは `None`。
fn next_editable(state: &ViewState, index: usize, forward: bool) -> Option<usize> {
    let model = state.model.as_deref()?;
    // `..` は改名対象にしない（[`begin`] が弾く）。表示順の先頭にしか現れない。
    let first_is_parent = model.data(0).is_some_and(|r| r.name == "..");
    advance_index(model.count(), index, forward, first_is_parent)
}

/// 編集中なら破棄する。一覧の差し替え・ソート・フィルターなど、表示 index が意味を失う操作の前に
/// 呼ぶ。確定はしない（意図しない改名を起こさない側へ倒す）。
pub(super) fn cancel(hwnd: HWND) {
    finish(hwnd, false, 0);
}

// ============================================================
// 幾何
// ============================================================

/// グリッドの `EDIT` の高さ（#1624）。
///
/// ラベル領域はフォント 1 行ぶんで、`EDIT` も単一行なので同じ高さで足りる。ただし詳細表示の
/// 行高（`ROW_HEIGHT`）を下限に置く——既定フォントでは行高 19px < 20px なので従来と同じ見た目の
/// まま、**ユーザーが大きいフォントを指定したときだけ行高側が効く**。`ROW_HEIGHT` だけで決めると、
/// 行高がそれを超えるフォントで編集枠が 1 行ぶんに足りなくなる（ラベル枠と同じ食い違いが
/// 編集中にだけ出る）。引数の並びは `IconSize::cell_height_px` と揃える。
fn grid_edit_height(dpi: u32, label_line_height: i32) -> i32 {
    label_line_height.max(ROW_HEIGHT * dpi as i32 / 96).max(1)
}

/// EDIT を置く矩形。名前セル（List/Tree）またはラベル（Grid）の**描画と同じ**矩形から求める。
fn edit_rect(state: &ViewState, index: usize) -> Option<RECT> {
    let pad = (EDIT_PAD_X * state.dpi as i32 / 96).max(1);
    if state.mode == ViewMode::Grid {
        let cell = state.layouter.cell_rect(index)?;
        let label = renderer::grid_label_rect(state, cell);
        let height = grid_edit_height(state.dpi, state.label.line_height());
        return Some(RECT {
            left: label.left - pad,
            top: label.top,
            right: label.right + pad,
            bottom: label.top + height,
        });
    }
    let text = renderer::row_name_cell_geometry(state, index)?.text;
    Some(RECT {
        left: text.left - pad,
        top: text.top,
        right: text.right + pad,
        bottom: text.bottom,
    })
}

/// 名前の長さ（UTF-16 単位）。`EM_SETSEL` は UTF-16 の添字で数える。
fn utf16_len(s: &str) -> i32 {
    s.encode_utf16().count() as i32
}

/// 拡張子を区切るドットの位置（UTF-16 単位）。拡張子を持たない名前は `None`。
///
/// ディレクトリは拡張子を持たない扱い。`.gitignore` のような先頭ドットのみの名前も
/// 「拡張子だけ」ではなく本体とみなす（Explorer と同じ）。
fn extension_dot(name: &str, is_dir: bool) -> Option<i32> {
    if is_dir {
        return None;
    }
    match name.rfind('.') {
        // 先頭ドット（`.gitignore`）は拡張子ではない。
        Some(0) | None => None,
        Some(pos) => Some(utf16_len(&name[..pos])),
    }
}

/// 拡張子を除く basename の終端（UTF-16 単位）。`EM_SETSEL` の選択終端に使う。
/// 拡張子を持たない名前では全選択になる。
pub(super) fn basename_selection_end(name: &str, is_dir: bool) -> i32 {
    extension_dot(name, is_dir).unwrap_or_else(|| utf16_len(name))
}

/// `F2` 再押下での選択範囲の巡回（#1453）。段は 0 = 幹 / 1 = 拡張子 / 2 = 全体。
///
/// **拡張子を持たない名前（ディレクトリ・ドット無し・先頭ドットのみ）は常に全体**を返す。
/// 段を進めても選択が変わらないのが正しい——選び分ける対象が無い。
///
/// 拡張子の段は区切りのドットを**含まない**。ドットまで選ぶと打ち換えで拡張子の区切り自体が
/// 消え、`readme.txt` を `readmemd` にしてしまう。
pub(super) fn selection_cycle(name: &str, is_dir: bool, step: u8) -> (i32, i32) {
    let all = (0, utf16_len(name));
    let Some(dot) = extension_dot(name, is_dir) else {
        return all;
    };
    match step % 3 {
        0 => (0, dot),
        1 => (dot + 1, utf16_len(name)),
        _ => all,
    }
}

/// `Tab` / `Shift+Tab` の移動先の表示 index（#1453）。移れないときは `None`。
///
/// **端で折り返さない**。折り返すと、一覧の末尾で `Tab` を押し続けたときに一巡して既に
/// 打ち換えた行へ戻り、同じ行を二度編集させてしまう。端に達したら編集を終える。
///
/// `first_is_parent` が真なら表示 index 0 は `..` で、[`begin`] が編集を拒む行なので飛ばす
/// ——飛ばさないと `Shift+Tab` が「編集が始まらないまま終わる」空振りになる。
fn advance_index(
    count: usize,
    current: usize,
    forward: bool,
    first_is_parent: bool,
) -> Option<usize> {
    if forward {
        let next = current.checked_add(1)?;
        (next < count).then_some(next)
    } else {
        let next = current.checked_sub(1)?;
        (!first_is_parent || next > 0).then_some(next)
    }
}

/// ウィンドウテキストを `String` で読む。
fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let read = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..read as usize])
    }
}

// ============================================================
// EDIT のサブクラス
// ============================================================

/// 重ねた EDIT のサブクラスプロシージャ。
///
/// `Enter` 確定 / `Esc` 取消 / フォーカス喪失は確定（Explorer 準拠）。いずれも当の EDIT を
/// 自身のメッセージハンドラー内で破棄しないよう、親へ [`ILVM_INLINE_FINISH`] をポストして委ねる。
/// `Enter` / `Esc` の `WM_CHAR` は単一行 EDIT が処理できず警告音（`MessageBeep`）を鳴らすため
/// ここで捨てる。
unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref_data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN if wparam.0 as u16 == VK_RETURN.0 || wparam.0 as u16 == VK_ESCAPE.0 => {
                let commit = wparam.0 as u16 == VK_RETURN.0;
                post_finish(hwnd, commit, 0);
                LRESULT(0)
            }
            // `Tab` / `Shift+Tab`: 確定して次 / 前の行の編集へ続ける（#1453）。
            WM_KEYDOWN if wparam.0 as u16 == VK_TAB.0 => {
                let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                post_finish(hwnd, true, if shift { -1 } else { 1 });
                LRESULT(0)
            }
            // `F2` 再押下: 幹 → 拡張子 → 全体 と選択範囲を巡回する（#1453）。編集中の `F2` は
            // [`KeyEventFilter`] が横取りを打ち切るのでここまで素通しで届く。
            WM_KEYDOWN if wparam.0 as u16 == VK_F2.0 => {
                cycle_selection(hwnd);
                LRESULT(0)
            }
            // CR / ESC / Tab の文字入力は握り潰す（警告音の抑止）。単一行 EDIT はどれも
            // 処理できず `MessageBeep` を鳴らす。
            WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B || wparam.0 == 0x09 => LRESULT(0),
            // ホイールは**フォーカスのある窓**へ届くため、編集中はすべてこの EDIT が受け取る。
            // 単一行 EDIT は縦スクロールを持たず何も起きないので、一覧へ回して従来どおり
            // スクロールさせる（一覧側の処理が `reposition` で EDIT を行に追従させる）。
            WM_MOUSEWHEEL => match GetParent(hwnd) {
                Ok(parent) => SendMessageW(parent, msg, Some(wparam), Some(lparam)),
                Err(_) => LRESULT(0),
            },
            WM_KILLFOCUS => {
                // `wparam` はフォーカスを受け取る窓。**別アプリへ切り替わった（Alt+Tab 等）ときは
                // NULL** で、これで確定してしまうと「ちょっと他のウィンドウを見て戻る」だけで
                // 改名が走る。アプリ内の他コントロールへ移ったときだけ確定する（Explorer も
                // 非アクティブ化では編集を閉じない）。
                //
                // ただし**畳んでいる最中の EDIT に届いた分は捨てる**（[`is_active_edit`]）。
                match focus_loss(is_active_edit(hwnd), wparam.0 != 0) {
                    FocusLoss::Commit => post_finish(hwnd, true, 0),
                    FocusLoss::Park => park_focus(hwnd),
                    FocusLoss::Ignore => {}
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(edit_subclass_proc), EDIT_SUBCLASS_ID);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// `WM_KILLFOCUS` を受けた EDIT が取るべき道（#899 / #1453）。
#[derive(Debug, PartialEq, Eq)]
enum FocusLoss {
    /// 何もしない。既に畳み始めた EDIT に届いた分。
    Ignore,
    /// 確定して終わる。アプリ内の他コントロール（他ペイン・ツリー・アドレスバー）へ移った。
    Commit,
    /// フォーカスだけ手放して編集は続ける。アプリの非アクティブ化（`wparam` = NULL）。
    Park,
}

/// `WM_KILLFOCUS` の振り分け（#899 / #1453）。
///
/// `active` は「その EDIT がまだビューの編集中の EDIT か」。**畳んでいる最中の EDIT を弾くのが
/// 要**で、これが無いと `Tab` の続行が壊れる: [`finish`] は `SetFocus` でフォーカスをビューへ
/// 戻すが、旧 EDIT はまだ破棄されておらずサブクラスも生きているので `WM_KILLFOCUS`
/// （`wparam` = ビュー ≠ NULL）を受け、**確定要求をもう 1 通キューへ積む**。`finish` はその直後に
/// 次の行の編集を開くため、滞留した 1 通が**開いたばかりの新しい EDIT を閉じてしまう**
/// （実機で確認: 開いた約 7ms 後に消えた。`state.inline.hwnd` が新ハンドルへ入れ替わっているので
/// `finishing` の再入ガードも効かない）。改名を伴う `Tab` が無事だったのは、開くのが 112ms 後の
/// 遅延経路で、その頃には滞留分が処理し終わっていたため。
fn focus_loss(active: bool, to_window: bool) -> FocusLoss {
    match (active, to_window) {
        (false, _) => FocusLoss::Ignore,
        (true, true) => FocusLoss::Commit,
        (true, false) => FocusLoss::Park,
    }
}

/// この EDIT がまだビューの「編集中の EDIT」か。[`finish`] は畳み始めに
/// `state.inline.hwnd` を落とすので、そこから外れていれば後始末の最中に届いた通知だと分かる。
fn is_active_edit(edit: HWND) -> bool {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return false;
    };
    unsafe { state_mut(parent) }.is_some_and(|s| s.inline.hwnd == Some(edit))
}

/// アプリの非アクティブ化でフォーカスを手放したことを親ビューへ記録する。
///
/// 戻ってきたときにフォーカスを EDIT へ引き戻すための目印（[`refocus_if_parked`]）。
fn park_focus(edit: HWND) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    if let Some(state) = unsafe { state_mut(parent) }
        && state.inline.hwnd == Some(edit)
    {
        state.inline.focus_parked = true;
    }
}

/// リストビューがフォーカスを得たとき、それが「アプリ復帰でフォーカスが一覧へ戻された」ものなら
/// EDIT へ委譲する。委譲したら `true`（呼び出し側は以降のフォーカス処理を行わない）。
///
/// EDIT は破棄していないため、フォーカスを戻すだけで**キャレット位置と選択範囲はそのまま**
/// 復元される。ユーザーが一覧をクリックした場合はこの旗が立たない（EDIT の `WM_KILLFOCUS` の
/// `wparam` に移動先が入るため確定側へ進む）ので、クリックでの確定を妨げない。
pub(super) fn refocus_if_parked(hwnd: HWND) -> bool {
    let edit = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        if !state.inline.focus_parked {
            return false;
        }
        state.inline.focus_parked = false;
        state.inline.hwnd
    };
    match edit {
        Some(edit) => {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
            true
        }
        None => false,
    }
}

/// 親ビューへ終了要求をポストする。実際の破棄はビューの `ILVM_INLINE_FINISH` 処理で行う。
/// `advance` は `Tab` の続行要求（`0` = 移らない / 正 = 次の行 / 負 = 前の行、#1453）。
fn post_finish(edit: HWND, commit: bool, advance: i32) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    unsafe {
        let _ = PostMessageW(
            Some(parent),
            ILVM_INLINE_FINISH,
            WPARAM(commit as usize),
            LPARAM(advance as isize),
        );
    }
}

/// `F2` 再押下で選択範囲を 1 段進める（#1453）。
///
/// 範囲は**現在の EDIT のテキスト**から計算する。開始時の名前で計算すると、既に打ち換えた後の
/// `F2` が別の場所を選ぶ。ディレクトリかどうかだけは打鍵で変わらないので開始時の値を使う。
fn cycle_selection(edit: HWND) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    let Some(state) = (unsafe { state_mut(parent) }) else {
        return;
    };
    if state.inline.hwnd != Some(edit) {
        return;
    }
    state.inline.cycle = (state.inline.cycle + 1) % 3;
    let (start, end) = selection_cycle(&window_text(edit), state.inline.is_dir, state.inline.cycle);
    unsafe {
        SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(start as usize)),
            Some(LPARAM(end as isize)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AdvancePlan, COLORREF, FocusLoss, ROW_HEIGHT, advance_index, advance_plan,
        basename_selection_end, continuation_initial, focus_loss, grid_edit_height, row_ground,
        selection_cycle,
    };

    /// 無変更の `Tab` 続行（ビューの中で隣の行を開く経路）は、直前の編集が実名で始まっていれば
    /// 隣の行もパス末尾から始める（#2414）。旗を見ない実装だと Shell 一覧の隣の行が表示名
    /// （拡張子が落ちる）で開き、見ない側へ倒すと通常の一覧の行まで上書きされる。
    #[test]
    fn a_tab_continuation_keeps_naming_rows_by_their_path() {
        let row = std::path::Path::new(r"C:\Users\u\Desktop\report.txt");
        assert_eq!(
            continuation_initial(true, Some(row)).as_deref(),
            Some("report.txt")
        );
        assert_eq!(continuation_initial(false, Some(row)), None);
        assert_eq!(continuation_initial(true, None), None);
        // 根の行（`C:\`）はパス末尾が無いので表示名で開くしかないが、旗は `reveal_and_begin` が
        // 行によらず引き継ぐ（PR#2425 レビュー P2）。その次の行はまた実名で始まる。
        let root = std::path::Path::new(r"C:\");
        assert_eq!(continuation_initial(true, Some(root)), None);
    }

    /// #1430: 編集枠の地は**その行の地**。帯の行なら帯の色、それ以外はビューの地。
    ///
    /// この値は `WM_CTLCOLOREDIT` が返すブラシと、そこで `SetBkColor` へ入れる DC の背景色の
    /// **両方**が使う。実機では後者が行矩形のほぼ全面を塗るので、片方だけ地色に戻すと
    /// 「帯の行で編集枠の中だけ白く抜ける」という形で外れる（実測で確認済み）。採る口を
    /// 1 つにしてある以上、ここが正しければ両方が正しい。
    #[test]
    fn the_edit_box_sits_on_the_ground_of_its_own_row() {
        const BG: COLORREF = COLORREF(0x00F9_F9F9);
        const STRIPE: COLORREF = COLORREF(0x00F0_F0F0);

        // 帯を敷くビュー: 奇数行は帯、偶数行は地。
        assert_eq!(row_ground(Some(STRIPE), 1, BG), STRIPE);
        assert_eq!(row_ground(Some(STRIPE), 3, BG), STRIPE);
        assert_eq!(row_ground(Some(STRIPE), 0, BG), BG);
        assert_eq!(row_ground(Some(STRIPE), 2, BG), BG);

        // 帯を敷かないビュー（設定オフ・グリッド・ツリー）はどの行も地。
        for index in 0..4 {
            assert_eq!(row_ground(None, index, BG), BG, "index={index}");
        }
    }

    /// グリッドの `EDIT` 高がラベルの行高に追随する（#1624）。
    ///
    /// 既定フォントでは詳細表示の行高（`ROW_HEIGHT`）側が効いて従来と同じ見た目のまま、
    /// **ユーザーが大きいフォントを指定したときだけ行高が効く**。行高の項を落とす変異は
    /// 「大きいフォント」の行で落ちる（既定フォントだけ見ていると気付けない）。
    #[test]
    fn the_grid_edit_box_follows_the_label_line_height() {
        // (DPI, ラベル行高, 期待, 説明)
        let cases: &[(u32, i32, i32, &str)] = &[
            (
                96,
                19,
                ROW_HEIGHT,
                "既定フォント（行高 19 < 20）は従来どおり行高 20",
            ),
            (96, 33, 33, "大きいフォントでは行高が効く"),
            (
                144,
                28,
                30,
                "144 DPI の既定フォント（28 < 30）はスケール後の行高",
            ),
            (144, 40, 40, "144 DPI でも大きいフォントは行高が効く"),
            (96, 0, ROW_HEIGHT, "行高が測れなかった場合も潰れない"),
        ];
        for (dpi, line_height, expected, why) in cases {
            assert_eq!(
                grid_edit_height(*dpi, *line_height),
                *expected,
                "dpi={dpi} 行高={line_height}: {why}"
            );
        }
    }

    /// 拡張子を除く basename の選択範囲（#899）。Explorer と同じく、拡張子の無い名前・
    /// ディレクトリ・先頭ドットのみの名前は全選択になる。
    #[test]
    fn basename_selection_excludes_extension() {
        // (名前, ディレクトリか, 期待する選択終端, 説明)
        let cases: &[(&str, bool, i32, &str)] = &[
            ("readme.txt", false, 6, "拡張子の直前まで"),
            ("archive.tar.gz", false, 11, "最後のドットまでが basename"),
            ("Makefile", false, 8, "拡張子が無ければ全選択"),
            (".gitignore", false, 10, "先頭ドットは拡張子ではない"),
            ("src", true, 3, "ディレクトリは全選択"),
            (
                "node_modules.bak",
                true,
                16,
                "ドットがあってもディレクトリは全選択",
            ),
            ("", false, 0, "空名は空選択"),
            ("日本語の名前.txt", false, 6, "UTF-16 単位で数える"),
        ];
        for (name, is_dir, expected, why) in cases {
            assert_eq!(
                basename_selection_end(name, *is_dir),
                *expected,
                "{name:?} (dir={is_dir}): {why}"
            );
        }
    }

    /// `F2` 再押下の選択巡回（#1453）。幹 → 拡張子 → 全体 → 幹 と一周し、**拡張子を持たない
    /// 名前はどの段でも全体**（選び分ける対象が無い）。
    ///
    /// 拡張子の段が区切りのドットを含まないことも測る。含めてしまうと打ち換えで区切り自体が
    /// 消え、`readme.txt` が `readmemd` になる。
    #[test]
    fn f2_cycles_the_selection_between_stem_extension_and_whole_name() {
        /// (名前, ディレクトリか, 段, 期待する選択, 説明)
        type Case = (&'static str, bool, u8, (i32, i32), &'static str);
        let cases: &[Case] = &[
            ("readme.txt", false, 0, (0, 6), "0 段目は幹（開始時と同じ）"),
            (
                "readme.txt",
                false,
                1,
                (7, 10),
                "1 段目は拡張子。ドットは含めない",
            ),
            ("readme.txt", false, 2, (0, 10), "2 段目は全体"),
            ("readme.txt", false, 3, (0, 6), "3 段目で幹へ戻る"),
            (
                "archive.tar.gz",
                false,
                1,
                (12, 14),
                "拡張子は最後のドットから後ろだけ",
            ),
            ("Makefile", false, 1, (0, 8), "拡張子が無ければ常に全体"),
            ("Makefile", false, 2, (0, 8), "段を進めても全体のまま"),
            (
                ".gitignore",
                false,
                1,
                (0, 10),
                "先頭ドットは拡張子ではないので全体",
            ),
            ("src", true, 1, (0, 3), "ディレクトリは全体"),
            (
                "node_modules.bak",
                true,
                1,
                (0, 16),
                "ドットがあってもディレクトリは全体",
            ),
            (
                "日本語の名前.txt",
                false,
                1,
                (7, 10),
                "UTF-16 単位で数える（EM_SETSEL の添字）",
            ),
        ];
        for (name, is_dir, step, expected, why) in cases {
            assert_eq!(
                selection_cycle(name, *is_dir, *step),
                *expected,
                "{name:?} (dir={is_dir}) 段={step}: {why}"
            );
        }
    }

    /// `Tab` / `Shift+Tab` の移動先（#1453）。**端で折り返さず**、`..` は飛ばす。
    ///
    /// 折り返すと一覧の末尾で押し続けたとき一巡して既に打ち換えた行へ戻る。`..` は
    /// [`super::begin`] が編集を拒む行なので、そこへ移すと「編集が始まらないまま終わる」空振りに
    /// なる。
    #[test]
    fn tab_moves_to_the_neighbouring_row_without_wrapping() {
        /// (行数, 現在行, 前進か, 先頭が `..` か, 期待, 説明)
        type Case = (usize, usize, bool, bool, Option<usize>, &'static str);
        let cases: &[Case] = &[
            (3, 0, true, false, Some(1), "Tab は次の行へ"),
            (
                3,
                2,
                true,
                false,
                None,
                "末尾から先へは進まない（折り返さない）",
            ),
            (3, 2, false, false, Some(1), "Shift+Tab は前の行へ"),
            (3, 0, false, false, None, "先頭より前へは戻らない"),
            (
                3,
                1,
                false,
                true,
                None,
                "先頭が `..` なら Shift+Tab は行き止まり（`..` は改名できない）",
            ),
            (
                3,
                2,
                false,
                true,
                Some(1),
                "`..` でない行へ戻るのは妨げない",
            ),
            (1, 0, true, false, None, "1 行しかなければ移らない"),
            (0, 0, true, false, None, "空の一覧では移らない"),
        ];
        for (count, current, forward, first_is_parent, expected, why) in cases {
            assert_eq!(
                advance_index(*count, *current, *forward, *first_is_parent),
                *expected,
                "count={count} current={current} forward={forward} parent={first_is_parent}: {why}"
            );
        }
    }

    /// 続行先を「今開く」か「親へ預ける」かの振り分け（#1453）。
    ///
    /// **改名を投げるかどうか**だけで決まる。投げるなら完了後の再列挙がモデルを作り直して
    /// インライン編集を畳むので、ここで開いた編集は残らない。2 つのアームを入れ替える変異は
    /// 両方の行で落ちる。
    #[test]
    fn tab_defers_the_next_edit_only_when_a_rename_is_submitted() {
        assert_eq!(
            advance_plan(false, Some(4)),
            AdvancePlan::Now(4),
            "改名を投げないなら一覧は動かないので、その場で次の行を開く"
        );
        assert_eq!(
            advance_plan(true, Some(4)),
            AdvancePlan::Deferred(4),
            "改名を投げるなら親へ預けて一覧が落ち着くのを待つ（親が名前とパスへ解決する）"
        );
        assert_eq!(
            advance_plan(true, None),
            AdvancePlan::None,
            "移動先が無ければ（端・ツリー）続行しない"
        );
        assert_eq!(advance_plan(false, None), AdvancePlan::None);
    }

    /// 畳んでいる最中の EDIT に届いた `WM_KILLFOCUS` は捨てる（#1453）。
    ///
    /// これが無いと `Tab` の続行が壊れる: `finish` の `SetFocus`（ビューへ戻す）で旧 EDIT が
    /// 確定要求をもう 1 通積み、その滞留分が**直後に開いた次の EDIT**を閉じる。実機では開いた
    /// 約 7ms 後に消えていた。`active` を見ない変異（＝常に `to_window` だけで決める）は
    /// 1 行目で落ちる。
    #[test]
    fn a_kill_focus_on_an_already_finishing_edit_is_ignored() {
        // (まだ編集中の EDIT か, フォーカスの移動先があるか, 期待, 説明)
        let cases: &[(bool, bool, FocusLoss, &str)] = &[
            (
                false,
                true,
                FocusLoss::Ignore,
                "畳み始めた EDIT の分は捨てる（次の編集を閉じさせない）",
            ),
            (false, false, FocusLoss::Ignore, "非アクティブ化でも同じ"),
            (
                true,
                true,
                FocusLoss::Commit,
                "アプリ内の他コントロールへ移ったら確定",
            ),
            (
                true,
                false,
                FocusLoss::Park,
                "別アプリへ切り替わっただけなら編集を続ける",
            ),
        ];
        for (active, to_window, expected, why) in cases {
            assert_eq!(
                focus_loss(*active, *to_window),
                *expected,
                "active={active} to_window={to_window}: {why}"
            );
        }
    }
}
