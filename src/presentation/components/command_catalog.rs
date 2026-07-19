//! コマンドパレット（#42）のコマンドカタログとファジー照合。
//!
//! Omnibar の `Command` モード（#644 の将来モード）から参照する。各エントリはメニュー相当の
//! コマンドで、`id` は [`menu`](crate::presentation::components::menu) の `IDM_*`。実行はカタログ側では
//! 行わず、呼び出し元が `WM_COMMAND(id)` をメインウィンドウへ送るだけで既存の
//! [`CommandHandler`](crate::presentation::command_handler::CommandHandler) の5段ディスパッチへ合流する。
//!
//! カタログには「`command_handler` が `WM_COMMAND` で実際に処理する `IDM_*`」だけを載せる。
//! メニュー登録のみで未配線の項目（`IDM_HELP_ABOUT` / `IDM_EDIT_SELECT_ALL` 等）は載せない
//! （パレットから選んでも no-op になるため）。

use crate::presentation::components::menu;

/// パレットに並ぶ 1 コマンドのメタデータ。
pub struct CommandEntry {
    /// メニューコマンド ID（`menu::IDM_*`）。実行時に `WM_COMMAND(id)` として送る。
    pub id: usize,
    /// 表示名の i18n キー（`cmd-*`）。
    pub name_key: &'static str,
    /// 検索用エイリアス（英語キーワード）。表示名が日本語でも IME なしで絞り込めるよう、照合は
    /// 「表示名 + このエイリアス群」の最大スコアで行う（[`best_score`]）。小文字で持つ。
    /// 先頭要素はドロップダウンに併記する「代表単語」も兼ねるため、最も入力ヒントになる語を置く。
    pub aliases: &'static [&'static str],
}

/// パレットに表示するコマンド一覧（メニュー相当・`WM_COMMAND` 配線済みのみ）。
pub const COMMANDS: &[CommandEntry] = &[
    // ファイル/ナビゲーション
    CommandEntry {
        id: menu::IDM_FILE_OPEN,
        name_key: "cmd-file-open",
        aliases: &["open"],
    },
    CommandEntry {
        id: menu::IDM_FILE_PROPERTIES,
        name_key: "cmd-file-properties",
        aliases: &["properties", "property", "prop"],
    },
    CommandEntry {
        id: menu::IDM_NAV_UP,
        name_key: "cmd-nav-up",
        aliases: &["up", "parent", "back"],
    },
    CommandEntry {
        id: menu::IDM_FILE_EXIT,
        name_key: "cmd-file-exit",
        aliases: &["exit", "quit"],
    },
    // 編集
    CommandEntry {
        id: menu::IDM_EDIT_COPY,
        name_key: "cmd-edit-copy",
        aliases: &["copy", "cp"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_MOVE,
        name_key: "cmd-edit-move",
        aliases: &["move", "mv", "cut"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_DELETE,
        name_key: "cmd-edit-delete",
        aliases: &["delete", "del", "remove"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_RENAME,
        name_key: "cmd-edit-rename",
        aliases: &["rename", "ren"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_RESTORE,
        name_key: "cmd-edit-restore",
        aliases: &["restore"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_UNDO,
        name_key: "cmd-edit-undo",
        aliases: &["undo"],
    },
    CommandEntry {
        id: menu::IDM_EDIT_REDO,
        name_key: "cmd-edit-redo",
        aliases: &["redo"],
    },
    // ディレクトリ
    CommandEntry {
        id: menu::IDM_DIR_NEW,
        name_key: "cmd-dir-new",
        aliases: &["newfolder", "mkdir", "newdir", "folder"],
    },
    CommandEntry {
        id: menu::IDM_TOGGLE_REGISTERED_FOLDER,
        name_key: "cmd-register-folder",
        aliases: &["register", "bookmark", "favorite"],
    },
    CommandEntry {
        id: menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
        name_key: "cmd-show-registered-folders",
        aliases: &["registered", "folders", "bookmarks"],
    },
    // 表示
    CommandEntry {
        id: menu::IDM_VIEW_REFRESH,
        name_key: "cmd-view-refresh",
        aliases: &["refresh", "reload", "update"],
    },
    CommandEntry {
        id: menu::IDM_OMNIBAR_SEARCH,
        name_key: "cmd-search",
        aliases: &["search", "find"],
    },
    CommandEntry {
        id: menu::IDM_VIEW_TREE,
        name_key: "cmd-view-tree",
        aliases: &["tree", "treeview"],
    },
    CommandEntry {
        id: menu::IDM_VIEW_GRID,
        name_key: "cmd-view-grid",
        aliases: &["grid", "icons", "thumbnails", "gallery"],
    },
    CommandEntry {
        id: menu::IDM_VIEW_SHOW_HIDDEN,
        name_key: "cmd-view-show-hidden",
        aliases: &["hidden", "dotfiles", "showhidden"],
    },
    CommandEntry {
        id: menu::IDM_VIEW_PREVIEW,
        name_key: "cmd-view-preview",
        aliases: &["preview", "pane", "peek"],
    },
    // 設定
    CommandEntry {
        id: menu::IDM_SETTINGS_OPEN,
        name_key: "cmd-settings-open",
        aliases: &["settings", "config", "preferences", "options"],
    },
    // ネットワーク/クラウド（先頭エイリアス＝表示名に含まれない情報的な代表語を置く）
    CommandEntry {
        id: menu::IDM_NET_SMB_CONNECT,
        name_key: "cmd-smb-connect",
        aliases: &["connect", "smb", "network"],
    },
    CommandEntry {
        id: menu::IDM_NET_SMB_CONNECTIONS,
        name_key: "cmd-smb-connections",
        aliases: &["connections", "smb", "network"],
    },
    CommandEntry {
        id: menu::IDM_NET_M365_LOGIN,
        name_key: "cmd-m365-login",
        aliases: &["login", "microsoft", "m365", "365", "office", "signin"],
    },
    CommandEntry {
        id: menu::IDM_NET_M365_LOGOUT,
        name_key: "cmd-m365-logout",
        aliases: &["logout", "microsoft", "m365", "365", "office", "signout"],
    },
    CommandEntry {
        id: menu::IDM_NET_ODP_LOGIN,
        name_key: "cmd-onedrive-login",
        aliases: &["login", "onedrive", "signin"],
    },
    CommandEntry {
        id: menu::IDM_NET_ODP_LOGOUT,
        name_key: "cmd-onedrive-logout",
        aliases: &["logout", "onedrive", "signout"],
    },
    CommandEntry {
        id: menu::IDM_NET_GD_LOGIN,
        name_key: "cmd-google-drive-login",
        aliases: &["login", "google", "drive", "gdrive", "signin"],
    },
    CommandEntry {
        id: menu::IDM_NET_GD_LOGOUT,
        name_key: "cmd-google-drive-logout",
        aliases: &["logout", "google", "drive", "gdrive", "signout"],
    },
    CommandEntry {
        id: menu::IDM_NET_DROPBOX_LOGIN,
        name_key: "cmd-dropbox-login",
        aliases: &["login", "dropbox", "signin"],
    },
    CommandEntry {
        id: menu::IDM_NET_DROPBOX_LOGOUT,
        name_key: "cmd-dropbox-logout",
        aliases: &["logout", "dropbox", "signout"],
    },
    CommandEntry {
        id: menu::IDM_NET_BOX_LOGIN,
        name_key: "cmd-box-login",
        aliases: &["login", "box", "signin"],
    },
    CommandEntry {
        id: menu::IDM_NET_BOX_LOGOUT,
        name_key: "cmd-box-logout",
        aliases: &["logout", "box", "signout"],
    },
    CommandEntry {
        id: menu::IDM_CLOUD_MANAGE,
        name_key: "cmd-cloud-manage",
        aliases: &["cloud", "manage", "connections"],
    },
];

/// ファジー照合スコア。大きいほど良い一致。非マッチは `None`。
///
/// 優先度は「前方一致 > 部分一致 > 部分列（ファジー）」。同種内では対象が短い/一致位置が早い
/// ものを高く評価する。空クエリは全件一致（`Some(0)`）。大文字小文字は無視する。
pub fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = target.to_lowercase();
    let t_len = t.chars().count() as i32;

    if t.starts_with(&q) {
        // 前方一致: 最優先。対象が短いほど高い。
        return Some(3000 - t_len);
    }
    if let Some(byte_pos) = t.find(&q) {
        // 部分一致: 一致位置が早い/対象が短いほど高い。
        let char_pos = t[..byte_pos].chars().count() as i32;
        return Some(2000 - char_pos - t_len);
    }
    if is_subsequence(&q, &t) {
        // 部分列（ファジー）: 対象が短いほど高い。
        return Some(1000 - t_len);
    }
    None
}

/// ドロップダウンに併記する「代表単語」。先頭エイリアスが**全コマンドで一意**（その語を持つ
/// コマンドがこの 1 つだけ）のときだけ返す。`login`/`logout` のように複数コマンドで重複する語は、
/// 打っても唯一に絞れず併記が識別に役立たないため `None`（併記しない）。
pub fn representative(entry: &CommandEntry) -> Option<&'static str> {
    let rep = *entry.aliases.first()?;
    let count = COMMANDS.iter().filter(|c| c.aliases.contains(&rep)).count();
    (count == 1).then_some(rep)
}

/// 表示名とエイリアス群のうち、最も良い（最大の）ファジースコアを返す。非マッチは `None`。
/// 表示名が日本語でも、英語エイリアスで IME なしに絞り込めるようにするため。
pub fn best_score(query: &str, name: &str, aliases: &[&str]) -> Option<i32> {
    let mut best = fuzzy_score(query, name);
    for a in aliases {
        if let Some(s) = fuzzy_score(query, a) {
            best = Some(best.map_or(s, |b| b.max(s)));
        }
    }
    best
}

/// `q` の文字が `t` に順序を保って（連続でなくても）すべて現れるか。
fn is_subsequence(q: &str, t: &str) -> bool {
    let mut tc = t.chars();
    for qc in q.chars() {
        if !tc.any(|c| c == qc) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_non_empty_and_has_keys() {
        assert!(!COMMANDS.is_empty());
        for c in COMMANDS {
            assert!(c.id > 0, "id must be a valid IDM_*");
            assert!(
                c.name_key.starts_with("cmd-"),
                "name_key must be a cmd-* key"
            );
        }
    }

    #[test]
    fn catalog_ids_are_unique() {
        let mut ids: Vec<usize> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        let len = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), len, "コマンド ID は重複しない");
    }

    #[test]
    fn empty_query_matches_all() {
        assert_eq!(fuzzy_score("", "コピー"), Some(0));
    }

    #[test]
    fn no_match_returns_none() {
        assert_eq!(fuzzy_score("xyz", "コピー"), None);
    }

    #[test]
    fn prefix_beats_substring_beats_subsequence() {
        // 前方一致 > 部分一致 > 部分列 の順にスコアが高い。
        let prefix = fuzzy_score("set", "settings").unwrap();
        let substring = fuzzy_score("tin", "settings").unwrap();
        let subseq = fuzzy_score("stg", "settings").unwrap();
        assert!(
            prefix > substring,
            "prefix({prefix}) > substring({substring})"
        );
        assert!(
            substring > subseq,
            "substring({substring}) > subsequence({subseq})"
        );
    }

    #[test]
    fn shorter_target_scores_higher_on_prefix() {
        let short = fuzzy_score("co", "copy").unwrap();
        let long = fuzzy_score("co", "copy files here").unwrap();
        assert!(short > long);
    }

    #[test]
    fn case_insensitive() {
        assert!(fuzzy_score("COPY", "copy").is_some());
        assert!(fuzzy_score("copy", "COPY").is_some());
    }

    #[test]
    fn best_score_matches_via_alias() {
        // 表示名が日本語でも、英語エイリアスで一致する。
        assert!(best_score("copy", "コピー", &["copy", "cp"]).is_some());
        assert!(best_score("config", "設定", &["settings", "config"]).is_some());
        // 名前・エイリアスどちらにも無ければ None。
        assert_eq!(best_score("zzz", "コピー", &["copy", "cp"]), None);
    }

    #[test]
    fn best_score_takes_the_maximum() {
        // 名前一致（部分列）よりエイリアスの前方一致が高いなら、そちらを採用する。
        let name = "設定";
        let aliases = ["settings"];
        let via_alias = best_score("set", name, &aliases).unwrap();
        let alias_prefix = fuzzy_score("set", "settings").unwrap();
        assert_eq!(via_alias, alias_prefix);
    }

    #[test]
    fn representative_is_shown_only_when_globally_unique() {
        // 一意な語は代表として表示される。
        let copy = COMMANDS
            .iter()
            .find(|c| c.name_key == "cmd-edit-copy")
            .unwrap();
        assert_eq!(representative(copy), Some("copy"));
        // login/logout は複数コマンドで重複するため代表を出さない。
        for c in COMMANDS {
            if c.name_key.ends_with("-login") || c.name_key.ends_with("-logout") {
                assert_eq!(representative(c), None, "{} は代表を出さない", c.name_key);
            }
        }
        // 表示される代表語は、その語を持つコマンドが唯一であることを保証する（打てば一意に絞れる）。
        for c in COMMANDS {
            if let Some(rep) = representative(c) {
                let n = COMMANDS.iter().filter(|x| x.aliases.contains(&rep)).count();
                assert_eq!(n, 1, "代表語 {rep} は一意でない");
            }
        }
    }

    #[test]
    fn every_command_is_searchable_without_ime() {
        // すべてのコマンドが英字クエリのいずれかで到達できる（少なくとも 1 つ英字エイリアスを持つ）。
        for c in COMMANDS {
            assert!(
                c.aliases.iter().any(|a| a.is_ascii() && !a.is_empty()),
                "{} は英字エイリアスを持たない",
                c.name_key
            );
        }
    }
}
