//! グループ表示の基準を選ぶポップアップ（#2570）。
//!
//! 表示メニューの「グループ化」（`IDM_VIEW_GROUP_MENU`）とコマンドパレットの `group-menu` から開く。
//! 「グループ化しない」・名前・種類・更新日時・作成日時・サイズ・メタデータ 6 件（撮影日時・画像サイズ・
//! タイトル・アーティスト・アルバム・ページ数）の 12 項目を、今の基準にチェックを付けて並べる。
//! 12 項目をメニューバーへ平置きすると表示メニューが伸びてアクセスキーも尽きるので、並べ替え
//! （`sort_menu`）と同じく選ぶと開くポップアップへ載せてある。
//!
//! # 選んだ項目は既存のディスパッチへ合流する
//!
//! ここではグループ化を適用しない。選ばれたコマンド id は [`popup_host::forward_as_command`] で
//! `WM_COMMAND` として投函し、メニュー・パレット・`[keybindings]` と同じ `command_handler/view.rs` の
//! `IDM_VIEW_GROUP_*` の腕（→ `ViewSettingsController::set_group_role`）へ流す。
//!
//! # 借用の区間割り（#1725）
//!
//! `sort_menu` と同じ。開くのは `AppMessage::ShowPopupMenu` の投函先で、メニューの組み立ては開く前の
//! 区間で現在の基準を値で読んで行い、閉じた後の区間は投函だけをする。

use super::popup_host::{self, PopupRequest};
use super::{ViewSettingsController, WindowState};
use crate::application::item_model::SortRole;
use crate::presentation::command_registry::{self, CommandContext};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// ポップアップの 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// 選べる項目。
    Item {
        /// 投函するコマンド id（`IDM_VIEW_GROUP_*`）。
        id: usize,
        /// ラベルの i18n キー（コマンドレジストリの `name_key`）。
        label_key: &'static str,
        /// 今の基準がこの項目か。
        checked: bool,
    },
    /// 区切り線。
    Separator,
}

/// 並びの順（解除 → 区切り → ファイル属性の 5 基準 → 区切り → メタデータ 6 件）。区切りは `None`。
const LAYOUT: [Option<usize>; 14] = [
    Some(menu::IDM_VIEW_GROUP_NONE),
    None,
    Some(menu::IDM_VIEW_GROUP_NAME),
    Some(menu::IDM_VIEW_GROUP_TYPE),
    Some(menu::IDM_VIEW_GROUP_MODIFIED),
    Some(menu::IDM_VIEW_GROUP_CREATED),
    Some(menu::IDM_VIEW_GROUP_SIZE),
    None,
    Some(menu::IDM_VIEW_GROUP_DATE_TAKEN),
    Some(menu::IDM_VIEW_GROUP_DIMENSIONS),
    Some(menu::IDM_VIEW_GROUP_TITLE),
    Some(menu::IDM_VIEW_GROUP_ARTIST),
    Some(menu::IDM_VIEW_GROUP_ALBUM),
    Some(menu::IDM_VIEW_GROUP_PAGES),
];

/// 今の基準（`None` はグループ化なし／ビュー未初期化）からポップアップの行を組む。
///
/// チェックは、メニュー / パレットの表示と食い違わないよう、コマンドレジストリの `checked`
/// 述語をそのまま呼んで決める（比較規則を 2 か所に持たない）。
fn entries(group_role: Option<SortRole>) -> Vec<Entry> {
    let ctx = CommandContext {
        group_role,
        ..Default::default()
    };
    LAYOUT
        .iter()
        .filter_map(|slot| {
            let Some(id) = *slot else {
                return Some(Entry::Separator);
            };
            let command = command_registry::by_id(id)?;
            Some(Entry::Item {
                id,
                label_key: command.name_key,
                checked: command.checked.is_some_and(|f| f(&ctx)),
            })
        })
        .collect()
}

/// `rows` を `builder` へ積む。番号は区切りを除いた通し番号。
fn append_entries(mut builder: MenuBuilder, rows: Vec<Entry>) -> MenuBuilder {
    let mut number = 0;
    for entry in rows {
        match entry {
            Entry::Separator => builder = builder.add_separator(),
            Entry::Item {
                id,
                label_key,
                checked,
            } => {
                let label = numbered_label(number, &crate::infrastructure::i18n::tr(label_key));
                builder = builder.add_check_item(id, &label, checked, true);
                number += 1;
            }
        }
    }
    builder
}

/// グループ化のポップアップを開く。選ばれた項目は `WM_COMMAND` として投函する。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let group_role = ViewSettingsController::current_group_role(state);
                let Some(builder) = build_menu(state, group_role) else {
                    log::warn!("グループ化のポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor))
            },
            |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
        );
    }
}

fn build_menu(state: &WindowState, group_role: Option<SortRole>) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    Some(append_entries(builder, entries(group_role)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::item_metadata::MetadataField;

    fn items(rows: &[Entry]) -> Vec<(usize, bool)> {
        rows.iter()
            .filter_map(|e| match e {
                Entry::Item { id, checked, .. } => Some((*id, *checked)),
                Entry::Separator => None,
            })
            .collect()
    }

    fn checked_ids(role: Option<SortRole>) -> Vec<usize> {
        items(&entries(role))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect()
    }

    /// 現在の基準の項目だけにチェックが付き、`None` なら「グループ化しない」だけに付く。
    ///
    /// 落ちる条件: 述語を通さず別の比較で決めた（メニュー / パレットと食い違う）／`None` を
    /// 「基準なし＝どれも付かない」と扱った。
    #[test]
    fn entries_check_the_current_group_role() {
        assert_eq!(
            checked_ids(Some(SortRole::Metadata(MetadataField::Artist))),
            vec![menu::IDM_VIEW_GROUP_ARTIST]
        );
        assert_eq!(
            checked_ids(Some(SortRole::Size)),
            vec![menu::IDM_VIEW_GROUP_SIZE]
        );
        assert_eq!(checked_ids(None), vec![menu::IDM_VIEW_GROUP_NONE]);
    }

    /// ロール → グループ化コマンド id。**`match` が網羅なので、`SortRole` やメタデータの
    /// フィールドを足すとここがコンパイルエラーになる**（ポップアップへの載せ忘れ防止）。
    fn group_command_for(role: SortRole) -> usize {
        match role {
            SortRole::Name => menu::IDM_VIEW_GROUP_NAME,
            SortRole::Type => menu::IDM_VIEW_GROUP_TYPE,
            SortRole::ModifiedTime => menu::IDM_VIEW_GROUP_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_GROUP_CREATED,
            SortRole::Size => menu::IDM_VIEW_GROUP_SIZE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_GROUP_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_GROUP_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_GROUP_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_GROUP_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_GROUP_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_GROUP_PAGES,
        }
    }

    /// 全 `SortRole`（メタデータ 6 件を含む）と「グループ化しない」が、ポップアップにちょうど
    /// 1 回ずつ載っていること。
    ///
    /// 落ちる条件: ロールを足したのに `LAYOUT` へ載せ忘れた／同じ項目を二重に載せた。
    #[test]
    fn every_sort_role_has_an_entry_in_the_group_popup() {
        let listed: Vec<usize> = items(&entries(None))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let roles = [
            SortRole::Name,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Size,
        ]
        .into_iter()
        .chain(MetadataField::ALL.into_iter().map(SortRole::Metadata));
        let mut expected = vec![menu::IDM_VIEW_GROUP_NONE];
        for role in roles {
            let id = group_command_for(role);
            assert!(
                listed.contains(&id),
                "{role:?} がグループ化のポップアップに無い"
            );
            expected.push(id);
        }
        let mut sorted_listed = listed.clone();
        sorted_listed.sort_unstable();
        expected.sort_unstable();
        assert_eq!(sorted_listed, expected, "各項目がちょうど 1 回ずつ並ぶ");
    }
}
