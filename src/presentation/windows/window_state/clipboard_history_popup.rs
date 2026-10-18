//! クリップボード履歴の一覧ポップアップ（#1433）。
//!
//! コマンド `clipboard-paste-history`（編集メニュー・余白の右クリックメニュー・コマンドパレット）
//! から開き、[`ClipboardHistory`](crate::presentation::itemviews::clipboard::history::ClipboardHistory)
//! を新しい順に並べる。選ぶと、その世代をクリップボードへ載せ直してアクティブペインのカレントへ
//! 貼り付ける（[`FileOperationController::paste_from_history`]）。
//!
//! 行は上から 0 始まりで番号を振る（[`numbered_label`] が先頭 9 件にだけ数字キーのアクセラレータを
//! 付ける）。履歴が空なら無効項目で「ありません」と出す——コマンドは履歴が空なら淡色になるが、
//! `[keybindings]` のキーはその判定を通らない。
//!
//! # 借用の区間割りと照合（#1725）
//!
//! 開き方は [`history_popup`](super::history_popup) と同じで、[`popup_host::with_state`] が
//! メニューのモーダルループを跨いで借用を 3 区間へ割る。メニューを開いている間に履歴が動きうる
//! （切り取りの貼り付けが完了して世代が消費される・別の入口から載せて古い世代が追い出される）ので、
//! 行には**世代の id**（[`HistoryEntry::id`]）を持たせ、閉じた後に id で引き直す。
//! 見つからなければ何もしない——表示した行と別の世代を貼るより、取りやめるほうが正しい。
//!
//! [`HistoryEntry::id`]: crate::presentation::itemviews::clipboard::history::HistoryEntry::id
//! [`numbered_label`]: crate::presentation::components::menu_builder::numbered_label

use super::popup_host::{self, PopupRequest};
use super::{FileOperationController, WindowState};
use crate::presentation::itemviews::clipboard::history::{HistoryEntry, time_label};
use windows::Win32::Foundation::HWND;

/// 開いた時点で並べた世代の id（並び順。メニューのコマンド値は index + 1）。
struct Shown {
    ids: Vec<u64>,
}

/// クリップボード履歴の一覧ポップアップを開く（#1433）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            |state| build(state, window),
            |state, cmd, shown| {
                if cmd > 0
                    && let Some(&id) = shown.ids.get(cmd - 1)
                {
                    FileOperationController::paste_from_history(state, window, id);
                }
                || {}
            },
        );
    }
}

/// 行の文言（時刻・名前・種別）。
fn row_text(entry: &HistoryEntry, now: &chrono::DateTime<chrono::Local>) -> String {
    let (name, others) = entry.payload.display_names();
    let items = crate::fl!("clipboard-history-items", name = name, others = others);
    let kind = if entry.payload.is_cut() {
        crate::fl!("clipboard-history-kind-cut")
    } else {
        crate::fl!("clipboard-history-kind-copy")
    };
    crate::fl!(
        "clipboard-history-row",
        time = time_label(&entry.at, now),
        items = items,
        kind = kind
    )
}

/// メニューを組む（区間 1。#1725）。
fn build(state: &mut WindowState, window: HWND) -> Option<PopupRequest<Shown>> {
    use crate::presentation::components::menu_builder::{
        MenuBuilder, MenuIconStyle, numbered_label,
    };
    use crate::presentation::components::popup_menu::MenuPopupStyle;
    use crate::presentation::glyph_icon::glyph;

    let anchor = popup_host::active_list_anchor(state, window);
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    // 設定で世代数を減らしていれば、ここで詰める（記録の側は次に載せるまで詰めない）。
    let limit = super::file_operation_controller::clipboard_history_size(state);
    state.ui.clipboard.history_mut().truncate(limit);
    let entries = state.ui.clipboard.history().entries();
    if entries.is_empty() {
        builder = builder.add_disabled_item(0, &crate::fl!("clipboard-history-empty"));
    }
    let now = chrono::Local::now();
    for (i, entry) in entries.iter().enumerate() {
        let glyph = if entry.payload.is_cut() {
            glyph::CUT
        } else {
            glyph::COPY
        };
        builder = builder.add_icon_item(i + 1, &numbered_label(i, &row_text(entry, &now)), glyph);
    }
    let shown = Shown {
        ids: entries.iter().map(|e| e.id).collect(),
    };

    Some(PopupRequest::new(builder, window, anchor).with_data(shown))
}
