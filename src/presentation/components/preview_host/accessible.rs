//! 詳細ペインのタブ帯とタグチップを支援技術へ公開する（#2612）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どの項目が、どんな状態で並んでいるか」を数え上げることだけ。
//!
//! 自前 provider を返すのは**［詳細］タブの間だけ**。［プレビュー］タブのホストは子ウィンドウ
//! （本文 EDIT・検索バー・ハンドラーの holder）を持ち、自前 provider を返すとそれらが MSAA の木から
//! 消えるため、`WM_GETOBJECT` は従来どおり `DefWindowProcW` へ流す。
//!
//! child id は**宣言順**（[`item_kinds`]）。チップの配置はペインの幅で動くので、配置順を child id に
//! すると幅を変えただけで支援技術のキャッシュが別のボタンを指す。配置から落ちたチップは
//! `OFFSCREEN` で報告し、アクションは残す（開く／外すはタグ ID で投函するので画面外でも実行できる）。

use super::info_view::{self, ChipKind, ChipRect, InfoTagSection};
use super::{CLASS_NAME, HostState, post_info_pane_chip, post_info_pane_select};
use crate::domain::config::SidePaneTab;
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput, PendingEvents,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PANE, ROLE_SYSTEM_PUSHBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// このバーの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: Some(focus_item),
};

/// child id が指す項目の種類。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ItemKind {
    /// タブ帯のタブ。
    Tab(SidePaneTab),
    /// `InfoTagSection::tags` の添字のタグのチップ本体（開く）。
    Chip(usize),
    /// 同じタグの「×」（外す）。`removable` なタグだけ。
    Remove(usize),
    /// 末尾の「＋」（タグの追加）。
    Add,
}

/// 公開する項目の並び（宣言順）。**数え上げ・既定アクション・件数はすべてここから作る。**
///
/// タブ 2 枚、タグごとにチップ（と外せるなら「×」）、タグ欄があれば末尾に「＋」。配置には依らない。
fn item_kinds(section: Option<&InfoTagSection>) -> Vec<ItemKind> {
    let mut kinds = vec![
        ItemKind::Tab(SidePaneTab::Details),
        ItemKind::Tab(SidePaneTab::Preview),
    ];
    if let Some(section) = section {
        for (i, tag) in section.tags.iter().enumerate() {
            kinds.push(ItemKind::Chip(i));
            if tag.removable {
                kinds.push(ItemKind::Remove(i));
            }
        }
        kinds.push(ItemKind::Add);
    }
    kinds
}

/// 項目に対応するチップ配置上の種類。タブは `None`。
fn chip_kind_of(kind: ItemKind) -> Option<ChipKind> {
    match kind {
        ItemKind::Tab(_) => None,
        ItemKind::Chip(i) => Some(ChipKind::Open(i)),
        ItemKind::Remove(i) => Some(ChipKind::Remove(i)),
        ItemKind::Add => Some(ChipKind::Add),
    }
}

/// キーで選んでいる停止点に対応する項目の添字。停止点が無ければ `None`。
///
/// `chip_focus` は使うたびに停止点の数へ丸める（ホストのキー処理と同じ規則）。
fn focused_item(kinds: &[ItemKind], stops: &[ChipRect], chip_focus: usize) -> Option<usize> {
    let stop = stops.get(chip_focus.min(stops.len().checked_sub(1)?))?;
    let target = match stop.kind {
        ChipKind::Open(i) => ItemKind::Chip(i),
        ChipKind::Add => ItemKind::Add,
        // 「×」はキーの停止点ではない（`chip_stops` が除く）。
        ChipKind::Remove(_) => return None,
    };
    kinds.iter().position(|k| *k == target)
}

/// 項目 `index` に対応するキーの停止点の位置（[`focused_item`] の逆）。停止点でない項目
/// （タブ・「×」・配置から落ちたチップ）は `None`。
fn focus_stop_of(kinds: &[ItemKind], stops: &[ChipRect], index: usize) -> Option<usize> {
    let want = match kinds.get(index)? {
        ItemKind::Chip(i) => ChipKind::Open(*i),
        ItemKind::Add => ChipKind::Add,
        ItemKind::Tab(_) | ItemKind::Remove(_) => return None,
    };
    stops.iter().position(|c| c.kind == want)
}

/// 生きているホストの状態。既に無ければ `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState).as_mut() }
}

/// 項目の並びと、それぞれの配置・フォーカスを現在の状態から導いたもの。
struct Gathered {
    kinds: Vec<ItemKind>,
    /// `kinds` と 1:1 の画面上の矩形。配置に無ければ `None`。
    placed: Vec<Option<RECT>>,
    /// キーで選んでいる項目。
    focused: Option<usize>,
}

/// 詳細タブの状態から [`Gathered`] を作る。タグ欄があるときだけチップ配置（`GetDC`）を測る。
fn gather(hwnd: HWND, state: &HostState) -> Gathered {
    let section = state.info.as_ref().and_then(|info| info.tags.as_ref());
    let kinds = item_kinds(section);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let tabs = info_view::tab_rects(&client, state.dpi);
    let layout = if section.is_some() {
        unsafe { info_view::chip_layout(hwnd, &client, state) }
    } else {
        None
    };
    let placed = kinds
        .iter()
        .map(|kind| match kind {
            ItemKind::Tab(tab) => tabs.iter().find(|(t, _)| t == tab).map(|(_, rc)| *rc),
            other => {
                let want = chip_kind_of(*other)?;
                layout
                    .as_ref()?
                    .iter()
                    .find(|c| c.kind == want)
                    .map(|c| c.rect)
            }
        })
        .collect();
    let focused = layout
        .as_ref()
        .and_then(|layout| focused_item(&kinds, &info_view::chip_stops(layout), state.chip_focus));
    Gathered {
        kinds,
        placed,
        focused,
    }
}

/// 項目 1 件の組み立てに要る、項目に依らない値。
#[derive(Copy, Clone)]
struct ItemContext {
    current_tab: SidePaneTab,
    focused: bool,
    bar_focused: bool,
    bar_visible: bool,
}

/// 項目の表示名。「×」だけは言語ごとの文言になる。
fn item_name(kind: ItemKind, state: &HostState) -> String {
    let tag_name = |i: usize| {
        state
            .info
            .as_ref()
            .and_then(|info| info.tags.as_ref())
            .and_then(|section| section.tags.get(i))
            .map_or("", |tag| tag.name.as_str())
    };
    match kind {
        ItemKind::Tab(SidePaneTab::Details) => state.tab_labels.0.clone(),
        ItemKind::Tab(SidePaneTab::Preview) => state.tab_labels.1.clone(),
        ItemKind::Chip(i) => tag_name(i).to_string(),
        ItemKind::Remove(i) => crate::fl!("acc-name-info-tag-remove", name = tag_name(i)),
        ItemKind::Add => crate::fl!("acc-name-info-tag-add"),
    }
}

/// 項目 1 件の [`BarItem`]。`placed` が `None`（配置から落ちた）なら `OFFSCREEN`・矩形なしだが、
/// 利用可能・アクションありのまま。
fn build_item(kind: ItemKind, name: String, placed: Option<RECT>, ctx: ItemContext) -> BarItem {
    let (role, action) = match kind {
        ItemKind::Tab(_) => (ROLE_SYSTEM_PAGETAB, crate::fl!("acc-action-switch")),
        ItemKind::Chip(_) => (ROLE_SYSTEM_PUSHBUTTON, crate::fl!("acc-action-open")),
        ItemKind::Remove(_) | ItemKind::Add => {
            (ROLE_SYSTEM_PUSHBUTTON, crate::fl!("acc-action-press"))
        }
    };
    let input = match kind {
        ItemKind::Tab(tab) => ItemStateInput {
            selectable: true,
            selected: tab == ctx.current_tab,
            ..Default::default()
        },
        // 「×」はキーの停止点ではない（Delete で外す）ので focusable を立てない。
        ItemKind::Remove(_) => ItemStateInput::default(),
        // 配置から落ちたチップは停止点に入らない（`chip_stops`）＝キーでも選べないので、
        // FOCUSABLE を名乗らない。名乗ると支援技術はそこへフォーカスを移せると解釈する。
        ItemKind::Chip(_) | ItemKind::Add => ItemStateInput {
            focusable: placed.is_some(),
            focused: ctx.focused,
            ..Default::default()
        },
    };
    BarItem {
        name,
        role,
        state: bar::item_state(ItemStateInput {
            bar_focused: ctx.bar_focused,
            available: true,
            on_screen: placed.is_some(),
            bar_visible: ctx.bar_visible,
            ..input
        }),
        rect: placed,
        action: Some(action),
    }
}

/// 現在並んでいる項目を数え上げる。［詳細］タブ以外は `None`（既定の標準オブジェクトに任せる）。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    if state.tab != SidePaneTab::Details {
        return None;
    }
    let gathered = gather(hwnd, state);
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let items = gathered
        .kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let ctx = ItemContext {
                current_tab: state.tab,
                focused: gathered.focused == Some(index),
                bar_focused,
                bar_visible,
            };
            build_item(*kind, item_name(*kind, state), gathered.placed[index], ctx)
        })
        .collect();
    Some(BarSnapshot {
        role: ROLE_SYSTEM_PANE,
        extra_state: 0,
        focus_authority: None,
        items,
    })
}

/// 表示順 `index` の項目の既定アクションを実行する。投函のみ（同期送信しない）。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if state.tab != SidePaneTab::Details {
        return false;
    }
    let gathered = gather(hwnd, state);
    let Some(kind) = gathered.kinds.get(index).copied() else {
        return false;
    };
    match kind {
        ItemKind::Tab(tab) => {
            if tab != state.tab {
                post_info_pane_select(hwnd, tab);
            }
            true
        }
        other => {
            let Some(chip_kind) = chip_kind_of(other) else {
                return false;
            };
            // 配置から落ちていても、タグ ID で投函するので実行できる。
            let rect = gathered.placed[index].unwrap_or_default();
            post_info_pane_chip(
                hwnd,
                state,
                ChipRect {
                    kind: chip_kind,
                    rect,
                },
            );
            true
        }
    }
}

/// 支援技術の `accSelect(TAKEFOCUS)`：キーの選択位置（`chip_focus`）を項目 `index` へ移す。
/// 停止点でない項目なら `false`。枠の再描画（`WM_PAINT`）の後の通知が FOCUS を送る。
fn focus_item(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if state.tab != SidePaneTab::Details {
        return false;
    }
    let kinds = item_kinds(state.info.as_ref().and_then(|info| info.tags.as_ref()));
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let Some(layout) = (unsafe { info_view::chip_layout(hwnd, &client, state) }) else {
        return false;
    };
    let Some(pos) = focus_stop_of(&kinds, &info_view::chip_stops(&layout), index) else {
        return false;
    };
    state.chip_focus = pos;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
    }
    true
}

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// ［プレビュー］タブの間の固定の署名。［詳細］の署名（常に 2 件以上の項目）と構造の版数が必ず
/// 異なるので、切り替えで `reorder` が立つ。
fn preview_signature() -> BarSignature {
    BarSignature {
        structure: bar::digest(std::iter::empty::<u8>()),
        ..Default::default()
    }
}

/// ［詳細］タブの署名。
fn details_signature(hwnd: HWND, state: &HostState) -> BarSignature {
    let gathered = gather(hwnd, state);
    // 名前の列は言語に依らない材料で畳む（「×」は対応するタグ名）。言語切替はタブ見出し
    // （`tab_labels`）が変わるので構造の版数にも現れる。
    let names = gathered.kinds.iter().map(|kind| {
        let name = match kind {
            ItemKind::Remove(_) | ItemKind::Add => String::new(),
            other => item_name(*other, state),
        };
        (kind_tag(*kind), name)
    });
    BarSignature {
        structure: bar::digest(names),
        states: bar::digest(gathered.placed.iter().map(Option::is_some)),
        item_count: gathered.kinds.len(),
        focused: gathered.focused,
        selected: gathered
            .kinds
            .iter()
            .position(|k| *k == ItemKind::Tab(state.tab)),
        bar_focused: bar::has_focus(hwnd),
    }
}

/// 種類を区別する digest 用の識別子（タグの添字も含める）。
fn kind_tag(kind: ItemKind) -> (u8, usize) {
    match kind {
        ItemKind::Tab(SidePaneTab::Details) => (0, 0),
        ItemKind::Tab(SidePaneTab::Preview) => (1, 0),
        ItemKind::Chip(i) => (2, i),
        ItemKind::Remove(i) => (3, i),
        ItemKind::Add => (4, 0),
    }
}

/// ［プレビュー］側へ入ったときに出す事象を `reorder` だけにする。
///
/// ［プレビュー］の間は provider を返さず標準オブジェクトに任せるので、項目の選択・フォーカス・
/// 状態変化を詳細側の child id で通知しても指す先が無い。
fn filter_for_tab(events: PendingEvents, tab: SidePaneTab) -> PendingEvents {
    match tab {
        SidePaneTab::Details => events,
        SidePaneTab::Preview => PendingEvents {
            reorder: events.reorder,
            ..Default::default()
        },
    }
}

/// 前回通知時から変わっていれば WinEvent を送る。毎メッセージ後に呼ぶ前提。
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let current = match state.tab {
            SidePaneTab::Details => details_signature(hwnd, state),
            SidePaneTab::Preview => preview_signature(),
        };
        let events = bar::events_for(current, &mut state.last_a11y);
        filter_for_tab(events, state.tab)
    };
    // 借用を手放してから送る。WinEvent フックはインプロセスで同期的に走り得るため、
    // クライアントがこのホストを読み返しても状態を二重借用しない。
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::SidePaneTab;
    use crate::presentation::components::preview_host::{InfoTag, InfoView, PreviewHost};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::{
        STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_OFFSCREEN, STATE_SYSTEM_UNAVAILABLE,
    };
    use windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_SELECTED;

    fn tag(id: &str, name: &str, removable: bool) -> InfoTag {
        InfoTag {
            id: id.into(),
            name: name.into(),
            color: None,
            removable,
        }
    }

    fn section(tags: Vec<InfoTag>) -> InfoTagSection {
        InfoTagSection {
            heading: "Tags".into(),
            none_label: "none".into(),
            add_label: "+".into(),
            tags,
        }
    }

    fn stop(kind: ChipKind) -> ChipRect {
        ChipRect {
            kind,
            rect: RECT::default(),
        }
    }

    fn ctx() -> ItemContext {
        ItemContext {
            current_tab: SidePaneTab::Details,
            focused: false,
            bar_focused: true,
            bar_visible: true,
        }
    }

    #[test]
    fn items_follow_declaration_order_not_layout() {
        let s = section(vec![tag("a", "alpha", true), tag("b", "beta", false)]);
        assert_eq!(
            item_kinds(Some(&s)),
            vec![
                ItemKind::Tab(SidePaneTab::Details),
                ItemKind::Tab(SidePaneTab::Preview),
                ItemKind::Chip(0),
                ItemKind::Remove(0),
                ItemKind::Chip(1),
                ItemKind::Add,
            ]
        );
        // タグ欄が無ければタブ 2 枚だけ。
        assert_eq!(
            item_kinds(None),
            vec![
                ItemKind::Tab(SidePaneTab::Details),
                ItemKind::Tab(SidePaneTab::Preview)
            ]
        );
        // タグが 0 件でも「＋」は残る。
        assert_eq!(
            item_kinds(Some(&section(vec![]))).last(),
            Some(&ItemKind::Add)
        );
    }

    #[test]
    fn remove_item_only_for_removable_tags() {
        let s = section(vec![tag("a", "a", false), tag("b", "b", true)]);
        let kinds = item_kinds(Some(&s));
        assert!(!kinds.contains(&ItemKind::Remove(0)));
        assert!(kinds.contains(&ItemKind::Remove(1)));
    }

    #[test]
    fn dropped_chip_is_offscreen_but_still_invocable() {
        let item = build_item(ItemKind::Chip(0), "alpha".into(), None, ctx());
        assert_ne!(item.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(item.state & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert!(item.action.is_some());
        assert!(item.rect.is_none());
        // 停止点に入らない（キーで選べない）ので FOCUSABLE は名乗らない。
        assert_eq!(item.state & STATE_SYSTEM_FOCUSABLE.0, 0);
        let remove = build_item(ItemKind::Remove(0), "x".into(), None, ctx());
        assert_ne!(remove.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert!(remove.action.is_some());
        // 配置にあれば OFFSCREEN ではない。
        let placed = build_item(
            ItemKind::Chip(0),
            "alpha".into(),
            Some(RECT::default()),
            ctx(),
        );
        assert_eq!(placed.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_ne!(placed.state & STATE_SYSTEM_FOCUSABLE.0, 0);
    }

    #[test]
    fn chip_focus_maps_to_the_chip_item() {
        let s = section(vec![tag("a", "alpha", true), tag("b", "beta", false)]);
        let kinds = item_kinds(Some(&s));
        let stops = [
            stop(ChipKind::Open(0)),
            stop(ChipKind::Open(1)),
            stop(ChipKind::Add),
        ];
        let add = kinds.iter().position(|k| *k == ItemKind::Add);
        assert_eq!(focused_item(&kinds, &stops, 2), add);
        assert_eq!(focused_item(&kinds, &stops, 9), add);
        assert_eq!(
            focused_item(&kinds, &stops, 1),
            kinds.iter().position(|k| *k == ItemKind::Chip(1))
        );
        assert_eq!(focused_item(&kinds, &[], 0), None);
    }

    /// `accSelect(TAKEFOCUS)` の行き先（PR#2617 のレビュー P2）。項目から停止点の位置へ写し、
    /// [`focused_item`] と往復すること。停止点でない項目は拒む。
    #[test]
    fn take_focus_maps_items_to_key_stops() {
        let s = section(vec![
            tag("a", "alpha", true),
            tag("b", "beta", false),
            tag("c", "gamma", false),
        ]);
        let kinds = item_kinds(Some(&s));
        // タグ c（添字 2）は配置から落ちた想定。
        let stops = [
            stop(ChipKind::Open(0)),
            stop(ChipKind::Open(1)),
            stop(ChipKind::Add),
        ];
        let at = |k: ItemKind| kinds.iter().position(|x| *x == k).unwrap();
        assert_eq!(
            focus_stop_of(&kinds, &stops, at(ItemKind::Chip(1))),
            Some(1)
        );
        assert_eq!(focus_stop_of(&kinds, &stops, at(ItemKind::Add)), Some(2));
        for k in [
            ItemKind::Tab(SidePaneTab::Details),
            ItemKind::Remove(0),
            ItemKind::Chip(2),
        ] {
            assert_eq!(focus_stop_of(&kinds, &stops, at(k)), None, "{k:?}");
        }
        assert_eq!(focus_stop_of(&kinds, &stops, 99), None);
        for k in [ItemKind::Chip(0), ItemKind::Chip(1), ItemKind::Add] {
            let pos = focus_stop_of(&kinds, &stops, at(k)).unwrap();
            assert_eq!(focused_item(&kinds, &stops, pos), Some(at(k)), "{k:?}");
        }
    }

    #[test]
    fn preview_tab_emits_only_reorder_on_switch() {
        let details = BarSignature {
            structure: bar::digest(["a", "b"].into_iter()),
            states: 7,
            item_count: 2,
            focused: Some(2),
            selected: Some(0),
            bar_focused: true,
        };
        let mut last = details;
        let events = bar::events_for(preview_signature(), &mut last);
        // 素の差分では選択・フォーカス・状態変化も立つ。
        assert!(events.reorder && events.selection.is_some() && events.state_change.is_some());
        let filtered = filter_for_tab(events, SidePaneTab::Preview);
        assert_eq!(
            filtered,
            PendingEvents {
                reorder: true,
                ..Default::default()
            }
        );
        // 詳細側では落とさない。
        assert_eq!(filter_for_tab(events, SidePaneTab::Details), events);
    }

    const TEST_COLORS: crate::presentation::components::preview_host::PreviewColors =
        crate::presentation::components::preview_host::PreviewColors {
            bg: COLORREF(0x00FF_FFFF),
            text: COLORREF(0x0000_00FF),
            muted: COLORREF(0x0080_8080),
            border: COLORREF(0x0000_FF00),
            warning: COLORREF(0x0000_80FF),
            dark: false,
        };

    #[test]
    fn details_host_exposes_tabs_and_chips_and_preview_exposes_nothing() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, MoveWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        crate::tests::i18n::init_i18n();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("親ウィンドウ");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("プレビューホスト");
        host.set_tab_labels("Details".into(), "Preview".into());
        host.set_info(Some(InfoView {
            title: "t".into(),
            rows: vec![],
            tags: Some(section(vec![
                tag("a", "alpha", true),
                tag("b", "beta", false),
            ])),
        }));
        host.set_tab(SidePaneTab::Details);
        let hwnd = host.hwnd;
        unsafe {
            MoveWindow(hwnd, 0, 0, 300, 600, false).expect("サイズ変更");
        }

        let snap = snapshot(hwnd).expect("詳細タブでは公開する");
        assert_eq!(snap.role, ROLE_SYSTEM_PANE);
        let names: Vec<&str> = snap.items.iter().map(|i| i.name.as_str()).collect();
        let remove_name = crate::fl!("acc-name-info-tag-remove", name = "alpha");
        let add_name = crate::fl!("acc-name-info-tag-add");
        assert_eq!(
            names,
            vec![
                "Details",
                "Preview",
                "alpha",
                remove_name.as_str(),
                "beta",
                add_name.as_str()
            ]
        );
        let roles: Vec<u32> = snap.items.iter().map(|i| i.role).collect();
        assert_eq!(
            roles,
            vec![
                ROLE_SYSTEM_PAGETAB,
                ROLE_SYSTEM_PAGETAB,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
            ]
        );
        assert_ne!(snap.items[0].state & STATE_SYSTEM_SELECTED, 0);
        assert_eq!(snap.items[1].state & STATE_SYSTEM_SELECTED, 0);
        assert!(snap.items.iter().all(|i| i.rect.is_some()));

        host.set_tab(SidePaneTab::Preview);
        assert!(snapshot(hwnd).is_none());
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// 通知の版数の性質（#2612）。child id は宣言順なので、**幅や高さが変わってチップが配置から
    /// 落ちても `structure` は変わらず `states` だけが変わる**（REORDER を出さず STATECHANGE で
    /// 済ませる）。構造の材料に配置を混ぜると、ペインを動かすたびに支援技術のキャッシュが捨てられる。
    /// あわせて、キーでのチップ選択の移動（`chip_focus`）が `focused` に現れること。
    #[test]
    fn layout_changes_touch_states_not_structure_and_chip_focus_moves_focused() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, MoveWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("親ウィンドウ");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("プレビューホスト");
        host.set_tab_labels("Details".into(), "Preview".into());
        let tags = (0..30)
            .map(|i| tag(&format!("t{i}"), &format!("tag-{i}"), i % 2 == 0))
            .collect();
        host.set_info(Some(InfoView {
            title: "t".into(),
            rows: vec![],
            tags: Some(section(tags)),
        }));
        host.set_tab(SidePaneTab::Details);
        let hwnd = host.hwnd;
        let sig = || {
            let state = unsafe { live_state(hwnd) }.expect("生きたホスト");
            details_signature(hwnd, state)
        };

        unsafe { MoveWindow(hwnd, 0, 0, 400, 2000, false) }.expect("サイズ変更");
        let tall = sig();
        unsafe { MoveWindow(hwnd, 0, 0, 400, 160, false) }.expect("サイズ変更");
        let short = sig();
        assert_eq!(
            tall.structure, short.structure,
            "配置で構造の版数を動かさない"
        );
        assert_eq!(tall.item_count, short.item_count);
        assert_ne!(
            tall.states, short.states,
            "落ちたチップは状態の版数に現れる"
        );

        unsafe { MoveWindow(hwnd, 0, 0, 400, 2000, false) }.expect("サイズ変更");
        let first = sig().focused;
        unsafe { (*host.state).chip_focus = 1 };
        let second = sig().focused;
        assert!(first.is_some() && second.is_some());
        assert_ne!(first, second, "チップの選択の移動が focused に現れる");

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// ペインの名前は映しているタブに従う（#2618）。生成直後は［プレビュー］、`set_tab` で切り替え、
    /// ロケール切替の載せ直し（`apply_accessible_name`, #1667）も**今のタブの名前**で載せる——
    /// 固定のキーで載せ直すと、［詳細］表示中に言語を変えただけで「プレビュー」へ戻る。
    /// `EVENT_OBJECT_NAMECHANGE` は名前が実際に変わったときだけ送る（同じタブでは読み上げ直させない）。
    #[test]
    fn pane_name_follows_tab_and_survives_locale_reapply() {
        use crate::presentation::accessibility::{accessible_name, set_accessible_name};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        crate::tests::i18n::init_i18n();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("親ウィンドウ");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("プレビューホスト");
        let hwnd = host.hwnd;
        let preview = crate::fl!("acc-name-preview-pane");
        let details = crate::fl!("acc-name-info-pane");
        assert_ne!(preview, details);

        let sent = || super::super::NAME_CHANGES_SENT.with(|n| n.get());
        assert_eq!(accessible_name(hwnd), preview);
        // 同じタブへの `set_tab`（起動時の復元・開き直し）では名前が変わらないので送らない。
        let before = sent();
        host.set_tab(SidePaneTab::Preview);
        assert_eq!(sent(), before);
        host.set_tab(SidePaneTab::Details);
        assert_eq!(accessible_name(hwnd), details);
        assert_eq!(
            sent(),
            before + 1,
            "名前が変わったら NAMECHANGE を 1 回送る"
        );
        host.set_tab(SidePaneTab::Details);
        assert_eq!(sent(), before + 1);

        // 旧ロケールの名前が残っている状態を作り、載せ直しで今のタブの名前へ戻ることを見る。
        set_accessible_name(hwnd, "stale");
        host.apply_accessible_name();
        assert_eq!(accessible_name(hwnd), details);

        host.set_tab(SidePaneTab::Preview);
        assert_eq!(accessible_name(hwnd), preview);
        set_accessible_name(hwnd, "stale");
        host.apply_accessible_name();
        assert_eq!(accessible_name(hwnd), preview);

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }
}
