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

/// 帯へ直接並べるボタン。Explorer のコマンドバーに倣い、選択に対する頻出操作だけを置く。
pub const PRIMARY: &[usize] = &[
    menu::IDM_EDIT_COPY,
    menu::IDM_EDIT_MOVE,
    menu::IDM_EDIT_RENAME,
    menu::IDM_EDIT_DELETE,
];

/// 「…」オーバーフローメニューへ収める低頻度コマンド。
pub const OVERFLOW: &[usize] = &[
    menu::IDM_DIR_NEW,
    menu::IDM_NAV_UP,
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
