//! コマンドバー（#677）に並ぶコマンドの**レイアウト**（帯へ直接置く主ボタンと、「…」
//! オーバーフローへ収める低頻度コマンドの並び）。
//!
//! コマンドのメタデータ（表示名・glyph・ショートカット表記）と有効条件は
//! [`command_registry`](crate::presentation::command_registry) が単一ソースとして持つ（#876）。
//! ここは id の並びだけを宣言し、実体はレジストリを引く。
//!
//! 各コマンドは [`menu`](crate::presentation::components::menu) の `IDM_*` をそのまま持ち、
//! クリック時は `WM_COMMAND(IDM_*)` を親へ送るだけで既存の
//! [`CommandHandler`](crate::presentation::command_handler::CommandHandler) へ合流する。
//! メニュー・コマンドパレット（#42）と同じ経路のため、コマンドバー専用のディスパッチは無い。

use crate::presentation::command_registry;
use crate::presentation::components::menu;

pub use crate::presentation::command_registry::CommandContext;

/// 帯へ直接並べるボタン。Explorer のコマンドバーに倣い、先頭にナビゲーション群
/// （戻る / 進む / 上へ、#1038）を置き、続けて選択に対する頻出操作を並べる。
pub const PRIMARY: &[usize] = &[
    menu::IDM_NAV_BACK,
    menu::IDM_NAV_FORWARD,
    menu::IDM_NAV_UP,
    menu::IDM_EDIT_COPY,
    menu::IDM_EDIT_MOVE,
    menu::IDM_EDIT_RENAME,
    menu::IDM_EDIT_DELETE,
];

/// [`PRIMARY`] のうち、**直前に区切り線を入れる**位置（インデックス）。性質の違う群の境目を
/// 視覚的に分ける（#1038）。先頭（0）は左に群が無いため指定しても無視される。
///
/// ここに書けるのは「主ボタン群の内側」の区切りだけで、主ボタン群と「…」の間の 1 本は
/// レイアウト上必ず引かれる（[`Toolbar::recompute_layout`](super::Toolbar::recompute_layout)）。
pub const PRIMARY_GROUP_BREAKS: &[usize] = &[3];

/// 「…」オーバーフローメニューへ収める低頻度コマンド。
pub const OVERFLOW: &[usize] = &[
    menu::IDM_DIR_NEW,
    menu::IDM_VIEW_GRID,
    menu::IDM_VIEW_SHOW_HIDDEN,
    menu::IDM_EDIT_SELECT_ALL,
    menu::IDM_FILE_PROPERTIES,
];

/// `id` のコマンドが `ctx` の文脈で実行可能か。判定は
/// [`command_registry::enabled`](crate::presentation::command_registry::enabled) に委譲する。
pub fn is_enabled(id: usize, ctx: &CommandContext) -> bool {
    command_registry::enabled(id, ctx)
}

/// `id` のコマンドの表示名（メニュー用にショートカットをタブ区切りで併記）。
/// [`command_registry::display_name`](crate::presentation::command_registry::display_name) に委譲する。
pub fn display_name(id: usize) -> String {
    command_registry::display_name(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 帯へ並ぶコマンドはレジストリに glyph を持つこと。
    ///
    /// 欠けても `rebuild_icons` が「…」グリフへ黙ってフォールバックするため、実行しないと
    /// 気付けない（全ボタンが同じ「…」の絵になる）。宣言時点で落とす。
    #[test]
    fn every_primary_command_has_a_glyph() {
        for &id in PRIMARY {
            let c = command_registry::by_id(id)
                .unwrap_or_else(|| panic!("主ボタン id={id} がレジストリに無い"));
            assert!(c.glyph.is_some(), "主ボタン {} は glyph を持つ", c.name_key);
        }
    }

    /// 「…」に載るコマンドはレジストリにあり、メニューへ出せる表示名を持つこと。
    #[test]
    fn every_overflow_command_has_a_display_name() {
        for &id in OVERFLOW {
            assert!(
                command_registry::by_id(id).is_some(),
                "オーバーフロー id={id} がレジストリに無い"
            );
            assert!(
                !display_name(id).is_empty(),
                "オーバーフロー id={id} の表示名が空"
            );
        }
    }

    /// 同じコマンドを帯と「…」の両方へ出さないこと。#1038 で `IDM_NAV_UP` を
    /// `OVERFLOW` から `PRIMARY` へ移したときのような取り残しを防ぐ。
    #[test]
    fn primary_and_overflow_do_not_overlap() {
        for &id in PRIMARY {
            assert!(
                !OVERFLOW.contains(&id),
                "id={id} が PRIMARY と OVERFLOW の両方に載っている"
            );
        }
    }

    /// 同じリスト内で同じコマンドを 2 度並べないこと。
    #[test]
    fn each_list_has_no_duplicates() {
        for list in [PRIMARY, OVERFLOW] {
            let mut seen = std::collections::HashSet::new();
            for &id in list {
                assert!(seen.insert(id), "id={id} が同じリストに重複掲載されている");
            }
        }
    }

    /// 区切り線の位置は主ボタンの範囲内で、群の境目として意味を持つこと（先頭・末尾の外は不可）。
    #[test]
    fn group_breaks_point_inside_the_primary_list() {
        for &i in PRIMARY_GROUP_BREAKS {
            assert!(
                i > 0 && i < PRIMARY.len(),
                "区切り位置 {i} は 1..{} の範囲",
                PRIMARY.len()
            );
        }
    }

    /// ナビゲーション群（戻る / 進む / 上へ）が帯の先頭に、その直後に区切り線が来ること（#1038）。
    #[test]
    fn navigation_group_leads_the_bar() {
        assert_eq!(
            &PRIMARY[..3],
            &[menu::IDM_NAV_BACK, menu::IDM_NAV_FORWARD, menu::IDM_NAV_UP]
        );
        assert!(
            PRIMARY_GROUP_BREAKS.contains(&3),
            "ナビ群とファイル操作群の間に区切り線を入れる"
        );
    }
}
