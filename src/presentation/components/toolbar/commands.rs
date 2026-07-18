//! コマンドバー（#677）に並ぶコマンドの定義と、実行可否の判定。
//!
//! 各コマンドは [`menu`](crate::presentation::components::menu) の `IDM_*` をそのまま持ち、
//! クリック時は `WM_COMMAND(IDM_*)` を親へ送るだけで既存の
//! [`CommandHandler`](crate::presentation::command_handler::CommandHandler) へ合流する。
//! メニュー・コマンドパレット（#42）と同じ経路のため、コマンドバー専用のディスパッチは無い。
//!
//! 実行可否（[`is_enabled`]）は Win32 にも `WindowState` にも依存しない純粋関数として書く。
//! UI 側は現在のペインから [`CommandContext`] を組み立てて渡すだけで、判定自体は単体テストできる。

use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;

/// コマンドバーに並ぶ 1 コマンドの定義。
pub struct CommandSpec {
    /// メニューコマンド ID。クリック時に `WM_COMMAND(id)` として送る。
    pub id: usize,
    /// ボタンに描くグリフ。オーバーフロー専用コマンドは描画しないため未使用。
    pub glyph: u16,
    /// ツールチップ／メニュー項目の表示名の i18n キー。
    pub name_key: &'static str,
    /// ツールチップに併記するショートカット表記の i18n キー。無いコマンドは `None`。
    pub accel_key: Option<&'static str>,
}

/// 帯へ直接並べるボタン。Explorer のコマンドバーに倣い、選択に対する頻出操作だけを置く。
pub const PRIMARY: &[CommandSpec] = &[
    CommandSpec {
        id: menu::IDM_EDIT_COPY,
        glyph: glyph::COPY,
        name_key: "cmd-edit-copy",
        accel_key: Some("accel-edit-copy"),
    },
    CommandSpec {
        id: menu::IDM_EDIT_MOVE,
        glyph: glyph::MOVE,
        name_key: "cmd-edit-move",
        accel_key: Some("accel-edit-move"),
    },
    CommandSpec {
        id: menu::IDM_EDIT_RENAME,
        glyph: glyph::RENAME,
        name_key: "cmd-edit-rename",
        accel_key: Some("accel-edit-rename"),
    },
    CommandSpec {
        id: menu::IDM_EDIT_DELETE,
        glyph: glyph::DELETE,
        name_key: "cmd-edit-delete",
        accel_key: Some("accel-edit-delete"),
    },
];

/// 「…」オーバーフローメニューへ収める低頻度コマンド。
pub const OVERFLOW: &[CommandSpec] = &[
    CommandSpec {
        id: menu::IDM_DIR_NEW,
        glyph: glyph::NEW_FOLDER,
        name_key: "cmd-dir-new",
        accel_key: Some("accel-dir-new"),
    },
    CommandSpec {
        id: menu::IDM_NAV_UP,
        glyph: glyph::UP,
        name_key: "cmd-nav-up",
        accel_key: Some("accel-nav-up"),
    },
    CommandSpec {
        id: menu::IDM_VIEW_GRID,
        glyph: glyph::GRID,
        name_key: "cmd-view-grid",
        accel_key: None,
    },
    CommandSpec {
        id: menu::IDM_VIEW_SHOW_HIDDEN,
        glyph: glyph::SHOW_HIDDEN,
        name_key: "cmd-view-show-hidden",
        accel_key: None,
    },
    CommandSpec {
        id: menu::IDM_EDIT_SELECT_ALL,
        glyph: glyph::MORE,
        name_key: "cmd-edit-select-all",
        accel_key: Some("accel-edit-select-all"),
    },
    CommandSpec {
        id: menu::IDM_FILE_PROPERTIES,
        glyph: glyph::MORE,
        name_key: "cmd-file-properties",
        accel_key: Some("accel-file-properties"),
    },
];

/// `id` のコマンドの表示名。ショートカットがあればメニュー用にタブ区切りで併記する
/// （Win32 のメニューは `\t` 以降を右揃えのアクセラレータ表記として描く）。
///
/// キーは実行時に決まるため、リテラルを要求する `fl!` ではなく
/// [`tr`](crate::infrastructure::i18n::tr) で解決する。
pub fn display_name(id: usize) -> String {
    use crate::infrastructure::i18n::tr;

    let Some(spec) = PRIMARY.iter().chain(OVERFLOW).find(|s| s.id == id) else {
        return String::new();
    };
    let name = tr(spec.name_key);
    match spec.accel_key {
        Some(key) => format!("{name}\t{}", tr(key)),
        None => name,
    }
}

/// 実行可否の判定に必要な、アクティブペインの状態。
///
/// 「操作対象があるか」は `Pane::get_selected_items` と同じ意味に揃える（チェック集合が空なら
/// フォーカス行が対象になる）。ここがずれるとボタンは押せるのに何も起きない／押せないのに
/// メニューからは実行できる、という不一致になる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandContext {
    /// 操作対象がある（チェック済みが 1 件以上、またはフォーカス行がある）。
    pub has_target: bool,
    /// 一覧に項目がある。
    pub has_items: bool,
    /// アクティブペインのカレントが書き込み可能（アーカイブ等の読み取り専用 FS では false）。
    pub writable: bool,
    /// 親フォルダーがある（ルートでは false）。
    pub has_parent: bool,
    /// アクティブペインのカレントが検索結果（`search://`）か（#835）。検索結果はフォルダー単位の
    /// per-folder 設定を持たず、隠しファイル表示トグルが無反応になるため、当該コマンドを無効化する。
    pub is_search: bool,
}

/// `id` のコマンドが `ctx` の状態で実行可能か。
///
/// 判定は**確実に外せる条件だけ**で行う。押せるのに何も起きないのは軽い不満で済むが、
/// 実行できるのにグレーで押せないのは機能の喪失なので、迷ったら有効にする。
///
/// そのため書き込み可否で絞るのは新規フォルダーだけにしている。移動・削除・名前の変更の
/// 対象は「フォーカスがどちらのペインにあるか」で決まり（[`CommandContext::writable`] の
/// 出どころであるアクティブペインの FS とは限らない）、ここで絞ると読み取り専用ペインを
/// 開いたままツリーのローカルノードを消す、といった正当な操作まで潰しかねない。
pub fn is_enabled(id: usize, ctx: &CommandContext) -> bool {
    match id {
        menu::IDM_EDIT_COPY
        | menu::IDM_EDIT_MOVE
        | menu::IDM_EDIT_DELETE
        | menu::IDM_EDIT_RENAME
        | menu::IDM_FILE_PROPERTIES => ctx.has_target,
        menu::IDM_DIR_NEW => ctx.writable,
        menu::IDM_NAV_UP => ctx.has_parent,
        menu::IDM_EDIT_SELECT_ALL => ctx.has_items,
        // 表示モードのトグル（#535）は選択・件数に依らず常に有効（空フォルダーでも切替可能）。
        menu::IDM_VIEW_GRID => true,
        // 隠しファイル表示のトグル（#835）も通常フォルダーでは常時有効だが、検索結果（search://）は
        // per-folder 保存を持たずトグルが無反応になるため無効化する。
        menu::IDM_VIEW_SHOW_HIDDEN => !ctx.is_search,
        // 未知の ID は無効にせず素通しする（判定漏れでボタンが死ぬより、押して no-op のほうが安全）。
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全条件が揃った状態（通常フォルダー・検索結果ではない）。個々のテストは必要な条件だけを崩す。
    fn full() -> CommandContext {
        CommandContext {
            has_target: true,
            has_items: true,
            writable: true,
            has_parent: true,
            is_search: false,
        }
    }

    #[test]
    fn target_commands_need_a_target() {
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_PROPERTIES,
        ] {
            assert!(!is_enabled(id, &ctx), "id={id} should be disabled");
        }
    }

    #[test]
    fn read_only_pane_only_blocks_new_folder() {
        // アーカイブ等の読み取り専用ペインでも、対象があるコマンドは塞がない。対象は
        // フォーカス次第（ツリーのローカルノードかもしれない）で、このペインの FS とは
        // 限らないため。カレントへ直接作る新規フォルダーだけが確実に不可能。
        let ctx = CommandContext {
            writable: false,
            ..full()
        };
        assert!(!is_enabled(menu::IDM_DIR_NEW, &ctx));

        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_PROPERTIES,
        ] {
            assert!(is_enabled(id, &ctx), "id={id} should stay enabled");
        }
    }

    #[test]
    fn new_folder_ignores_selection() {
        // 新規フォルダーは選択に依存しない（書き込み可能でありさえすればよい）。
        let ctx = CommandContext {
            has_target: false,
            has_items: false,
            ..full()
        };
        assert!(is_enabled(menu::IDM_DIR_NEW, &ctx));
    }

    #[test]
    fn up_needs_a_parent() {
        assert!(is_enabled(menu::IDM_NAV_UP, &full()));
        let ctx = CommandContext {
            has_parent: false,
            ..full()
        };
        assert!(!is_enabled(menu::IDM_NAV_UP, &ctx));
    }

    #[test]
    fn select_all_needs_items() {
        let ctx = CommandContext {
            has_items: false,
            has_target: false,
            ..full()
        };
        assert!(!is_enabled(menu::IDM_EDIT_SELECT_ALL, &ctx));
        assert!(is_enabled(menu::IDM_EDIT_SELECT_ALL, &full()));
    }

    #[test]
    fn empty_context_disables_every_context_dependent_command() {
        // 表示モードのトグル（#535）・隠しファイル表示のトグル（#835）は状態に依らず常時有効なので
        // 対象外。それ以外の対象/件数/書込/親フォルダー依存コマンドは、空コンテキストではすべて無効になる。
        let ctx = CommandContext::default();
        for spec in PRIMARY.iter().chain(OVERFLOW.iter()) {
            if spec.id == menu::IDM_VIEW_GRID || spec.id == menu::IDM_VIEW_SHOW_HIDDEN {
                continue;
            }
            assert!(
                !is_enabled(spec.id, &ctx),
                "{} should be disabled on an empty context",
                spec.name_key
            );
        }
    }

    #[test]
    fn view_grid_toggle_is_always_enabled() {
        // 空フォルダー（コンテキスト空）でもグリッド/詳細の切替は可能。
        assert!(is_enabled(menu::IDM_VIEW_GRID, &CommandContext::default()));
    }

    #[test]
    fn show_hidden_toggle_enabled_except_in_search() {
        // 通常フォルダー（空でも）では有効。
        assert!(is_enabled(
            menu::IDM_VIEW_SHOW_HIDDEN,
            &CommandContext::default()
        ));
        // 検索結果（search://）では per-folder 保存が無くトグルが無反応のため無効化する（#835）。
        let search = CommandContext {
            is_search: true,
            ..full()
        };
        assert!(!is_enabled(menu::IDM_VIEW_SHOW_HIDDEN, &search));
        // グリッド切替は検索結果でも有効のまま。
        assert!(is_enabled(menu::IDM_VIEW_GRID, &search));
    }

    #[test]
    fn unknown_id_stays_enabled() {
        assert!(is_enabled(usize::MAX, &CommandContext::default()));
    }
}
