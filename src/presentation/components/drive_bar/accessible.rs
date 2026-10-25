//! ドライブバー（#832）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どのドライブが選ばれ、他に何があるか」を数え上げることだけ。
//!
//! # 閉じていてもドライブ一覧を公開する
//!
//! このバーはシステム COMBOBOX を置き換えた自前描画で（#832）、ドロップダウンは
//! 自前ポップアップ（#853）。**開いている間**のメニュー項目はポップアップ自身
//! （`popup_menu::accessible`）が公開するが、閉じている間は
//! 「選択中のドライブ名が書かれた島」でしかない。それだけだと支援技術は「他にどのドライブが
//! あるか」を言えず、ドロップダウンを開かせないと選択肢を伝えられない。COMBOBOX として
//! 全ドライブを子に並べ、画面に出ていないものは `OFFSCREEN` として報告する。

use super::CLASS_NAME;
use super::event_handler;
use super::state::DriveBarState;
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_COMBOBOX, ROLE_SYSTEM_LISTITEM, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// このバーの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// 生きているドライブバーの状態。既に無ければ `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a DriveBarState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DriveBarState).as_ref() }
}

/// 現在のドライブ一覧を数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let selected = state.selected.get();
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let action = crate::fl!("acc-action-navigate");

    let items = state
        .drives
        .borrow()
        .iter()
        .enumerate()
        .map(|(index, drive)| {
            // 島に描かれているのは選択中のドライブだけ。残りはドロップダウンを開いて初めて
            // 画面に出る（`OFFSCREEN` は「操作すれば辿り着ける」の意味）。
            let is_selected = selected == Some(index);
            BarItem {
                name: drive.clone(),
                role: ROLE_SYSTEM_LISTITEM,
                state: bar::item_state(ItemStateInput {
                    selectable: true,
                    selected: is_selected,
                    // 項目単位のキーボードフォーカスは持たない（フォーカスは島そのものに載り、
                    // 下矢印 / F4 でドロップダウンが開く）。
                    focusable: false,
                    available: true,
                    on_screen: is_selected,
                    bar_visible,
                    bar_focused,
                    ..Default::default()
                }),
                rect: is_selected.then_some(client),
                action: Some(action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_COMBOBOX,
        // 島はドロップダウンを持つ。ここを言わないと支援技術が「開ける」ことを伝えられない。
        extra_state: STATE_SYSTEM_HASPOPUP,
        // フォーカスは Win32 のもの（クリックで受け取る帯）。
        focus_authority: None,
        items,
    })
}

/// 表示順 `index` のドライブを選び、そのルートへ移動する。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if index >= state.drives.borrow().len() {
        return false;
    }
    // `drives` の借用はここで閉じている（`choose_drive` は親へ同期送信し、親はこのバーの
    // ドライブ一覧を読み返し得る）。
    unsafe { event_handler::choose_drive(state, hwnd, index) };
    true
}

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// 前回通知時から変わっていれば WinEvent を送る。毎メッセージ後に呼ぶ前提。
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let selected = state.selected.get();
        let current = BarSignature {
            // ドライブ構成はホットプラグ（#661）で入れ替わる。
            structure: bar::digest(state.drives.borrow().iter().map(|d| d.as_str())),
            // ドライブ項目に可否の概念は無い（一覧に載っている＝選べる）。
            states: 0,
            item_count: state.drives.borrow().len(),
            // 項目単位のフォーカスは持たない。フォーカスは島そのものに載る。
            focused: None,
            selected,
            bar_focused: bar::has_focus(hwnd),
        };
        let mut last = state.last_a11y.get();
        let events = bar::events_for(current, &mut last);
        state.last_a11y.set(last);
        events
    };
    // 借用を手放してから送る。WinEvent フックはインプロセスで同期的に走り得るため、
    // クライアントがこのバーを読み返しても `drives` を二重借用しない。
    bar::emit(hwnd, events);
}
