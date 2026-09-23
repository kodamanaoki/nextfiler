//! オーナードロー一覧ビューの MSAA（`IAccessible`）プロバイダー（#802）。
//!
//! [`ItemListView`] はファイル一覧（List / Grid）とフォルダーツリー（Tree）の両方を担う独自
//! ウィンドウクラスで、行は自前描画・子ウィンドウを一切持たない。そのため既定の
//! `DefWindowProcW` が返すクライアントオブジェクトは「名前も子も無い矩形」でしかなく、
//! スクリーンリーダーからは中身が存在しないのと同じだった。ここで `WM_GETOBJECT` に応答して
//! 行を要素として公開する。
//!
//! # UIA ネイティブプロバイダーとの関係
//!
//! UIA は要素 1 つにつきプロバイダーオブジェクト（`IRawElementProviderFragment`）が要るが、
//! `IAccessible` の子は **整数 ID（child id）だけ**で表せる。本ビューは数万件を全件
//! materialize せずに描く仮想ビューなので、行ごとに COM オブジェクトを作らずに済む MSAA を
//! #802 では先に実装した。
//!
//! ただしブリッジ越しでは選択集合・展開折りたたみ・列といったパターンの情報が落ちるため、
//! #1223 で UIA ネイティブプロバイダー（[`uia`](super::uia)）を足した。両者は**併存**していて、
//! `WM_GETOBJECT` の `OBJID_CLIENT` がここ、`UiaRootObjectId` があちら。MSAA クライアント
//! （`tools/dump_accessibility_tree.ps1` を含む）の見え方はこのモジュールが決める。
//!
//! # child id の規約
//!
//! `CHILDID_SELF`（0）はビュー自身（コンテナ）。行は **表示順インデックス + 1** を child id に
//! する（MSAA の子 ID は 1 始まりで、0 は自身の予約値）。変換は [`target_of`] /
//! [`child_id_of`] が単一の定義元で、両方向の写像を突き合わせる形でテストしている。
//!
//! # 寿命と再入
//!
//! 公開する COM オブジェクトは **HWND だけ**を持ち、呼ばれるたびに `GWLP_USERDATA` から
//! [`ViewState`] を読み直す。`WM_DESTROY` が `ViewState` を解放して `GWLP_USERDATA` を 0 に
//! するため、ビュー破棄後に生き残ったオブジェクトへの呼び出しは「状態なし」として
//! `E_FAIL` を返せばよく、ビューの寿命を COM 参照カウントに縛られない。
//!
//! # イベント通知
//!
//! フォーカス行・選択集合・チェック（#2237）・**並び**の変化は [`pending_events`] が
//! **毎メッセージ後に導出して前回と比べる**方式で採る（`ILVN_COMMAND_TARGET_CHANGED` と同型）。変化させた側が通知を
//! 覚える方式だと経路が増えるたびに漏れるが、この方式なら送出側に状態を持たせずに済む。
//! 差分（[`PendingEvents`]）は MSAA（[`notify_changes`]）と UIA
//! （[`uia::notify_changes`](super::uia::notify_changes)）の両方へ配る——「何が変わったか」の
//! 記述であって、送出手段には依らない。
//! 並びは件数ではなく `SelectionManager::structure_epoch` で見る（件数が同じでも並べ替えや
//! 同件数のフォルダーへの移動で child id の指す先は変わる）。
//! ビューの外から状態を変える経路（`set_model` 等）も再描画のため `invalidate()` を通るので、
//! 続く `WM_PAINT` でこのフックに乗る。

use super::*;
use crate::presentation::itemviews::controller::{
    AccessibleSelect, accessible_select_keeps_single,
};
use std::cell::RefCell;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, POINT, RECT, S_FALSE};
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, ITypeInfo,
};
use windows::Win32::System::Ole::{IEnumVARIANT, IEnumVARIANT_Impl};
use windows::Win32::System::Variant::{VARIANT, VT_EMPTY, VT_I4};
use windows::Win32::UI::Accessibility::{
    IAccessible, IAccessible_Impl, LresultFromObject, NAVDIR_DOWN, NAVDIR_FIRSTCHILD,
    NAVDIR_LASTCHILD, NAVDIR_LEFT, NAVDIR_NEXT, NAVDIR_PREVIOUS, NAVDIR_RIGHT, NAVDIR_UP,
    NotifyWinEvent, ROLE_SYSTEM_GROUPING, ROLE_SYSTEM_LIST, ROLE_SYSTEM_LISTITEM,
    ROLE_SYSTEM_OUTLINE, ROLE_SYSTEM_OUTLINEITEM, SELFLAG_ADDSELECTION, SELFLAG_EXTENDSELECTION,
    SELFLAG_REMOVESELECTION, SELFLAG_TAKEFOCUS, SELFLAG_TAKESELECTION,
};
// `STATE_SYSTEM_FOCUSABLE` / `_INVISIBLE` / `_OFFSCREEN` だけは windows-rs のメタデータ上
// `COMBOBOXINFO_BUTTON_STATE` 型として `UI::Controls` に置かれている（値は winuser.h の
// STATE_SYSTEM_* と同一で、コンボボックス専用ではない）。素の u32 として使うため `.0` を取る。
use windows::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_FOCUS, EVENT_OBJECT_REORDER, EVENT_OBJECT_SELECTION,
    EVENT_OBJECT_SELECTIONWITHIN, EVENT_OBJECT_STATECHANGE, IsWindowVisible, OBJID_CLIENT,
    STATE_SYSTEM_CHECKED, STATE_SYSTEM_COLLAPSED, STATE_SYSTEM_EXPANDED,
    STATE_SYSTEM_EXTSELECTABLE, STATE_SYSTEM_FOCUSED, STATE_SYSTEM_MULTISELECTABLE,
    STATE_SYSTEM_READONLY, STATE_SYSTEM_SELECTABLE, STATE_SYSTEM_SELECTED,
};
use windows::core::{BSTR, GUID, HRESULT, Interface, PCWSTR, implement};

// ============================================================
// 純粋ロジック（HWND を要らない部分。単体テストの対象）
// ============================================================

/// `IAccessible` のメソッドが受け取る `varChild` の指す先。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// ビュー自身（`CHILDID_SELF`）。
    Container,
    /// 表示順 `index` の行。
    Item(usize),
    /// グループ見出し（#1292）。値は [`GroupLayout`] のグループ位置。
    Header(usize),
}

/// child id を [`Target`] へ写す。負値は不正（`None`）。
///
/// `groups` はビューの現在のグループ行構成（グループ化していなければ `None`）。
pub(super) fn target_of(child_id: i32, groups: Option<&GroupLayout>) -> Option<Target> {
    let row = match child_id {
        0 => return Some(Target::Container),
        n if n > 0 => (n - 1) as usize,
        _ => return None,
    };
    match groups {
        // グループ化していなければ行番号＝表示順インデックス（#802 以来の対応）。
        None => Some(Target::Item(row)),
        Some(groups) => match groups.row_kind(row)? {
            RowKind::Item(index) => Some(Target::Item(index)),
            RowKind::Header(g) => Some(Target::Header(g)),
        },
    }
}

/// [`Target`] を child id へ写す（[`target_of`] の逆）。グループ化していないビューの見出しは
/// 存在しないので `None`。
pub(super) fn child_id_of(target: Target, groups: Option<&GroupLayout>) -> Option<i32> {
    let row = match (target, groups) {
        (Target::Container, _) => return Some(CHILDID_SELF as i32),
        (Target::Item(index), None) => index,
        (Target::Item(index), Some(groups)) => groups.row_of_index(index),
        (Target::Header(_), None) => return None,
        (Target::Header(g), Some(groups)) => groups.header_row(g)?,
    };
    Some(row as i32 + 1)
}

/// 表示順インデックスの child id。[`child_id_of`] の行版で、行は必ず child id を持つ。
fn item_child_id(index: usize, groups: Option<&GroupLayout>) -> i32 {
    child_id_of(Target::Item(index), groups).unwrap_or_else(|| index as i32 + 1)
}

/// コンテナ自身のロール。ツリーは outline、一覧（List / Grid）は list。
pub(super) fn container_role(mode: ViewMode) -> u32 {
    match mode {
        ViewMode::Tree => ROLE_SYSTEM_OUTLINE,
        ViewMode::List | ViewMode::Grid => ROLE_SYSTEM_LIST,
    }
}

/// 行のロール。コンテナのロールと対で決まる。
pub(super) fn item_role(mode: ViewMode) -> u32 {
    match mode {
        ViewMode::Tree => ROLE_SYSTEM_OUTLINEITEM,
        ViewMode::List | ViewMode::Grid => ROLE_SYSTEM_LISTITEM,
    }
}

/// グループ見出しのロール（#1292）。表示モードには依らない（詳細表示・グリッド #1291 で同じ）。
///
/// MSAA の単純要素（child id で表す子）は**自分の子を持てない**ため、見出しは配下の行を含む
/// コンテナにはできず、行と並ぶ兄弟として出す。`ROLE_SYSTEM_GROUPING` は「名前と展開状態を持つ
/// 区切り」を表すロールで、Explorer のリストビューのグループもこれを名乗る。
pub(super) fn header_role() -> u32 {
    ROLE_SYSTEM_GROUPING
}

/// コンテナ自身の状態ビット。
///
/// 一覧は複数選択できる（`MULTISELECTABLE` / `EXTSELECTABLE`）が、ツリーは選択が常に 1 つなので
/// 立てない（この契約に反する `accSelect` は [`accessible_select_keeps_single`] で断る, #2238）。
/// ビュー自身がキーボードフォーカスを持っているときだけ `FOCUSED` を立てる。
pub(super) fn container_state(mode: ViewMode, view_focused: bool, visible: bool) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0;
    if view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    }
    if mode != ViewMode::Tree {
        state |= STATE_SYSTEM_MULTISELECTABLE | STATE_SYSTEM_EXTSELECTABLE;
    }
    state
}

/// 行の状態ビットを組み立てる材料。ビューの各所から集めた値をここへ集約してから
/// [`item_state`] へ渡す（純粋関数にしてテスト可能にするため）。
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct ItemStateInput {
    /// ハイライト選択されているか。
    pub selected: bool,
    /// フォーカス行（現在行）か。
    pub focused: bool,
    /// ビュー自身がキーボードフォーカスを持っているか。
    pub view_focused: bool,
    /// 現在のスクロール位置で画面に出ているか。
    pub on_screen: bool,
    /// ビュー自身が可視か（隠しペインの行は丸ごと不可視）。
    pub view_visible: bool,
    /// 子を持ち得るノードか（ツリーのみ意味を持つ）。
    pub expandable: bool,
    /// 展開されているか（`expandable` のときのみ意味を持つ）。
    pub expanded: bool,
    /// チェックボックスがオンか（ファイル操作の対象集合、#480）。
    pub checked: bool,
}

/// 行の状態ビット。
///
/// `FOCUSED` は「ビュー自身がフォーカスを持ち、かつその行がフォーカス行」のときだけ立てる。
/// ビューが非アクティブなのに行が `FOCUSED` を主張すると、支援技術が実際のキーボードフォーカス
/// 位置を見失う。
pub(super) fn item_state(input: ItemStateInput) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0 | STATE_SYSTEM_SELECTABLE;
    if input.selected {
        state |= STATE_SYSTEM_SELECTED;
    }
    if input.focused && input.view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if input.checked {
        state |= STATE_SYSTEM_CHECKED;
    }
    if input.expandable {
        state |= if input.expanded {
            STATE_SYSTEM_EXPANDED
        } else {
            STATE_SYSTEM_COLLAPSED
        };
    }
    if !input.view_visible {
        // ビューごと隠れている（非表示ペイン・折り畳んだツリー領域）。
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        // ビューは見えているがスクロールで画面外。`INVISIBLE` とは意味が違い、
        // 「スクロールすれば見える」を表す。
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// グループ見出しの状態ビットを組み立てる材料（#1292）。[`ItemStateInput`] の見出し版。
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct HeaderStateInput {
    /// この見出しがキーボードフォーカスを持っているか（`ViewState::focus_group`）。
    pub focused: bool,
    /// ビュー自身がキーボードフォーカスを持っているか。
    pub view_focused: bool,
    /// 折りたたみ中か。
    pub collapsed: bool,
    /// 現在のスクロール位置で画面に出ているか。
    pub on_screen: bool,
    /// ビュー自身が可視か。
    pub view_visible: bool,
}

/// グループ見出しの状態ビット。
///
/// **`SELECTABLE` は立てない。** 見出しは選択集合に入らない（`accSelection` にも現れない）ので、
/// 立てると支援技術が「選べる」と誤解する。`FOCUSABLE` は立てる——← で実際に到達できる。
pub(super) fn header_state(input: HeaderStateInput) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0;
    if input.focused && input.view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    state |= if input.collapsed {
        STATE_SYSTEM_COLLAPSED
    } else {
        STATE_SYSTEM_EXPANDED
    };
    if !input.view_visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// 補足情報（種類・サイズ・更新日時）を読み上げ用の 1 行へ連結する。
///
/// 空の要素は落とす。`..`（親ディレクトリ）は種類も更新日時も空なので、結果も空になる。
/// 区切りの句読点は言語ごとに違うため、`separator` は i18n カタログから渡す。
pub(super) fn join_details(parts: &[&str], separator: &str) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// `accSelect` の `flagsSelect` を解釈した結果。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct SelectRequest {
    /// キーボードフォーカスをこの行へ移すか（`SELFLAG_TAKEFOCUS`）。
    pub take_focus: bool,
    /// 選択集合の変更。`None` は「フォーカスだけ動かす」。
    pub change: Option<AccessibleSelect>,
}

/// `accSelect` のフラグを [`SelectRequest`] へ解釈する。不正な組み合わせは `None`。
///
/// MSAA の規約では選択フラグは排他で、`SELFLAG_TAKEFOCUS` だけが他と併用できる。例外は
/// `SELFLAG_EXTENDSELECTION` で、`ADDSELECTION` / `REMOVESELECTION` と組み合わせると
/// 「範囲を選択に**加える** / 範囲を選択**から外す**」になる。この 2 つを単なる範囲選択へ畳むと
/// 既存の選択を置き換えてしまう（利用者が積み上げた選択が黙って消える）ので、別の操作として扱う。
pub(super) fn resolve_select(flags: u32) -> Option<SelectRequest> {
    let take = flags & SELFLAG_TAKESELECTION != 0;
    let extend = flags & SELFLAG_EXTENDSELECTION != 0;
    let add = flags & SELFLAG_ADDSELECTION != 0;
    let remove = flags & SELFLAG_REMOVESELECTION != 0;
    // 「置き換え」と「加える／外す／広げる」は同時に成り立たない。加えると外すも同様。
    if (take && (extend || add || remove)) || (add && remove) {
        return None;
    }
    let change = match (take, extend, add, remove) {
        (true, ..) => Some(AccessibleSelect::Take),
        (_, true, true, _) => Some(AccessibleSelect::ExtendAdd),
        (_, true, _, true) => Some(AccessibleSelect::ExtendRemove),
        (_, true, ..) => Some(AccessibleSelect::Extend),
        (_, _, true, _) => Some(AccessibleSelect::Add),
        (.., true) => Some(AccessibleSelect::Remove),
        _ => None,
    };
    let take_focus = flags & SELFLAG_TAKEFOCUS != 0;
    // どのフラグも立っていない（`SELFLAG_NONE`）呼び出しは意味を持たない。
    if !take_focus && change.is_none() {
        return None;
    }
    Some(SelectRequest { take_focus, change })
}

/// [`notify_changes`] が前回送出時の値として覚えるスナップショット。
///
/// これ自体は「何を変化とみなすか」の定義であり、比較は [`Snapshot::events_since`] が担う。
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct Snapshot {
    /// フォーカス位置。行（表示順）またはグループ見出し（#1292）。どちらも無ければ `None`。
    pub focus: Option<Target>,
    /// 選択集合の版数（`SelectionManager::epoch`）。
    pub selection_epoch: u64,
    /// 並びの版数（`SelectionManager::structure_epoch`）。
    ///
    /// **件数ではなく版数**を見る。件数が同じでも並びが変われば child id は別の項目を指す
    /// （別フォルダーへ移動して件数が偶然一致した／並べ替えた／フィルターした）。件数比較だと
    /// これらを取りこぼし、支援技術が古い項目構造をキャッシュしたままになる。
    pub structure_epoch: u64,
    /// 列構成の版数（`column_signature`）。
    ///
    /// MSAA は列を公開しないので使わないが、UIA は列ヘッダーとセルを要素として出すため、可視
    /// カラムの切替（#836）や「場所」列（#653）の増減で**同じ列番号が別の列を指す**ようになる。
    /// これも並びと同じく「要素と実体の対応が変わった」なので、まとめてここで見る。
    pub column_signature: u64,
    /// ビュー自身がキーボードフォーカスを持っているか。
    pub view_focused: bool,
}

/// チェック（操作対象）集合の変化を、支援技術へ送るべき単位に絞ったもの（#2237）。
///
/// [`SelectionManager::take_check_changes`](crate::presentation::itemviews::selection_manager::SelectionManager::take_check_changes)
/// の記録は「区間の開始時点から実際に反転した行」の常時ログ（差し引き済み。上限は #1695 と
/// 同じ）だが、そのまま行ごとのイベントに翻訳すると、数万件の全チェック操作で大量の
/// `NotifyWinEvent` / `UiaRaiseAutomationPropertyChangedEvent` を送ることになる。ここでは
/// 「行ごとに送れる」場合と「送れないので縮退する」場合を分ける——**上限超過は無音にしない**
/// （フォーカス行だけでも送る）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum CheckEvents {
    /// 送るべきものはない。
    #[default]
    None,
    /// これらの表示順 index の行が変わった（記録が確かな反転、`protected` な行は除く）。
    Rows(Vec<usize>),
    /// どの行が変わったか特定できない（上限超過）。フォーカス行だけを縮退通知する。
    /// フォーカスが行を指していない・`protected` なら何も送れない（[`CheckEvents::None`]）。
    FocusRow(usize),
}

/// [`CheckEvents`] を求める純粋関数。
///
/// - `reorder` が真なら木ごと引き直させるので行ごとの通知は不要（送らない）。`..` のような
///   保護行は状態自体が変わらないので、送らなくても支援技術のキャッシュは腐らない。
/// - [`ItemChanges::Items`] は `SelectionManager::take_check_changes` が「最初に触れた値」と
///   現在値を差し引いた結果なので、記録が確かな反転だけを含む。そのまま行ごとに送れる——ただし
///   `protected` な行（フォルダーに入った直後の `..` 等）は除く。除いた結果 0 件なら `None`。
/// - [`ItemChanges::Full`]（上限超過。書き忘れによる縮退はもう起きない設計、詳細は
///   `SelectionManager::CheckLog`）は**無音にしない**。フォーカスが `protected` でない行を
///   指していればそこだけ縮退通知し、見出し・フォーカス無し・コンテナ・保護行へは送らない。
/// - [`ItemChanges::None`] はそもそも変化が無かったので送らない。
pub(super) fn check_events(
    reorder: bool,
    log: ItemChanges,
    focus: Option<Target>,
    protected: impl Fn(usize) -> bool,
) -> CheckEvents {
    if reorder {
        return CheckEvents::None;
    }
    match log {
        ItemChanges::Items(items) => {
            let rows: Vec<usize> = items.into_iter().filter(|&i| !protected(i)).collect();
            if rows.is_empty() {
                CheckEvents::None
            } else {
                CheckEvents::Rows(rows)
            }
        }
        ItemChanges::Full => match focus {
            Some(Target::Item(index)) if !protected(index) => CheckEvents::FocusRow(index),
            _ => CheckEvents::None,
        },
        ItemChanges::None => CheckEvents::None,
    }
}

/// 前回の通知以降に起きた変化。
///
/// **何が変わったかの記述であって、送出手段には依らない**。MSAA（WinEvent, [`notify_changes`]）と
/// UIA（[`uia::notify_changes`](super::uia::notify_changes)）の両方がこれを受け取り、それぞれの
/// 語彙へ翻訳する。差分は 1 度だけ採って両方へ配る（[`pending_events`]）。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(super) struct PendingEvents {
    /// 並びが変わった＝要素と項目の対応が変わった。
    pub reorder: bool,
    /// 列構成が変わった＝列番号と実際の列の対応が変わった。
    ///
    /// MSAA は列を公開しないので使わない。UIA だけがこれを見て木を引き直させる。
    pub columns: bool,
    /// 選択集合が変わった。
    pub selection: bool,
    /// フォーカス行が動いた、またはビューがフォーカスを得た。値は通知対象の要素。
    pub focus: Option<Target>,
    /// チェック集合の変化（#2237）。
    pub checks: CheckEvents,
}

impl PendingEvents {
    /// 送るべきものが 1 つでもあるか。
    pub(super) fn any(&self) -> bool {
        self.reorder
            || self.columns
            || self.selection
            || self.focus.is_some()
            || self.checks != CheckEvents::None
    }
}

impl Snapshot {
    /// `prev` から `self` への変化に対して送るべきイベントを求める。
    ///
    /// フォーカス通知は「行が動いたとき」だけでなく「ビューがフォーカスを得たとき」も要る
    /// （ペイン切替では行が同じままフォーカスだけ移るため、行だけを見ていると無音になる）。
    /// 逆にフォーカスを失ったときは送らない（フォーカス先のコントロールが自分で送る）。
    pub(super) fn events_since(&self, prev: &Snapshot) -> PendingEvents {
        let reorder = self.structure_epoch != prev.structure_epoch;
        let columns = self.column_signature != prev.column_signature;
        let selection = self.selection_epoch != prev.selection_epoch;
        let gained_focus = self.view_focused && !prev.view_focused;
        let moved = self.focus != prev.focus;
        // フォーカス先が無いときはコンテナ自身が持つ（MSAA の規約）。
        let focus = if self.view_focused && (gained_focus || moved) {
            Some(self.focus.unwrap_or(Target::Container))
        } else {
            None
        };
        PendingEvents {
            reorder,
            columns,
            selection,
            focus,
            // `checks` は `pending_events` がこの結果を受け取った後、チェックのログを見て
            // 別に埋める（`events_since` は `Snapshot` の比較だけを担い、ログを持たない）。
            checks: CheckEvents::None,
        }
    }
}

// ============================================================
// ViewState からの読み出し（HWND 依存）
// ============================================================

/// ビューの矩形を `RECT` へ。存在しない要素は `E_INVALIDARG`。
fn rect_of(rect: Option<Rect>) -> windows::core::Result<RECT> {
    let r = rect.ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    Ok(RECT {
        left: r.x,
        top: r.y,
        right: r.x + r.width,
        bottom: r.y + r.height,
    })
}

/// 行の矩形（クライアント座標）。List / Tree は行、Grid はセル。
///
/// 判断は [`renderer::item_rect`] に持たせる（#1933）。ここで同じ分岐を書き直すと、
/// 一覧の見た目は合っているのに読み上げの bounding rect だけ別の場所を指す形で食い違う。
fn item_rect(state: &ViewState, index: usize) -> Option<Rect> {
    renderer::item_rect(state.mode, &state.layouter, index)
}

/// このビューがキーボードフォーカスを持っているか。
fn view_has_focus(hwnd: HWND) -> bool {
    unsafe { GetFocus() == hwnd }
}

/// 現在のフォーカス位置を [`Target`] で表す（#1292）。見出しが優先。
pub(super) fn focus_target(state: &ViewState) -> Option<Target> {
    match group_focus::spot(state) {
        group_focus::FocusSpot::Header(g) => Some(Target::Header(g)),
        group_focus::FocusSpot::Item(index) => Some(Target::Item(index)),
        group_focus::FocusSpot::Nowhere => None,
    }
}

/// グループ `g` の定義。範囲外・グループ化していないときは `E_INVALIDARG`。
fn span_at(
    state: &ViewState,
    g: usize,
) -> windows::core::Result<&crate::application::item_model::GroupSpan> {
    state
        .model
        .as_deref()
        .and_then(|m| m.group_spans().get(g))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

/// グループ `g` の見出しの状態ビットを現在の `ViewState` から組み立てる。
fn header_state_of(hwnd: HWND, state: &ViewState, g: usize) -> windows::core::Result<u32> {
    let collapsed = span_at(state, g)?.collapsed;
    let (first, last) = state.layouter.visible_group_range();
    Ok(header_state(HeaderStateInput {
        focused: group_focus::focused(state) == Some(g),
        view_focused: view_has_focus(hwnd),
        collapsed,
        on_screen: g >= first && g < last,
        view_visible: unsafe { IsWindowVisible(hwnd).as_bool() },
    }))
}

/// 行の状態ビットを現在の `ViewState` から組み立てる。
fn item_state_of(hwnd: HWND, state: &ViewState, index: usize) -> Option<u32> {
    let roles = state.model.as_deref()?.data(index)?;
    let (first, last) = state.layouter.visible_range();
    Some(item_state(ItemStateInput {
        selected: state.selection.is_selected(index),
        focused: state.selection.current() == Some(index),
        view_focused: view_has_focus(hwnd),
        on_screen: index >= first && index < last,
        view_visible: unsafe { IsWindowVisible(hwnd).as_bool() },
        expandable: state.mode == ViewMode::Tree && roles.expandable,
        expanded: roles.expanded,
        checked: state.selection.is_checked(index),
    }))
}

// ============================================================
// VARIANT ヘルパー
// ============================================================

/// `VT_I4` の `VARIANT` を作る。
fn variant_i4(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    variant
}

/// `VT_EMPTY` の `VARIANT`（「該当なし」）。
fn variant_empty() -> VARIANT {
    VARIANT::default()
}

/// `varChild` から child id を取り出す。
///
/// 規約上は `VT_I4` だが、`VT_EMPTY` を「自身」の意味で送るクライアントがあるため受け付ける。
/// それ以外の型は不正。
fn child_id_from(variant: &VARIANT) -> Option<i32> {
    unsafe {
        let inner = &*variant.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal),
            VT_EMPTY => Some(CHILDID_SELF as i32),
            _ => None,
        }
    }
}

/// `varChild` を [`Target`] へ解決する。不正な型・負値・存在しない行は `E_INVALIDARG`。
fn target_from(variant: &VARIANT, state: &ViewState) -> windows::core::Result<Target> {
    child_id_from(variant)
        .and_then(|id| target_of(id, state.layouter.group_layout()))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// ============================================================
// IAccessible 実装
// ============================================================

/// [`ItemListView`] 1 つに対応する MSAA プロバイダー。
///
/// 状態は持たず HWND だけを握る（モジュール冒頭「寿命と再入」）。`WM_GETOBJECT` のたびに
/// 新しく作られ、クライアントが手放した時点で解放される。
#[implement(IAccessible)]
struct ItemListAccessible {
    hwnd: HWND,
}

impl ItemListAccessible {
    /// `ViewState` を読んで `f` を適用する。ビューが既に無ければ `E_FAIL`。
    ///
    /// クライアント（スクリーンリーダー）はこのオブジェクトをタブや窓の寿命を越えて保持し得る。
    /// `WM_DESTROY` は `GWLP_USERDATA` を 0 に戻すのでそこは検出できるが、**`HWND` の値自体が
    /// 別のウィンドウへ再利用される**ため、それだけでは足りない。クラスを照合してから読む。
    fn with_state<R>(
        &self,
        f: impl FnOnce(&ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// `ViewState` を可変で読んで `f` を適用する。生存確認は [`Self::with_state`] と同じ。
    fn with_state_mut<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// `varChild` を現在のグループ行構成で [`Target`] へ解決する（#1292）。
    ///
    /// child id は**行番号 + 1** で、行番号がアイテムを指すか見出しを指すかはビューの状態次第。
    /// 解決に `ViewState` が要るので、`target_from` を直接呼ぶ代わりにここを通す。
    fn target(&self, variant: &VARIANT) -> windows::core::Result<Target> {
        self.with_state(|state| target_from(variant, state))
    }

    /// 支援技術からグループ見出しへキーボードフォーカスを移す（#1292）。
    ///
    /// 見出しは選択集合に入らないので、`SELFLAG_TAKEFOCUS` 以外のフラグを伴う要求は断る。
    fn take_header_focus(&self, g: usize, flags: u32) -> windows::core::Result<()> {
        let invalid = || windows::core::Error::from(E_INVALIDARG);
        let request = resolve_select(flags).ok_or_else(invalid)?;
        if !request.take_focus || request.change.is_some() {
            return Err(invalid());
        }
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            span_at(state, g)?;
            group_focus::set(state, g);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(hwnd));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    }

    /// グループ `g` の折りたたみを反転する（見出しの既定アクション, #1292）。
    ///
    /// 折りたたみ方は利用者操作（マウス・キーボード）と同じ [`view_ops::reorder_with_selection`]
    /// を通す。畳んだグループの項目を選択から落とす作法をここへ書き写すと、片方だけ直る。
    fn toggle_header(&self, g: usize) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        // 範囲外の見出しを黙って no-op にしない（クライアントは実行されたと解釈する）。
        self.with_state(|state| span_at(state, g).map(|_| ()))?;
        view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(g));
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
        Ok(())
    }
}

/// 生きているビューの `ViewState` を取り出す。既に無ければ `E_FAIL`。
///
/// # Safety
///
/// `state_mut` と同じく、UI スレッド単一・非再入の前提で短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> windows::core::Result<&'a mut ViewState> {
    if !is_item_list_view(hwnd) {
        return Err(windows::core::Error::from(E_FAIL));
    }
    unsafe { state_mut(hwnd) }.ok_or_else(|| windows::core::Error::from(E_FAIL))
}

/// 表示順 `index` の行の表示ロールを取り出す。範囲外は `E_INVALIDARG`。
///
/// `#[implement]` が生成する `ItemListAccessible_Impl` は本体型を Deref で見せるだけで
/// 関連関数までは引き継がないため、インヘレントメソッドではなく自由関数にしてある。
fn roles_at(
    state: &ViewState,
    index: usize,
) -> windows::core::Result<crate::application::item_model::ItemRoles> {
    state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// `IAccessible` は `IDispatch` を継承するため実装が要る。MSAA クライアントは
// `IAccessible` の vtable を直接叩き、後期バインド（`Invoke`）は使わないため、
// ここは規約どおり `E_NOTIMPL` を返す（型情報を持たないことの表明）。
impl IDispatch_Impl for ItemListAccessible_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _itinfo: u32, _lcid: u32) -> windows::core::Result<ITypeInfo> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn GetIDsOfNames(
        &self,
        _riid: *const GUID,
        _rgsznames: *const PCWSTR,
        _cnames: u32,
        _lcid: u32,
        _rgdispid: *mut i32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn Invoke(
        &self,
        _dispidmember: i32,
        _riid: *const GUID,
        _lcid: u32,
        _wflags: DISPATCH_FLAGS,
        _pdispparams: *const DISPPARAMS,
        _pvarresult: *mut VARIANT,
        _pexcepinfo: *mut EXCEPINFO,
        _puargerr: *mut u32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

impl IAccessible_Impl for ItemListAccessible_Impl {
    /// 親はウィンドウオブジェクト（`OBJID_WINDOW`）。標準実装をそのまま返す。
    fn accParent(&self) -> windows::core::Result<IDispatch> {
        unsafe {
            let mut ptr = std::ptr::null_mut();
            windows::Win32::UI::Accessibility::CreateStdAccessibleObject(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::OBJID_WINDOW.0,
                &IDispatch::IID,
                &mut ptr,
            )?;
            // 要求した IID がそのまま入って返る。成功時に null は来ない契約だが、
            // `from_raw` は null を渡すと未定義動作なので念のため弾く。
            if ptr.is_null() {
                return Err(windows::core::Error::from(E_FAIL));
            }
            Ok(IDispatch::from_raw(ptr))
        }
    }

    /// 子の数は**行数**（#1292）。グループ見出しも 1 行を占めるので子として数える。
    /// グループ化していなければ行数＝アイテム件数で、#802 以来の値と変わらない。
    fn accChildCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(state.layouter.total_rows() as i32))
    }

    /// 行はすべて「単純要素」（自前の `IDispatch` を持たない child id）なので、規約どおり
    /// `S_FALSE` を返す。クライアントは親 + child id の組で行を扱う。
    fn get_accChild(&self, _varchild: &VARIANT) -> windows::core::Result<IDispatch> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// コンテナはウィンドウテキスト（i18n のアクセシブル名）、行はファイル名、
    /// グループ見出しは画面に描いているのと同じ「ラベル (件数)」（#1292）。
    ///
    /// 行の名前は**画面に出ている綴り**（`display_name`。#1987）で、双方向制御文字は
    /// `<U+202E>` へ開いてある。読み上げだけ実名にすると、見えているものと聞こえるものが
    /// 食い違ううえ、「並びが反転している」という肝心の事実が支援技術の利用者にだけ
    /// 伝わらない。UIA 側（`uia::row` / `uia::cell`）も同じ綴りで揃えてある。
    fn get_accName(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match self.target(varchild)? {
            Target::Container => Ok(BSTR::from(
                crate::presentation::accessibility::accessible_name(self.hwnd),
            )),
            Target::Item(index) => self.with_state(|state| {
                Ok(BSTR::from(
                    super::display_name(&roles_at(state, index)?).as_ref(),
                ))
            }),
            Target::Header(g) => {
                self.with_state(|state| Ok(BSTR::from(group_header_text(span_at(state, g)?))))
            }
        }
    }

    /// 値は持たない（名前がすべて）。ツリーでも階層は `accNavigate` と状態で表す。
    fn get_accValue(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// 行の補足情報（種類・サイズ・更新日時）。名前の後に読み上げられる。
    fn get_accDescription(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        let Target::Item(index) = self.target(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        self.with_state(|state| {
            let roles = roles_at(state, index)?;
            let separator = crate::fl!("acc-detail-separator");
            let text = join_details(
                &[&roles.type_text, &roles.size_text, &roles.modified_text],
                &separator,
            );
            if text.is_empty() {
                Err(windows::core::Error::from(S_FALSE))
            } else {
                Ok(BSTR::from(text))
            }
        })
    }

    fn get_accRole(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = self.target(varchild)?;
        self.with_state(|state| {
            Ok(variant_i4(match target {
                Target::Container => container_role(state.mode) as i32,
                Target::Item(_) => item_role(state.mode) as i32,
                Target::Header(_) => header_role() as i32,
            }))
        })
    }

    fn get_accState(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = self.target(varchild)?;
        let hwnd = self.hwnd;
        self.with_state(|state| match target {
            Target::Header(g) => header_state_of(hwnd, state, g).map(|s| variant_i4(s as i32)),
            Target::Container => {
                // 一覧そのものはテキスト入力の対象ではないので READONLY を立てる（Explorer の
                // リストビューと同じ表明）。行の選択・実行はできるが、それは READONLY と両立する。
                let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                Ok(variant_i4(
                    (container_state(state.mode, view_has_focus(hwnd), visible)
                        | STATE_SYSTEM_READONLY) as i32,
                ))
            }
            Target::Item(index) => item_state_of(hwnd, state, index)
                .map(|s| variant_i4(s as i32))
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG)),
        })
    }

    fn get_accHelp(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    fn get_accHelpTopic(
        &self,
        _pszhelpfile: *mut BSTR,
        _varchild: &VARIANT,
    ) -> windows::core::Result<i32> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn get_accKeyboardShortcut(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// キーボードフォーカスのある行、またはグループ見出し（#1292）。
    /// ビュー自身にフォーカスが無ければ「該当なし」。
    fn accFocus(&self) -> windows::core::Result<VARIANT> {
        if !view_has_focus(self.hwnd) {
            return Ok(variant_empty());
        }
        self.with_state(|state| {
            let groups = state.layouter.group_layout();
            Ok(focus_target(state)
                .and_then(|target| child_id_of(target, groups))
                .map_or_else(variant_empty, variant_i4))
        })
    }

    /// 選択集合。0 件は `VT_EMPTY`、1 件は `VT_I4`、複数件は `IEnumVARIANT`（MSAA の規約）。
    fn accSelection(&self) -> windows::core::Result<VARIANT> {
        let selected: Vec<i32> = self.with_state(|state| {
            let groups = state.layouter.group_layout();
            Ok(state
                .selection
                .selected_iter()
                .map(|index| item_child_id(index, groups))
                .collect::<Vec<_>>())
        })?;
        match selected.len() {
            0 => Ok(variant_empty()),
            1 => Ok(variant_i4(selected[0])),
            _ => {
                let enumerator: IEnumVARIANT = SelectionEnum::new(selected).into();
                let mut variant = VARIANT::default();
                unsafe {
                    let inner = &mut *variant.Anonymous.Anonymous;
                    inner.vt = windows::Win32::System::Variant::VT_UNKNOWN;
                    inner.Anonymous.punkVal = std::mem::ManuallyDrop::new(Some(enumerator.cast()?));
                }
                Ok(variant)
            }
        }
    }

    /// 行の既定アクションは「開く」（フォルダーなら進入、ファイルなら実行）。
    /// グループ見出しは折りたたみ/展開なので、今の状態に応じて名前を変える（#1292）。
    fn get_accDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match self.target(varchild)? {
            Target::Container => Err(windows::core::Error::from(S_FALSE)),
            Target::Item(_) => Ok(BSTR::from(crate::fl!("acc-action-open"))),
            Target::Header(g) => self.with_state(|state| {
                Ok(BSTR::from(if span_at(state, g)?.collapsed {
                    crate::fl!("acc-action-expand")
                } else {
                    crate::fl!("acc-action-collapse")
                }))
            }),
        }
    }

    /// 支援技術からの選択操作。利用者のクリックと同じ
    /// [`ItemListController::on_accessible_select`] へ流し、チェック（操作対象）も同じ規約で
    /// 連動させる（#2231。直接 `SelectionManager` を触ると反転表示だけが動き、操作対象にならない）。
    ///
    /// グループ見出し（#1292）は選択集合に入らないので、受け付けるのは `SELFLAG_TAKEFOCUS`
    /// だけ。選択フラグ付きの要求は `E_INVALIDARG` にする（黙って無視すると、クライアントは
    /// 「見出しを選択した」と信じたまま進む）。
    ///
    /// ツリーでは結果が単独選択に収まらない要求（他のノードが選ばれている状態の
    /// `ADDSELECTION` や、アンカーと別のノードへの `EXTENDSELECTION`）も `E_INVALIDARG` にする
    /// （#2238。UIA の `AddToSelection` と同じ述語）。
    fn accSelect(&self, flagsselect: i32, varchild: &VARIANT) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        if let Target::Header(g) = target {
            return self.take_header_focus(g, flagsselect as u32);
        }
        let Target::Item(index) = target else {
            return Err(windows::core::Error::from(E_INVALIDARG));
        };
        let request = resolve_select(flagsselect as u32)
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            let Some(model) = state.model.as_deref().filter(|m| index < m.count()) else {
                return Err(windows::core::Error::from(E_INVALIDARG));
            };
            // ツリーは選択が常に 1 つ（`MULTISELECTABLE` を立てていない）。結果が単独選択に
            // 収まらない要求は、フォーカス指定も含めて何も変えずに断る（UIA と同じ述語, #2238）。
            if state.mode == ViewMode::Tree
                && request
                    .change
                    .is_some_and(|c| !accessible_select_keeps_single(&state.selection, index, c))
            {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            // 利用者操作と同じ規約（チェックの連動・`..` の保護）で反映する（#2231）。
            // ツリーはチェックを持たないので連動させない。
            if let Some(change) = request.change {
                let link_checks = state.mode != ViewMode::Tree;
                ItemListController::on_accessible_select(
                    &mut state.selection,
                    model,
                    index,
                    change,
                    link_checks,
                );
            }
            // フォーカス指定は選択変更のあと。`deselect` はフォーカスも落とすので、
            // 順序を逆にすると「外してフォーカスも当てる」要求で当たらなくなる。
            if request.take_focus {
                state.selection.set_focus(index);
                // 行がフォーカスを取るなら、見出しは手放す（#1292）。
                let _ = group_focus::clear(state);
            }
            Ok(())
        })?;
        if request.take_focus {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    }

    /// スクリーン座標での位置。コンテナはクライアント矩形、行は行（Grid はセル）の矩形、
    /// グループ見出しは見出し行の矩形（#1292）。
    fn accLocation(
        &self,
        pxleft: *mut i32,
        pytop: *mut i32,
        pcxwidth: *mut i32,
        pcyheight: *mut i32,
        varchild: &VARIANT,
    ) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        let hwnd = self.hwnd;
        let rect = match target {
            Target::Container => {
                let mut rc = RECT::default();
                unsafe { GetClientRect(hwnd, &mut rc)? };
                rc
            }
            Target::Item(index) => self.with_state(|state| rect_of(item_rect(state, index)))?,
            Target::Header(g) => self.with_state(|state| rect_of(state.layouter.header_rect(g)))?,
        };
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        unsafe {
            let _ = ClientToScreen(hwnd, &mut top_left);
            pxleft.write(top_left.x);
            pytop.write(top_left.y);
            pcxwidth.write(rect.right - rect.left);
            pcyheight.write(rect.bottom - rect.top);
        }
        Ok(())
    }

    /// 空間・論理ナビゲーション。
    ///
    /// **行番号（見出し込み）の 1 次元の並び**として辿る（#1292）。child id がそのまま
    /// `行番号 + 1` なので、走査はグループ行構成を読み解かずに child id の加減算で済む
    /// （Grid も表示順で辿る点は従来どおり）。
    fn accNavigate(&self, navdir: i32, varstart: &VARIANT) -> windows::core::Result<VARIANT> {
        let (start, rows) = self
            .with_state(|state| Ok((target_from(varstart, state)?, state.layouter.total_rows())))?;
        // 走査は child id 空間（1 始まり）で行う。`Container` は 0 で、子ではない。
        let row = match start {
            Target::Container => None,
            Target::Item(_) | Target::Header(_) => self.with_state(|state| {
                Ok(child_id_of(start, state.layouter.group_layout()).map(|id| id - 1))
            })?,
        };
        let dir = navdir as u32;
        let next = match (row, dir) {
            (None, NAVDIR_FIRSTCHILD) if rows > 0 => Some(0),
            (None, NAVDIR_LASTCHILD) if rows > 0 => Some(rows as i32 - 1),
            (Some(r), NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT) if (r + 1) < rows as i32 => {
                Some(r + 1)
            }
            (Some(r), NAVDIR_PREVIOUS | NAVDIR_UP | NAVDIR_LEFT) if r > 0 => Some(r - 1),
            _ => None,
        };
        // 行き先が無いときは `VT_EMPTY` を S_OK で返す（クライアントは「これ以上無い」と読む）。
        Ok(next.map_or_else(variant_empty, |row| variant_i4(row + 1)))
    }

    /// スクリーン座標のヒットテスト。行・グループ見出しの上なら child id、ビュー内の余白なら
    /// 自身、外なら該当なし。
    fn accHitTest(&self, xleft: i32, ytop: i32) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let mut point = POINT { x: xleft, y: ytop };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut point);
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            if point.x < rc.left || point.x >= rc.right || point.y < rc.top || point.y >= rc.bottom
            {
                return Ok(variant_empty());
            }
        }
        self.with_state(|state| {
            let groups = state.layouter.group_layout();
            // 見出し行はアイテムの当たり判定に出てこない（#880）ので、別に問い合わせる。
            let target = match state.layouter.hit_test(point.x, point.y) {
                Some(index) => Some(Target::Item(index)),
                None => state
                    .layouter
                    .hit_test_group_header(point.x, point.y)
                    .map(Target::Header),
            };
            let child = target
                .and_then(|target| child_id_of(target, groups))
                .unwrap_or(CHILDID_SELF as i32);
            Ok(variant_i4(child))
        })
    }

    /// 既定アクションの実行。行は「開く」（フォーカスを移してから Enter と同じ活性化通知）、
    /// グループ見出しは折りたたみ/展開の反転（#1292）。
    fn accDoDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        if let Target::Header(g) = target {
            return self.toggle_header(g);
        }
        let Target::Item(index) = target else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            let count = state.model.as_deref().map_or(0, |m| m.count());
            if index >= count {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            state.selection.select_single(index);
            Ok(())
        })?;
        // 借用を手放してから親へ同期送信する（親はこのビューを読み返す）。
        notify_activated(hwnd);
        Ok(())
    }

    fn put_accName(&self, _varchild: &VARIANT, _szname: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn put_accValue(&self, _varchild: &VARIANT, _szvalue: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

/// 複数選択を `accSelection` で返すための `IEnumVARIANT`。
///
/// 生成時に child id のスナップショットを取る。列挙中に選択が変わっても、その回の列挙は
/// 一貫した集合を返す（MSAA クライアントは Next を何度かに分けて呼ぶ）。
#[implement(IEnumVARIANT)]
struct SelectionEnum {
    child_ids: Vec<i32>,
    cursor: RefCell<usize>,
}

impl SelectionEnum {
    fn new(child_ids: Vec<i32>) -> Self {
        Self {
            child_ids,
            cursor: RefCell::new(0),
        }
    }
}

impl IEnumVARIANT_Impl for SelectionEnum_Impl {
    fn Next(&self, celt: u32, rgvar: *mut VARIANT, pceltfetched: *mut u32) -> HRESULT {
        let mut cursor = self.cursor.borrow_mut();
        let remaining = self.child_ids.len().saturating_sub(*cursor);
        let fetched = remaining.min(celt as usize);
        for offset in 0..fetched {
            unsafe {
                rgvar
                    .add(offset)
                    .write(variant_i4(self.child_ids[*cursor + offset]))
            };
        }
        *cursor += fetched;
        if !pceltfetched.is_null() {
            unsafe { pceltfetched.write(fetched as u32) };
        }
        if fetched == celt as usize {
            windows::Win32::Foundation::S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> HRESULT {
        let mut cursor = self.cursor.borrow_mut();
        let remaining = self.child_ids.len().saturating_sub(*cursor);
        *cursor += remaining.min(celt as usize);
        if remaining >= celt as usize {
            windows::Win32::Foundation::S_OK
        } else {
            S_FALSE
        }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        *self.cursor.borrow_mut() = 0;
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumVARIANT> {
        let copy = SelectionEnum {
            child_ids: self.child_ids.clone(),
            cursor: RefCell::new(*self.cursor.borrow()),
        };
        Ok(copy.into())
    }
}

// ============================================================
// ビューからの入口
// ============================================================

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。クライアント以外の object id は呼び出し側で弾く。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    let accessible: IAccessible = ItemListAccessible { hwnd }.into();
    unsafe { LresultFromObject(&IAccessible::IID, wparam, &accessible) }
}

/// [`SelectionManager`] からチェックの変化ログを取り出し、[`check_events`] へ渡す。
///
/// HWND に依存しない（単体テストで [`SelectionManager`] を直接組み立てて呼べる）。
/// **`reorder` のときも必ずログを取り出す**——取り出さずに置くと、並びが変わらなくなった
/// 次のメッセージのログへ前回ぶんの記録が持ち越されてしまう（上限を超えて早期に `Full` へ倒れる）。
fn take_check_events(
    selection: &mut SelectionManager,
    reorder: bool,
    focus: Option<Target>,
    protected: impl Fn(usize) -> bool,
) -> CheckEvents {
    let log = selection.take_check_changes();
    check_events(reorder, log, focus, protected)
}

/// 前回通知時のスナップショットと現在値を比べ、変化を取り出す（スナップショットも更新する）。
///
/// 毎メッセージ後に 1 度だけ呼ぶ前提（モジュール冒頭「イベント通知」）。差分方式なので余分に
/// 呼んでも無害で、呼び忘れは次のメッセージで回収される。**2 度呼ぶと 2 度目は空になる**ので、
/// 結果は MSAA / UIA 双方の送出へ配ること。
pub(super) fn pending_events(hwnd: HWND) -> PendingEvents {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return PendingEvents::default();
    };
    let current = Snapshot {
        focus: focus_target(state),
        selection_epoch: state.selection.epoch(),
        structure_epoch: state.selection.structure_epoch(),
        column_signature: column_signature(state),
        view_focused: view_has_focus(hwnd),
    };
    let mut events = current.events_since(&state.last_a11y);
    let model = state.model.as_deref();
    events.checks = take_check_events(&mut state.selection, events.reorder, current.focus, |i| {
        model.is_some_and(|m| crate::presentation::itemviews::controller::is_protected(m, i))
    });
    state.last_a11y = current;
    events
}

/// 変化を MSAA の WinEvent として送る。
///
/// `ViewState` の借用を手放してから呼ぶこと。WinEvent フックはインプロセスで同期的に走り得るため、
/// クライアントがこのビューを読み返しても `ViewState` を二重借用しないようにする。
pub(super) fn notify_changes(hwnd: HWND, events: &PendingEvents) {
    let client = OBJID_CLIENT.0;
    // child id は行番号ベース（#1292）なので、フォーカス先の解決に現在のグループ行構成が要る。
    // 借用はこの式の中で閉じ、`NotifyWinEvent` の同期フックへは持ち込まない。
    let focus_child = events.focus.and_then(|target| {
        let state = unsafe { state_mut(hwnd) }?;
        child_id_of(target, state.layouter.group_layout())
    });
    // チェック変化の child id も同じ理由で借用をここに閉じ込めて Vec に集める（#2237）。
    let check_children: Vec<i32> = {
        let rows: &[usize] = match &events.checks {
            CheckEvents::None => &[],
            CheckEvents::Rows(rows) => rows.as_slice(),
            CheckEvents::FocusRow(index) => std::slice::from_ref(index),
        };
        match unsafe { state_mut(hwnd) } {
            Some(state) => {
                let groups = state.layouter.group_layout();
                rows.iter()
                    // 折りたたみ等で行が今は存在しなければ飛ばす（`None`）。
                    .filter_map(|&index| child_id_of(Target::Item(index), groups))
                    .collect()
            }
            None => Vec::new(),
        }
    };
    unsafe {
        if events.reorder {
            NotifyWinEvent(EVENT_OBJECT_REORDER, hwnd, client, CHILDID_SELF as i32);
        }
        if events.selection {
            NotifyWinEvent(
                EVENT_OBJECT_SELECTIONWITHIN,
                hwnd,
                client,
                CHILDID_SELF as i32,
            );
        }
        if let Some(child) = focus_child {
            NotifyWinEvent(EVENT_OBJECT_FOCUS, hwnd, client, child);
            // フォーカス行は Explorer と同じく選択の起点でもある。フォーカスだけが動いた
            // ケースでも「今どれが対象か」を支援技術が追えるよう選択イベントも添える。
            // 見出しは選択集合に入らないので添えない（#1292）。
            if matches!(events.focus, Some(Target::Item(_))) {
                NotifyWinEvent(EVENT_OBJECT_SELECTION, hwnd, client, child);
            }
        }
        // `CHILDID_SELF` では送らない（モジュール冒頭「通知」）。コンテナの `get_accState` には
        // 子の可否・状態が入っておらず、`idChild` はイベント元（読み直す先）を指すだけなので、
        // コンテナへ送ってもキャッシュ済みの子の状態は古いまま残る。
        for child in check_children {
            NotifyWinEvent(EVENT_OBJECT_STATECHANGE, hwnd, client, child);
        }
    }
}

/// ビュー生成直後にアクセシブル名を載せる（#802）。
///
/// このクラスはウィンドウテキストを描画しないため、見た目には影響しない。MSAA/UIA は
/// ウィンドウテキストをコントロールの名前として読むので、これだけで「名前の無いクライアント
/// 領域」が「ファイル一覧」「フォルダーツリー」と呼ばれるようになる。
pub(super) fn apply_accessible_name(hwnd: HWND, mode: ViewMode) {
    let name = match mode {
        ViewMode::Tree => crate::fl!("acc-name-folder-tree"),
        ViewMode::List | ViewMode::Grid => crate::fl!("acc-name-file-list"),
    };
    crate::presentation::accessibility::set_accessible_name(hwnd, &name);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// グループ表示（#1292）の行構成。`..` が 1 行、3 グループ（2 件 / 折りたたみ / 1 件）。
    ///
    /// 行の並び: `0=..` `1=見出し0` `2,3=アイテム` `4=見出し1（畳）` `5=見出し2` `6=アイテム`。
    fn grouped() -> GroupLayout {
        GroupLayout::new(1, vec![2, 0, 1])
    }

    /// [`grouped`] の全行と child id の対応。**この 1 つの表から両方向を突き合わせる**
    /// （片方だけ直す事故を防ぐ）。
    const GROUPED_ROWS: &[(i32, Target)] = &[
        (1, Target::Item(0)),   // `..`
        (2, Target::Header(0)), // 見出し（2 件）
        (3, Target::Item(1)),
        (4, Target::Item(2)),
        (5, Target::Header(1)), // 折りたたみ中＝配下のアイテム行は無い
        (6, Target::Header(2)), // 折りたたみの直後にもう次の見出しが来る
        (7, Target::Item(3)),
    ];

    #[test]
    fn child_id_and_target_round_trip_without_groups() {
        for index in [0usize, 1, 41, 99_999] {
            let id = child_id_of(Target::Item(index), None).expect("行は child id を持つ");
            // グループ化していなければ #802 以来の「表示順 index + 1」のまま。
            assert_eq!(id, index as i32 + 1);
            assert_eq!(
                target_of(id, None),
                Some(Target::Item(index)),
                "child id {id}"
            );
        }
        // 見出しはグループ化していないビューには存在しない。
        assert_eq!(child_id_of(Target::Header(0), None), None);
    }

    #[test]
    fn child_id_and_target_round_trip_across_group_headers() {
        let groups = grouped();
        for (id, target) in GROUPED_ROWS {
            assert_eq!(
                target_of(*id, Some(&groups)),
                Some(*target),
                "child id {id} の解決"
            );
            assert_eq!(
                child_id_of(*target, Some(&groups)),
                Some(*id),
                "{target:?} の child id"
            );
        }
        // 表が行を取りこぼしていないこと（行数と表の長さが一致する）。
        assert_eq!(groups.total_rows(), GROUPED_ROWS.len());
        // 末尾より先の child id は解決できない。
        assert_eq!(
            target_of(GROUPED_ROWS.len() as i32 + 1, Some(&groups)),
            None
        );
    }

    #[test]
    fn child_id_zero_is_the_container_and_negatives_are_rejected() {
        let groups = grouped();
        for g in [None, Some(&groups)] {
            assert_eq!(target_of(0, g), Some(Target::Container));
            assert_eq!(target_of(-1, g), None);
            assert_eq!(target_of(i32::MIN, g), None);
            assert_eq!(child_id_of(Target::Container, g), Some(CHILDID_SELF as i32));
        }
    }

    /// 見出しは選択できないが、← で到達できるのでフォーカスは受け取れる。
    #[test]
    fn group_headers_are_focusable_but_not_selectable() {
        let state = header_state(HeaderStateInput {
            collapsed: false,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        });
        assert_ne!(state & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTABLE, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTED, 0);
    }

    /// 折りたたみ状態がそのまま `EXPANDED` / `COLLAPSED` に出る。どちらか一方だけが立つ。
    #[test]
    fn group_headers_report_exactly_one_of_expanded_and_collapsed() {
        let base = HeaderStateInput {
            on_screen: true,
            view_visible: true,
            ..Default::default()
        };
        let expanded = header_state(HeaderStateInput {
            collapsed: false,
            ..base
        });
        assert_ne!(expanded & STATE_SYSTEM_EXPANDED, 0);
        assert_eq!(expanded & STATE_SYSTEM_COLLAPSED, 0);
        let collapsed = header_state(HeaderStateInput {
            collapsed: true,
            ..base
        });
        assert_ne!(collapsed & STATE_SYSTEM_COLLAPSED, 0);
        assert_eq!(collapsed & STATE_SYSTEM_EXPANDED, 0);
    }

    /// 行と同じく、ビューが非アクティブなら見出しも `FOCUSED` を主張しない。
    #[test]
    fn group_headers_only_claim_focus_while_the_view_has_it() {
        let base = HeaderStateInput {
            focused: true,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        };
        assert_ne!(
            header_state(HeaderStateInput {
                view_focused: true,
                ..base
            }) & STATE_SYSTEM_FOCUSED,
            0
        );
        assert_eq!(
            header_state(HeaderStateInput {
                view_focused: false,
                ..base
            }) & STATE_SYSTEM_FOCUSED,
            0
        );
    }

    /// 画面外（スクロール）とビューごと不可視は別物。行の状態ビットと同じ区別をする。
    #[test]
    fn group_headers_distinguish_offscreen_from_invisible() {
        let offscreen = header_state(HeaderStateInput {
            on_screen: false,
            view_visible: true,
            ..Default::default()
        });
        assert_ne!(offscreen & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(offscreen & STATE_SYSTEM_INVISIBLE.0, 0);
        let hidden = header_state(HeaderStateInput {
            on_screen: true,
            view_visible: false,
            ..Default::default()
        });
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
    }

    #[test]
    fn roles_pair_container_and_item_per_mode() {
        assert_eq!(container_role(ViewMode::Tree), ROLE_SYSTEM_OUTLINE);
        assert_eq!(item_role(ViewMode::Tree), ROLE_SYSTEM_OUTLINEITEM);
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(container_role(mode), ROLE_SYSTEM_LIST);
            assert_eq!(item_role(mode), ROLE_SYSTEM_LISTITEM);
        }
    }

    #[test]
    fn only_the_flat_list_advertises_multi_selection() {
        let tree = container_state(ViewMode::Tree, false, true);
        assert_eq!(tree & STATE_SYSTEM_MULTISELECTABLE, 0);
        assert_eq!(tree & STATE_SYSTEM_EXTSELECTABLE, 0);
        let list = container_state(ViewMode::List, false, true);
        assert_ne!(list & STATE_SYSTEM_MULTISELECTABLE, 0);
        assert_ne!(list & STATE_SYSTEM_EXTSELECTABLE, 0);
    }

    #[test]
    fn container_reports_focus_and_visibility() {
        let focused = container_state(ViewMode::List, true, true);
        assert_ne!(focused & STATE_SYSTEM_FOCUSED, 0);
        assert_eq!(focused & STATE_SYSTEM_INVISIBLE.0, 0);
        let hidden = container_state(ViewMode::List, false, false);
        assert_eq!(hidden & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
    }

    /// 既定の材料（可視・ビューにフォーカスあり・無選択）。各テストは要る分だけ上書きする。
    fn base_input() -> ItemStateInput {
        ItemStateInput {
            view_focused: true,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn item_is_always_focusable_and_selectable() {
        let state = item_state(base_input());
        assert_ne!(state & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_ne!(state & STATE_SYSTEM_SELECTABLE, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTED, 0);
    }

    #[test]
    fn focused_row_is_not_focused_while_the_view_is_inactive() {
        let active = item_state(ItemStateInput {
            focused: true,
            ..base_input()
        });
        assert_ne!(active & STATE_SYSTEM_FOCUSED, 0);
        // ペインが非アクティブなら、行がフォーカス行でも FOCUSED は立てない。
        let inactive = item_state(ItemStateInput {
            focused: true,
            view_focused: false,
            ..base_input()
        });
        assert_eq!(inactive & STATE_SYSTEM_FOCUSED, 0);
    }

    #[test]
    fn offscreen_and_invisible_are_distinct() {
        // スクロールで画面外＝OFFSCREEN のみ（「スクロールすれば見える」）。
        let scrolled_away = item_state(ItemStateInput {
            on_screen: false,
            ..base_input()
        });
        assert_ne!(scrolled_away & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(scrolled_away & STATE_SYSTEM_INVISIBLE.0, 0);
        // ビューごと非表示＝INVISIBLE のみ（OFFSCREEN は重ねない）。
        let hidden_view = item_state(ItemStateInput {
            on_screen: false,
            view_visible: false,
            ..base_input()
        });
        assert_ne!(hidden_view & STATE_SYSTEM_INVISIBLE.0, 0);
        assert_eq!(hidden_view & STATE_SYSTEM_OFFSCREEN.0, 0);
    }

    #[test]
    fn expandable_rows_report_expanded_or_collapsed_but_leaves_report_neither() {
        let expanded = item_state(ItemStateInput {
            expandable: true,
            expanded: true,
            ..base_input()
        });
        assert_ne!(expanded & STATE_SYSTEM_EXPANDED, 0);
        assert_eq!(expanded & STATE_SYSTEM_COLLAPSED, 0);
        let collapsed = item_state(ItemStateInput {
            expandable: true,
            ..base_input()
        });
        assert_ne!(collapsed & STATE_SYSTEM_COLLAPSED, 0);
        assert_eq!(collapsed & STATE_SYSTEM_EXPANDED, 0);
        // 展開しないノード（ファイル）はどちらも立てない＝「畳まれている」と誤読させない。
        let leaf = item_state(base_input());
        assert_eq!(leaf & (STATE_SYSTEM_EXPANDED | STATE_SYSTEM_COLLAPSED), 0);
    }

    #[test]
    fn checked_rows_report_checked() {
        let checked = item_state(ItemStateInput {
            checked: true,
            ..base_input()
        });
        assert_ne!(checked & STATE_SYSTEM_CHECKED, 0);
        assert_eq!(item_state(base_input()) & STATE_SYSTEM_CHECKED, 0);
    }

    #[test]
    fn variant_round_trips_the_child_id() {
        // `VARIANT` の組み立てと読み取りは unsafe な共用体操作なので、両方向を突き合わせる。
        for id in [0i32, 1, 42, i32::MAX] {
            assert_eq!(child_id_from(&variant_i4(id)), Some(id), "child id {id}");
        }
        // 一部のクライアントは「自身」を VT_EMPTY で送る。
        assert_eq!(child_id_from(&variant_empty()), Some(CHILDID_SELF as i32));
    }

    #[test]
    fn select_flags_map_to_one_operation() {
        let take = resolve_select(SELFLAG_TAKESELECTION).unwrap();
        assert_eq!(take.change, Some(AccessibleSelect::Take));
        assert!(!take.take_focus);

        let focus_and_take = resolve_select(SELFLAG_TAKESELECTION | SELFLAG_TAKEFOCUS).unwrap();
        assert_eq!(focus_and_take.change, Some(AccessibleSelect::Take));
        assert!(focus_and_take.take_focus);

        assert_eq!(
            resolve_select(SELFLAG_ADDSELECTION).unwrap().change,
            Some(AccessibleSelect::Add)
        );
        assert_eq!(
            resolve_select(SELFLAG_REMOVESELECTION).unwrap().change,
            Some(AccessibleSelect::Remove)
        );
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION).unwrap().change,
            Some(AccessibleSelect::Extend)
        );
    }

    #[test]
    fn extend_combined_with_add_or_remove_is_a_distinct_operation() {
        // 単なる範囲選択へ畳むと既存の選択を置き換えてしまう（利用者の選択が黙って消える）。
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION)
                .unwrap()
                .change,
            Some(AccessibleSelect::ExtendAdd)
        );
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_REMOVESELECTION)
                .unwrap()
                .change,
            Some(AccessibleSelect::ExtendRemove)
        );
        // フォーカス指定が乗っても操作の種類は変わらない。
        let with_focus =
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION | SELFLAG_TAKEFOCUS)
                .unwrap();
        assert_eq!(with_focus.change, Some(AccessibleSelect::ExtendAdd));
        assert!(with_focus.take_focus);
    }

    #[test]
    fn take_focus_alone_moves_focus_without_touching_the_selection() {
        let request = resolve_select(SELFLAG_TAKEFOCUS).unwrap();
        assert!(request.take_focus);
        assert_eq!(request.change, None);
    }

    #[test]
    fn contradictory_select_flags_are_rejected() {
        // 「置き換え」と「加える／外す／広げる」は同時に成り立たない。
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_ADDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_REMOVESELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_EXTENDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION).is_none());
        assert!(
            resolve_select(
                SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION
            )
            .is_none()
        );
        // SELFLAG_NONE（何も要求しない）は操作にならない。
        assert!(resolve_select(0).is_none());
    }

    #[test]
    fn details_drop_empty_parts() {
        assert_eq!(
            join_details(&["Folder", "", "2026/08/02"], ", "),
            "Folder, 2026/08/02"
        );
        // `..`（親ディレクトリ）は種類も更新日時も空で、結果も空になる。
        assert_eq!(join_details(&["", "", ""], ", "), "");
        assert_eq!(join_details(&["  ", "12 KB"], ", "), "12 KB");
        assert_eq!(join_details(&["Text", "12 KB"], "、"), "Text、12 KB");
    }

    /// テスト用のスナップショット。第 3 引数は並びの版数、第 4 引数は列構成の版数。
    fn snap(
        focus: Option<Target>,
        epoch: u64,
        structure: u64,
        columns: u64,
        view_focused: bool,
    ) -> Snapshot {
        Snapshot {
            focus,
            selection_epoch: epoch,
            structure_epoch: structure,
            column_signature: columns,
            view_focused,
        }
    }

    #[test]
    fn no_change_emits_nothing() {
        let s = snap(Some(Target::Item(3)), 7, 100, 0, true);
        assert_eq!(s.events_since(&s), PendingEvents::default());
    }

    #[test]
    fn moving_the_focus_row_emits_focus_for_that_row() {
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, true);
        let next = snap(Some(Target::Item(4)), 7, 100, 0, true);
        let events = next.events_since(&prev);
        assert_eq!(events.focus, Some(Target::Item(4)));
        assert!(!events.reorder && !events.selection);
    }

    #[test]
    fn gaining_focus_emits_even_when_the_row_did_not_move() {
        // ペイン切替は行が同じままフォーカスだけ移る。行の差分だけを見ていると無音になる。
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, false);
        let next = snap(Some(Target::Item(3)), 7, 100, 0, true);
        assert_eq!(next.events_since(&prev).focus, Some(Target::Item(3)));
    }

    #[test]
    fn losing_focus_emits_nothing() {
        // フォーカス先のコントロールが自分で送るため、失った側は黙る。
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, true);
        let next = snap(Some(Target::Item(3)), 7, 100, 0, false);
        assert_eq!(next.events_since(&prev).focus, None);
    }

    #[test]
    fn selection_and_structure_map_to_their_own_events() {
        let prev = snap(Some(Target::Item(0)), 7, 100, 0, true);
        let selection_changed = snap(Some(Target::Item(0)), 8, 100, 0, true);
        let events = selection_changed.events_since(&prev);
        assert!(events.selection && !events.reorder);

        // 並びの版数だけが進む＝件数も選択も同じまま順序が変わった（並べ替え・同件数の移動）。
        // 件数を見ていた頃はこれを取りこぼしていた。
        let reordered = snap(Some(Target::Item(0)), 7, 101, 0, true);
        let events = reordered.events_since(&prev);
        assert!(events.reorder && !events.selection);
    }

    #[test]
    fn a_column_change_is_its_own_event() {
        // 可視カラムの切替（#836）や「場所」列（#653）の増減は行の並びを変えない。並びの版数だけを
        // 見ていると、列番号と実際の列の対応が変わったことを支援技術へ伝えられない。
        let prev = snap(Some(Target::Item(0)), 7, 100, 0x12, true);
        let columns_changed = snap(Some(Target::Item(0)), 7, 100, 0x13, true);
        let events = columns_changed.events_since(&prev);
        assert!(events.columns);
        assert!(!events.reorder && !events.selection);
        assert!(events.any());
    }

    #[test]
    fn focus_falls_back_to_the_container_when_no_row_is_current() {
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, false);
        let next = snap(None, 7, 100, 0, true);
        assert_eq!(next.events_since(&prev).focus, Some(Target::Container));
    }

    #[test]
    fn any_is_true_exactly_when_something_must_be_sent() {
        assert!(!PendingEvents::default().any());
        for events in [
            PendingEvents {
                reorder: true,
                ..Default::default()
            },
            PendingEvents {
                selection: true,
                ..Default::default()
            },
            PendingEvents {
                focus: Some(Target::Container),
                ..Default::default()
            },
        ] {
            assert!(events.any(), "{events:?}");
        }
    }

    /// `checks` だけが立っていても `any()` は真になる（#2237）。
    #[test]
    fn any_is_true_when_only_checks_changed() {
        let events = PendingEvents {
            checks: CheckEvents::Rows(vec![3]),
            ..Default::default()
        };
        assert!(events.any());
    }

    #[test]
    fn check_rows_emit_per_row() {
        let events = check_events(
            false,
            ItemChanges::Items(vec![2, 5]),
            Some(Target::Item(0)),
            |_| false,
        );
        assert_eq!(events, CheckEvents::Rows(vec![2, 5]));
    }

    /// 上限超過（`Full`）は無音にせず、フォーカス行へ縮退する。
    #[test]
    fn overflow_falls_back_to_the_focus_row() {
        let events = check_events(false, ItemChanges::Full, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::FocusRow(3));
    }

    #[test]
    fn no_change_emits_no_check_events() {
        let events = check_events(false, ItemChanges::None, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::None);
    }

    #[test]
    fn reorder_suppresses_check_events() {
        let events = check_events(
            true,
            ItemChanges::Items(vec![1, 2]),
            Some(Target::Item(0)),
            |_| false,
        );
        assert_eq!(events, CheckEvents::None);
    }

    #[test]
    fn fallback_without_a_focused_item_emits_nothing() {
        for focus in [Some(Target::Header(0)), None, Some(Target::Container)] {
            let events = check_events(false, ItemChanges::Full, focus, |_| false);
            assert_eq!(events, CheckEvents::None, "{focus:?}");
        }
    }

    /// 保護行（`..`）はフォーカス行としての縮退通知にも使わない（#2237 セルフレビュー）。
    #[test]
    fn fallback_skips_a_protected_focus_row() {
        let events = check_events(false, ItemChanges::Full, Some(Target::Item(0)), |i| i == 0);
        assert_eq!(events, CheckEvents::None);
    }

    /// `Items` からも保護行は除く。除いた結果が空なら `None`。
    #[test]
    fn rows_exclude_protected_indices() {
        let events = check_events(
            false,
            ItemChanges::Items(vec![0, 3]),
            Some(Target::Item(0)),
            |i| i == 0,
        );
        assert_eq!(events, CheckEvents::Rows(vec![3]));

        let all_protected = check_events(
            false,
            ItemChanges::Items(vec![0]),
            Some(Target::Item(0)),
            |i| i == 0,
        );
        assert_eq!(all_protected, CheckEvents::None);
    }

    /// `reorder` のときも `take_check_events` は必ずログを取り出す。取り出さずに置くと、次の
    /// 呼び出し（並びが変わらなくなった後）のログへ前回ぶんが持ち越されてしまう。
    #[test]
    fn reorder_still_drains_the_check_log() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.take_check_changes(); // `set_count` 由来の `Full` を捨てる。
        m.set_checked(3, true);

        let events = take_check_events(&mut m, true, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::None, "reorder 中は送らない");
        // ログは既に空になっているはず（持ち越されていない）。
        let events = take_check_events(&mut m, false, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::None, "前回ぶんが持ち越されていない");
    }

    #[test]
    fn check_events_come_from_the_log() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.take_check_changes(); // `set_count` 由来の `Full` を捨てる。
        m.set_checked(3, true);

        let events = take_check_events(&mut m, false, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::Rows(vec![3]));
    }
}
