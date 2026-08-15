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
pub(super) fn begin(hwnd: HWND, index: usize) -> bool {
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
    let text: Vec<u16> = roles
        .name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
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
        let sel_end = basename_selection_end(&roles.name, roles.is_dir);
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
    state.inline.original = roles.name;
    state.inline.finishing = false;
    state.inline.brush = Some(unsafe { CreateSolidBrush(state.palette.bg) });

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
pub(super) fn finish(hwnd: HWND, commit: bool) {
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
    if let Some(name) = commit_name {
        state.inline.pending = Some((index, node, name));
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_RENAME_COMMIT);
    }
}

/// 編集中なら破棄する。一覧の差し替え・ソート・フィルターなど、表示 index が意味を失う操作の前に
/// 呼ぶ。確定はしない（意図しない改名を起こさない側へ倒す）。
pub(super) fn cancel(hwnd: HWND) {
    finish(hwnd, false);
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
    let col_index = state
        .metrics
        .columns
        .iter()
        .position(|c| c.column == columns::NAME)?;
    let col = state.layouter.column_rect(index, col_index)?;
    let level = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .map_or(0, |r| r.level);
    let text = renderer::name_cell_geometry(state, col.x, col.y, col.height, col.width, level).text;
    Some(RECT {
        left: text.left - pad,
        top: text.top,
        right: text.right + pad,
        bottom: text.bottom,
    })
}

/// 拡張子を除く basename の終端（UTF-16 単位）。`EM_SETSEL` の選択終端に使う。
///
/// ディレクトリは拡張子を持たない扱いで全選択。`.gitignore` のような先頭ドットのみの名前も
/// 「拡張子だけ」ではなく本体とみなして全選択する（Explorer と同じ）。
pub(super) fn basename_selection_end(name: &str, is_dir: bool) -> i32 {
    let utf16_len = |s: &str| s.encode_utf16().count() as i32;
    if is_dir {
        return utf16_len(name);
    }
    match name.rfind('.') {
        // 先頭ドット（`.gitignore`）は拡張子ではない。
        Some(0) | None => utf16_len(name),
        Some(pos) => utf16_len(&name[..pos]),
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
                post_finish(hwnd, commit);
                LRESULT(0)
            }
            // CR / ESC の文字入力は握り潰す（警告音の抑止）。
            WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B => LRESULT(0),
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
                if wparam.0 != 0 {
                    post_finish(hwnd, true);
                } else {
                    park_focus(hwnd);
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
fn post_finish(edit: HWND, commit: bool) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    unsafe {
        let _ = PostMessageW(
            Some(parent),
            ILVM_INLINE_FINISH,
            WPARAM(commit as usize),
            LPARAM(0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{ROW_HEIGHT, basename_selection_end, grid_edit_height};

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
}
