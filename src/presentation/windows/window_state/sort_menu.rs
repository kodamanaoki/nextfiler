//! 並べ替えの基準と昇降を選ぶポップアップ（#1480）。
//!
//! 表示メニューの「並べ替え」（`IDM_VIEW_SORT_MENU`）とコマンドパレットの `sort-menu` から開く。
//! 基準 5 つ（名前・サイズ・更新日時・作成日時・種類）と昇降 2 つを、今の並びにチェックを付けて
//! 並べる。候補をメニューバーへ平置きすると表示メニューが伸びるので、文字コード指定（#1361）と
//! 同じく選ぶと開くポップアップへ載せてある。メタデータ（#1385）の 6 基準（撮影日時・画像サイズ・
//! タイトル・アーティスト・アルバム・ページ数）はサブメニュー「メタデータ」に入れる（#2571）。平置きすると
//! 番号付きラベル（`numbered_label`）の `&1`〜`&9` が足りなくなるため。末尾には多段ソート（#1462）の
//! サブメニュー「次の基準で並べ替え」（副キーの 5 基準＋メタデータのサブメニュー＋区切り＋解除）が付く。
//! 副キーに含まれる基準にチェックが付く。
//!
//! # 選んだ項目は既存のディスパッチへ合流する
//!
//! ここではソートを適用しない。選ばれたコマンド id は [`popup_host::forward_as_command`] で
//! `WM_COMMAND` として投函し、メニューバー・パレット・`[keybindings]` と同じ
//! `command_handler/view.rs` の `IDM_VIEW_SORT_*` の腕（→ `ViewSettingsController::request_sort`、
//! 列ヘッダーと共通）へ流す。経路を増やさないための選択。
//!
//! # 借用の区間割り（#1725）
//!
//! 開くのはコマンドの投函先（`AppMessage::ShowPopupMenu`）で、[`popup_host::with_state`] が
//! メニューのモーダルループを跨いで借用を「開く前 / メニュー中 / 閉じた後」に割る。メニューの
//! 組み立ては開く前の区間で現在のソートを値で読んで行い、閉じた後の区間は投函だけをする。

use super::popup_host::{self, PopupRequest};
use super::{ViewSettingsController, WindowState};
use crate::application::item_model::SortSpec;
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
        /// 投函するコマンド id（`IDM_VIEW_SORT_*`）。
        id: usize,
        /// ラベルの i18n キー（コマンドレジストリの `name_key`）。
        label_key: &'static str,
        /// 今の並びがこの項目か。
        checked: bool,
    },
    /// 区切り線。
    Separator,
    /// サブメニュー（#2571 の「メタデータ」、#1462 の「次の基準で並べ替え」）。中の行の番号は 1 から振り直す。
    Submenu {
        /// 見出しの i18n キー。
        label_key: &'static str,
        entries: Vec<Entry>,
    },
}

/// 並びの表の 1 要素。
enum Slot {
    /// コマンド id（`IDM_VIEW_SORT_*`）の項目。
    Item(usize),
    /// 区切り線。
    Separator,
    /// サブメニュー（見出しの i18n キー, 中の並び）。
    Submenu(&'static str, &'static [Slot]),
}

/// メタデータの基準（`MetadataField::ALL` の順＝列の順）。
const METADATA_LAYOUT: [Slot; 6] = [
    Slot::Item(menu::IDM_VIEW_SORT_DATE_TAKEN),
    Slot::Item(menu::IDM_VIEW_SORT_DIMENSIONS),
    Slot::Item(menu::IDM_VIEW_SORT_TITLE),
    Slot::Item(menu::IDM_VIEW_SORT_ARTIST),
    Slot::Item(menu::IDM_VIEW_SORT_ALBUM),
    Slot::Item(menu::IDM_VIEW_SORT_PAGES),
];

/// メタデータの副キー（`MetadataField::ALL` の順）。
const THEN_METADATA_LAYOUT: [Slot; 6] = [
    Slot::Item(menu::IDM_VIEW_SORT_THEN_DATE_TAKEN),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_DIMENSIONS),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_TITLE),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_ARTIST),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_ALBUM),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_PAGES),
];

/// 並びの順（5 基準 → メタデータのサブメニュー → 区切り → 昇降）。
const LAYOUT: [Slot; 9] = [
    Slot::Item(menu::IDM_VIEW_SORT_NAME),
    Slot::Item(menu::IDM_VIEW_SORT_SIZE),
    Slot::Item(menu::IDM_VIEW_SORT_MODIFIED),
    Slot::Item(menu::IDM_VIEW_SORT_CREATED),
    Slot::Item(menu::IDM_VIEW_SORT_TYPE),
    Slot::Submenu("sort-menu-metadata", &METADATA_LAYOUT),
    Slot::Separator,
    Slot::Item(menu::IDM_VIEW_SORT_ASCENDING),
    Slot::Item(menu::IDM_VIEW_SORT_DESCENDING),
];

/// 副キーのサブメニューの並び（5 基準 → メタデータのサブメニュー → 区切り → 解除）。
const THEN_LAYOUT: [Slot; 8] = [
    Slot::Item(menu::IDM_VIEW_SORT_THEN_NAME),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_SIZE),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_MODIFIED),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_CREATED),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_TYPE),
    Slot::Submenu("sort-menu-metadata", &THEN_METADATA_LAYOUT),
    Slot::Separator,
    Slot::Item(menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
];

/// `layout` を、`ctx` に対するコマンドレジストリの `checked` 述語でチェックを決めた行へ展開する。
/// サブメニューは再帰で展開する。
fn layout_entries(layout: &[Slot], ctx: &CommandContext) -> Vec<Entry> {
    layout
        .iter()
        .filter_map(|slot| match slot {
            Slot::Separator => Some(Entry::Separator),
            Slot::Item(id) => {
                let command = command_registry::by_id(*id)?;
                Some(Entry::Item {
                    id: *id,
                    label_key: command.name_key,
                    checked: command.checked.is_some_and(|f| f(ctx)),
                })
            }
            Slot::Submenu(label_key, inner) => Some(Entry::Submenu {
                label_key,
                entries: layout_entries(inner, ctx),
            }),
        })
        .collect()
}

/// 今のソート（`None` はビュー未初期化）からポップアップの行を組む。
///
/// チェックは、メニュー / パレットの表示と食い違わないよう、コマンドレジストリの `checked`
/// 述語をそのまま呼んで決める（比較規則を 2 か所に持たない）。
fn entries(sort: Option<SortSpec>) -> Vec<Entry> {
    let ctx = CommandContext {
        sort,
        ..Default::default()
    };
    let mut rows = layout_entries(&LAYOUT, &ctx);
    // 多段ソート（#1462）。基準・昇降の後に区切りを挟んでサブメニューを置く。
    rows.push(Entry::Separator);
    rows.push(Entry::Submenu {
        label_key: "sort-menu-then",
        entries: layout_entries(&THEN_LAYOUT, &ctx),
    });
    rows
}

/// `rows` を `builder` へ積む。番号は区切りを除いた通し番号で、サブメニューの中は 1 から振り直す。
/// サブメニューの見た目は親のスタイルが使われる（`MenuBuilder::add_submenu`）。
fn append_entries(mut builder: MenuBuilder, rows: Vec<Entry>) -> Option<MenuBuilder> {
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
            Entry::Submenu { label_key, entries } => {
                let label = numbered_label(number, &crate::infrastructure::i18n::tr(label_key));
                let sub = append_entries(MenuBuilder::new_popup().ok()?, entries)?;
                builder = builder.add_submenu(sub, &label);
                number += 1;
            }
        }
    }
    Some(builder)
}

/// 並べ替えのポップアップを開く。選ばれた項目は `WM_COMMAND` として投函する。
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
                let sort = ViewSettingsController::current_sort(state);
                let Some(builder) = build_menu(state, sort) else {
                    log::warn!("並べ替えのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor))
            },
            |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
        );
    }
}

/// 行をポップアップへ積む。番号は区切りを除いた通し番号。
fn build_menu(state: &WindowState, sort: Option<SortSpec>) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    append_entries(builder, entries(sort))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::SortRole;

    use crate::domain::item_metadata::MetadataField;

    const ALL_ROLES: [SortRole; 11] = [
        SortRole::Name,
        SortRole::Size,
        SortRole::ModifiedTime,
        SortRole::CreatedTime,
        SortRole::Type,
        SortRole::Metadata(MetadataField::DateTaken),
        SortRole::Metadata(MetadataField::Dimensions),
        SortRole::Metadata(MetadataField::Title),
        SortRole::Metadata(MetadataField::Artist),
        SortRole::Metadata(MetadataField::Album),
        SortRole::Metadata(MetadataField::PageCount),
    ];

    /// 直下の項目だけ（サブメニューの中は見ない）。
    fn top_items(entries: &[Entry]) -> Vec<(usize, bool)> {
        entries
            .iter()
            .filter_map(|e| match e {
                Entry::Item { id, checked, .. } => Some((*id, *checked)),
                Entry::Separator | Entry::Submenu { .. } => None,
            })
            .collect()
    }

    /// サブメニューの中も再帰で集めた全項目。
    fn items(entries: &[Entry]) -> Vec<(usize, bool)> {
        entries
            .iter()
            .flat_map(|e| match e {
                Entry::Item { id, checked, .. } => vec![(*id, *checked)],
                Entry::Separator => Vec::new(),
                Entry::Submenu { entries, .. } => items(entries),
            })
            .collect()
    }

    /// `entries` 直下のサブメニュー（見出しキーで引く）。
    fn submenu_of(entries: &[Entry], key: &str) -> Vec<Entry> {
        entries
            .iter()
            .find_map(|e| match e {
                Entry::Submenu { label_key, entries } if *label_key == key => Some(entries.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("サブメニュー {key} がある"))
    }

    /// (サイズ, 降順) なら「サイズ」と「降順」だけにチェックが付く。
    #[test]
    fn entries_check_the_current_role_and_direction() {
        let checked: Vec<usize> = items(&entries(Some(SortSpec::single(SortRole::Size, true))))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![menu::IDM_VIEW_SORT_SIZE, menu::IDM_VIEW_SORT_DESCENDING]
        );
    }

    /// ビュー未初期化（`None`）ではどの項目にもチェックを付けない。
    #[test]
    fn entries_are_unchecked_without_a_view() {
        assert!(items(&entries(None)).iter().all(|(_, checked)| !*checked));
    }

    /// 全基準 × 昇降で、チェックはレジストリの `checked` 述語（メニュー / パレットの表示）と一致する。
    #[test]
    fn entries_match_the_registry_check_predicates() {
        for role in ALL_ROLES {
            for descending in [false, true] {
                let sort = Some(SortSpec::single(role, descending));
                let ctx = CommandContext {
                    sort,
                    ..Default::default()
                };
                for (id, checked) in items(&entries(sort)) {
                    if id == menu::IDM_VIEW_SORT_CLEAR_SECONDARY {
                        // 解除は動詞でありチェック状態を持たない。
                        continue;
                    }
                    let predicate = command_registry::by_id(id)
                        .and_then(|c| c.checked)
                        .expect("並べ替えの項目は checked 述語を持つ");
                    assert_eq!(
                        checked,
                        predicate(&ctx),
                        "{role:?} descending={descending} id={id}"
                    );
                }
            }
        }
    }

    /// トップ側の 13 のラジオ項目（メタデータのサブメニュー内を含む。副キーのサブメニューは除く）が
    /// ちょうど 1 回ずつ並び、メタデータと昇降の間、昇降とサブメニューの間に区切りが入る。
    #[test]
    fn entries_list_every_sort_radio_once() {
        let listed = entries(None);
        let mut top = top_items(&listed);
        top.extend(items(&submenu_of(&listed, "sort-menu-metadata")));
        let mut ids: Vec<usize> = top.into_iter().map(|(id, _)| id).collect();
        ids.sort_unstable();
        let mut expected = vec![
            menu::IDM_VIEW_SORT_DATE_TAKEN,
            menu::IDM_VIEW_SORT_DIMENSIONS,
            menu::IDM_VIEW_SORT_TITLE,
            menu::IDM_VIEW_SORT_ARTIST,
            menu::IDM_VIEW_SORT_ALBUM,
            menu::IDM_VIEW_SORT_PAGES,
            menu::IDM_VIEW_SORT_NAME,
            menu::IDM_VIEW_SORT_SIZE,
            menu::IDM_VIEW_SORT_MODIFIED,
            menu::IDM_VIEW_SORT_CREATED,
            menu::IDM_VIEW_SORT_TYPE,
            menu::IDM_VIEW_SORT_ASCENDING,
            menu::IDM_VIEW_SORT_DESCENDING,
        ];
        expected.sort_unstable();
        assert_eq!(ids, expected);
        assert_eq!(
            listed.iter().filter(|e| **e == Entry::Separator).count(),
            2,
            "メタデータと昇降の間、昇降とサブメニューの間"
        );
    }

    /// メタデータのサブメニューは 6 フィールドが列の順（`MetadataField::ALL`）で並ぶ。
    #[test]
    fn metadata_submenu_lists_six_fields_in_column_order() {
        let ids: Vec<usize> = top_items(&submenu_of(&entries(None), "sort-menu-metadata"))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let expected: Vec<usize> = MetadataField::ALL
            .iter()
            .map(|f| match f {
                MetadataField::DateTaken => menu::IDM_VIEW_SORT_DATE_TAKEN,
                MetadataField::Dimensions => menu::IDM_VIEW_SORT_DIMENSIONS,
                MetadataField::Title => menu::IDM_VIEW_SORT_TITLE,
                MetadataField::Artist => menu::IDM_VIEW_SORT_ARTIST,
                MetadataField::Album => menu::IDM_VIEW_SORT_ALBUM,
                MetadataField::PageCount => menu::IDM_VIEW_SORT_PAGES,
            })
            .collect();
        assert_eq!(ids, expected);
    }

    /// トップの番号付き行（項目とサブメニュー）は 9 以下。10 行目以降は `numbered_label` が
    /// 番号を付けないので、キーボードで選べなくなる。
    #[test]
    fn top_level_numbered_rows_fit_in_nine() {
        let numbered = entries(None)
            .iter()
            .filter(|e| !matches!(e, Entry::Separator))
            .count();
        assert!(numbered <= 9, "番号付き行が {numbered} 行ある");
    }

    /// 「次の基準で並べ替え」サブメニューの行（取り出せなければ失敗）。
    fn then_rows(sort: Option<SortSpec>) -> Vec<Entry> {
        submenu_of(&entries(sort), "sort-menu-then")
    }

    /// サブメニューは 5 基準 → メタデータのサブメニュー（6 件）→ 区切り → 解除の順で、
    /// トップ側には「メタデータ」と「次の基準」の 2 つだけ載る。
    #[test]
    fn then_submenu_lists_five_roles_separator_and_clear() {
        let rows = then_rows(None);
        let ids: Vec<Option<usize>> = rows
            .iter()
            .filter(|e| !matches!(e, Entry::Submenu { .. }))
            .map(|e| match e {
                Entry::Item { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        let then_meta: Vec<usize> = items(&submenu_of(&rows, "sort-menu-metadata"))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            then_meta,
            vec![
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
                menu::IDM_VIEW_SORT_THEN_TITLE,
                menu::IDM_VIEW_SORT_THEN_ARTIST,
                menu::IDM_VIEW_SORT_THEN_ALBUM,
                menu::IDM_VIEW_SORT_THEN_PAGES,
            ]
        );
        assert!(
            matches!(rows.get(5), Some(Entry::Submenu { .. })),
            "5 基準の次がメタデータのサブメニュー"
        );
        assert_eq!(
            ids,
            vec![
                Some(menu::IDM_VIEW_SORT_THEN_NAME),
                Some(menu::IDM_VIEW_SORT_THEN_SIZE),
                Some(menu::IDM_VIEW_SORT_THEN_MODIFIED),
                Some(menu::IDM_VIEW_SORT_THEN_CREATED),
                Some(menu::IDM_VIEW_SORT_THEN_TYPE),
                None,
                Some(menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
            ]
        );
        let submenus = entries(None)
            .iter()
            .filter(|e| matches!(e, Entry::Submenu { .. }))
            .count();
        assert_eq!(submenus, 2, "メタデータと次の基準");
    }

    /// 副キーに含まれる基準だけがチェックされ、主キーの基準・既存 7 項目のチェックは変わらない。
    #[test]
    fn then_submenu_checks_only_secondary_roles() {
        let spec = SortSpec::single(SortRole::Type, true)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::ModifiedTime);
        let checked: Vec<usize> = items(&then_rows(Some(spec)))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![
                menu::IDM_VIEW_SORT_THEN_SIZE,
                menu::IDM_VIEW_SORT_THEN_MODIFIED
            ],
            "主キー（種類）は副キーのチェックに出ない"
        );
        let top: Vec<usize> = top_items(&entries(Some(spec)))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            top,
            vec![menu::IDM_VIEW_SORT_TYPE, menu::IDM_VIEW_SORT_DESCENDING],
            "既存 7 項目のチェックは主キーだけで決まる"
        );
    }

    /// 副キーがメタデータのとき、チェックはメタデータのサブメニューの中に出る。
    #[test]
    fn then_submenu_checks_metadata_secondary_inside_its_submenu() {
        let spec = SortSpec::single(SortRole::Name, false)
            .toggled_secondary(SortRole::Metadata(MetadataField::Artist));
        let rows = then_rows(Some(spec));
        assert!(
            top_items(&rows).iter().all(|(_, c)| !*c),
            "直下の基本 5 基準にはチェックが付かない"
        );
        let checked: Vec<usize> = items(&submenu_of(&rows, "sort-menu-metadata"))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(checked, vec![menu::IDM_VIEW_SORT_THEN_ARTIST]);
    }
}
