//! コマンドバー（#677）に並ぶコマンドの**レイアウト**（帯へ直接置く主ボタンと、「…」
//! オーバーフローへ収める低頻度コマンドの並び）。
//!
//! コマンドのメタデータ（表示名・glyph・ショートカット表記）と有効条件は
//! [`command_registry`](crate::presentation::command_registry) が単一ソースとして持つ（#876）。
//! ここは id の並びだけを宣言し、実体はレジストリを引く。
//!
//! 並びは既定（[`default_layout`]、#677/#1038 の現行構成）に、`config.toml` の `[command_bar]`
//! （#2604）を重ねて決まる。名前の解決（内蔵コマンド名・エイリアス・ユーザー定義コマンドの alias）は
//! 実効表（[`binding`](crate::presentation::keyboard::binding)）の構築時に [`resolve_layout`] で行い、
//! 帯は `binding::command_bar()` から [`CommandBarLayout`] を得る。
//!
//! 各コマンドは [`menu`](crate::presentation::components::menu) の `IDM_*` をそのまま持ち、
//! クリック時は `WM_COMMAND(IDM_*)` を親へ送るだけで既存の
//! [`CommandHandler`](crate::presentation::command_handler::CommandHandler) へ合流する。
//! メニュー・コマンドパレット（#42）と同じ経路のため、コマンドバー専用のディスパッチは無い。

use crate::domain::config::CommandBarConfig;
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;

pub use crate::presentation::command_registry::CommandContext;

pub mod draft;

/// 既定構成で帯へ直接並べるボタン。Explorer のコマンドバーに倣い、先頭にナビゲーション群
/// （戻る / 進む / 上へ、#1038）を置き、続けて選択に対する頻出操作を並べる。
///
/// **既定構成（[`default_layout`]）の材料でしかない。** 帯が実際に並べるのは
/// `[command_bar]`（#2604）を重ねた実効構成なので、モジュールの外へは出さない。
const PRIMARY: &[usize] = &[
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
const PRIMARY_GROUP_BREAKS: &[usize] = &[3];

/// 既定構成で「…」オーバーフローメニューへ収める低頻度コマンド。
const OVERFLOW: &[usize] = &[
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

/// `id` のコマンドの平文の表示名（ツールチップ・読み上げ用。ショートカットは付けない）。
///
/// 内蔵コマンドはレジストリの `name_key`。ユーザー定義コマンドの名指し帯（#1344）はレジストリに
/// 無いので、マウスジェスチャの表示（`gesture::command_label`）と同じくエイリアスをそのまま出す
/// ——表示名を引くには設定の読み直し（ファイル I/O）が要り、ツールチップの張り替えのたびに
/// それを走らせたくない。
pub fn label(id: usize) -> String {
    if let Some(c) = command_registry::by_id(id) {
        return crate::infrastructure::i18n::tr(c.name_key);
    }
    crate::presentation::keyboard::binding::user_command_alias(id).unwrap_or_default()
}

/// `id` のコマンドの表示名（メニュー用にショートカットをタブ区切りで併記）。
///
/// 内蔵コマンドは [`command_registry::display_name`] に委譲する。名指し帯は [`label`] に、
/// 同じ実効表から導いたショートカット表記を添える（`[keybindings]` で同じエイリアスを
/// 割り当てていれば、帯の id と束縛の id は同じ slot を指す）。
pub fn display_name(id: usize) -> String {
    if command_registry::by_id(id).is_some() {
        return command_registry::display_name(id);
    }
    let name = label(id);
    match command_registry::shortcut_label(id) {
        Some(keys) => format!("{name}\t{keys}"),
        None => name,
    }
}

/// 「…」オーバーフローメニューの 1 行（#2604）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowItem {
    /// コマンド。`enabled` は現在の文脈で実行できるか。
    Command { id: usize, enabled: bool },
    /// 区切り線。
    Separator,
}

/// 主ボタン列を「ボタンの id 列」と「直前に区切り線を入れるボタンの位置」へ分ける。
///
/// 帯のレイアウト（`recompute_layout`）はボタン単位で幅を詰めるので、区切り線は要素ではなく
/// 「i 番目のボタンの手前」として持つ。先頭の区切り線（左に群が無い）と連続した区切り線は
/// 位置が重なるだけで 1 本にしかならない。
pub fn split_primary(entries: &[CommandBarEntry]) -> (Vec<usize>, Vec<usize>) {
    let mut ids = Vec::new();
    let mut breaks = Vec::new();
    let mut pending = false;
    for e in entries {
        match *e {
            CommandBarEntry::Separator => pending = true,
            CommandBarEntry::Command(id) => {
                if pending && !ids.is_empty() && breaks.last() != Some(&ids.len()) {
                    breaks.push(ids.len());
                }
                pending = false;
                ids.push(id);
            }
        }
    }
    (ids, breaks)
}

/// コマンドバーの並びの 1 要素（#2604）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandBarEntry {
    /// コマンド（`IDM_*`、またはユーザー定義コマンドの名指し帯 id）。
    Command(usize),
    /// 区切り線。
    Separator,
}

/// コマンドバーの実効構成（#2604）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBarLayout {
    /// 帯へ直接置く並び。
    pub primary: Vec<CommandBarEntry>,
    /// 「…」オーバーフローへ収める並び。
    pub overflow: Vec<CommandBarEntry>,
}

impl Default for CommandBarLayout {
    /// 空ではなく既定構成（`Effective::default()` でコマンドバーが空にならないように）。
    fn default() -> Self {
        default_layout()
    }
}

/// `[command_bar]` で区切り線を表す語（コマンド名と同じ正規化で比べる）。
pub const SEPARATOR_TOKEN: &str = "separator";

/// 既定の構成（[`PRIMARY`] / [`PRIMARY_GROUP_BREAKS`] / [`OVERFLOW`] と同一）。
pub fn default_layout() -> CommandBarLayout {
    let mut primary = Vec::new();
    for (i, &id) in PRIMARY.iter().enumerate() {
        if PRIMARY_GROUP_BREAKS.contains(&i) {
            primary.push(CommandBarEntry::Separator);
        }
        primary.push(CommandBarEntry::Command(id));
    }
    CommandBarLayout {
        primary,
        overflow: OVERFLOW
            .iter()
            .map(|&id| CommandBarEntry::Command(id))
            .collect(),
    }
}

/// `[command_bar]` を既定へ重ねた実効構成を作る純関数（#2604）。
///
/// `resolve` は名前 → コマンド id（内蔵コマンド名・エイリアス、ユーザー定義コマンドの alias）。
/// 列が無ければ既定の該当列、`Some(vec![])` は空のまま。不明名・`WM_COMMAND` に配線されていない
/// コマンド（`in_palette == false`）・重複（primary → overflow の順で先勝ち、両列をまたぐ）は
/// 警告して捨てる。区切り線は採否の決まった後で、連続を 1 つに・先頭末尾を除去する。
pub fn resolve_layout(
    config: Option<&CommandBarConfig>,
    mut resolve: impl FnMut(&str) -> Option<usize>,
) -> CommandBarLayout {
    let default = default_layout();
    let separator = command_registry::normalize_word(SEPARATOR_TOKEN);
    let mut seen: Vec<usize> = Vec::new();
    let mut resolve_list = |list: Option<&Vec<String>>,
                            fallback: Vec<CommandBarEntry>,
                            which: &str|
     -> Vec<CommandBarEntry> {
        let mut out = Vec::new();
        let Some(list) = list else {
            // 既定へ落ちた列も重複除去を通す。早期に返すと、その列の id が `seen` へ入らず
            // （もう片方の列が既定の `copy` を重ねて置ける）、既定の列の側も相手の列との重複を
            // 検査されない（`primary` に `new-folder` を書くと「…」の既定にも残る）。
            for e in fallback {
                match e {
                    CommandBarEntry::Command(id) if seen.contains(&id) => {
                        log::info!(
                            "command_bar.{which}: 既定の列の id={id} はもう片方の列に配置済みのため外します。"
                        );
                    }
                    CommandBarEntry::Command(id) => {
                        seen.push(id);
                        out.push(e);
                    }
                    CommandBarEntry::Separator => out.push(e),
                }
            }
            return normalize_separators(out);
        };
        for s in list {
            if command_registry::normalize_word(s) == separator {
                out.push(CommandBarEntry::Separator);
                continue;
            }
            let Some(id) = resolve(s) else {
                log::warn!("command_bar.{which}: 不明なコマンド名 '{s}'。無視します。");
                continue;
            };
            if let Some(c) = command_registry::by_id(id)
                && !c.in_palette
            {
                log::warn!(
                    "command_bar.{which}: '{s}' はコマンドバーから実行できないコマンドです。無視します。"
                );
                continue;
            }
            if seen.contains(&id) {
                log::warn!("command_bar.{which}: '{s}' は既に配置済みです。後の指定を無視します。");
                continue;
            }
            seen.push(id);
            out.push(CommandBarEntry::Command(id));
        }
        normalize_separators(out)
    };
    let primary = resolve_list(
        config.and_then(|c| c.primary.as_ref()),
        default.primary,
        "primary",
    );
    let overflow = resolve_list(
        config.and_then(|c| c.overflow.as_ref()),
        default.overflow,
        "overflow",
    );
    CommandBarLayout { primary, overflow }
}

/// 連続する区切り線を 1 つにし、先頭・末尾の区切り線を除く。
fn normalize_separators(entries: Vec<CommandBarEntry>) -> Vec<CommandBarEntry> {
    let mut out: Vec<CommandBarEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        if e == CommandBarEntry::Separator
            && matches!(out.last(), None | Some(CommandBarEntry::Separator))
        {
            continue;
        }
        out.push(e);
    }
    if out.last() == Some(&CommandBarEntry::Separator) {
        out.pop();
    }
    out
}

/// 帯のボタンに描くグリフ。レジストリに glyph があればそれ、ユーザー定義コマンド（名指し帯）は
/// ターミナル、どちらも無ければ仮グリフ（稲妻）。
pub fn glyph_for(id: usize) -> u16 {
    if let Some(g) = command_registry::by_id(id).and_then(|c| c.glyph) {
        return g;
    }
    if menu::user_alias_cmd_slot(id).is_some() {
        glyph::TERMINAL
    } else {
        glyph::LIGHTNING_BOLT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 既定構成の主ボタンはレジストリに glyph を持つこと。
    ///
    /// 欠けても [`glyph_for`] が仮グリフ（稲妻）へ黙ってフォールバックするため、実行しないと
    /// 気付けない（欠けたボタンがすべて同じ稲妻の絵になる）。宣言時点で落とす。
    #[test]
    fn every_default_primary_command_has_a_glyph() {
        for e in default_layout().primary {
            let CommandBarEntry::Command(id) = e else {
                continue;
            };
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

    fn by_name_id(n: &str) -> Option<usize> {
        command_registry::by_name(n).map(|c| c.id)
    }

    fn cmd(name: &str) -> CommandBarEntry {
        CommandBarEntry::Command(by_name_id(name).unwrap_or_else(|| panic!("{name}")))
    }

    fn cfg(primary: Option<&[&str]>, overflow: Option<&[&str]>) -> CommandBarConfig {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        CommandBarConfig {
            primary: primary.map(v),
            overflow: overflow.map(v),
        }
    }

    /// 既定構成が旧定数（PRIMARY / PRIMARY_GROUP_BREAKS / OVERFLOW）と同一であること。
    #[test]
    fn default_layout_matches_the_previous_constants() {
        use CommandBarEntry::{Command, Separator};
        let l = default_layout();
        assert_eq!(
            l.primary,
            vec![
                Command(menu::IDM_NAV_BACK),
                Command(menu::IDM_NAV_FORWARD),
                Command(menu::IDM_NAV_UP),
                Separator,
                Command(menu::IDM_EDIT_COPY),
                Command(menu::IDM_EDIT_MOVE),
                Command(menu::IDM_EDIT_RENAME),
                Command(menu::IDM_EDIT_DELETE),
            ]
        );
        assert_eq!(l.overflow.len(), 5);
        assert_eq!(
            l.overflow,
            OVERFLOW.iter().map(|&i| Command(i)).collect::<Vec<_>>()
        );
        assert_eq!(CommandBarLayout::default(), l);
    }

    /// 既定構成の全コマンドが WM_COMMAND に配線されている（in_palette）こと。
    #[test]
    fn default_commands_are_wired_to_wm_command() {
        let l = default_layout();
        for e in l.primary.iter().chain(&l.overflow) {
            if let CommandBarEntry::Command(id) = e {
                let c = command_registry::by_id(*id).expect("registry");
                assert!(c.in_palette, "{} は in_palette", c.name_key);
            }
        }
    }

    /// 列ごとに独立して既定へ落ちること。
    #[test]
    fn missing_lists_fall_back_to_default_per_list() {
        let d = default_layout();
        assert_eq!(resolve_layout(None, by_name_id), d);
        let c = cfg(Some(&["copy"]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy")]);
        assert_eq!(l.overflow, d.overflow);
    }

    /// `Some(vec![])` は既定へ落ちず空のまま。
    #[test]
    fn empty_list_stays_empty() {
        let c = cfg(Some(&[]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert!(l.primary.is_empty());
        assert_eq!(l.overflow, default_layout().overflow);
    }

    /// 不明名と未配線（in_palette=false）のコマンドが落ちること。
    #[test]
    fn unknown_and_unwired_names_are_skipped() {
        let unwired = command_registry::COMMANDS
            .iter()
            .find(|c| !c.in_palette)
            .expect("in_palette=false のコマンドが 1 件ある");
        let unwired_id = unwired.id;
        let c = cfg(Some(&["copy", "no-such", "unwired", "move"]), Some(&[]));
        let l = resolve_layout(Some(&c), |n| {
            if n == "unwired" {
                Some(unwired_id)
            } else {
                by_name_id(n)
            }
        });
        assert_eq!(l.primary, vec![cmd("copy"), cmd("move")]);
    }

    /// 重複は先勝ち（列内・列をまたぐ）。
    #[test]
    fn duplicates_keep_the_first_across_both_lists() {
        let c = cfg(Some(&["copy", "move", "copy"]), Some(&["copy", "rename"]));
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), cmd("move")]);
        assert_eq!(l.overflow, vec![cmd("rename")]);
    }

    /// 片方の列だけ書いたとき、既定へ落ちた列とも重複を除くこと（primary 先勝ち）。
    /// 既定へ落ちた列を素通しすると、同じコマンドが帯と「…」の両方に出る。
    #[test]
    fn duplicates_are_removed_against_a_defaulted_list() {
        // primary だけ書く: 既定の overflow から new-folder が外れる。
        let c = cfg(Some(&["go-back", "new-folder"]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("go-back"), cmd("new-folder")]);
        assert!(!l.overflow.contains(&cmd("new-folder")));
        assert_eq!(l.overflow.len(), default_layout().overflow.len() - 1);

        // overflow だけ書く: 既定の primary にある copy は帯に残り、「…」側が落ちる。
        let c = cfg(None, Some(&["copy", "toggle-tree"]));
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, default_layout().primary);
        assert_eq!(l.overflow, vec![cmd("toggle-tree")]);
    }

    /// 区切り線の連続・先頭・末尾の詰め。捨てたコマンドで隣り合った区切りも詰める。
    #[test]
    fn separators_are_collapsed_and_trimmed() {
        use CommandBarEntry::Separator;
        let c = cfg(
            Some(&[
                "separator",
                "copy",
                "separator",
                "separator",
                "move",
                "separator",
            ]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), Separator, cmd("move")]);

        let c = cfg(
            Some(&["copy", "separator", "no-such", "separator", "move"]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), Separator, cmd("move")]);
    }

    /// 区切り語は大小・ハイフンを無視する（コマンド名と同じ正規化）。
    #[test]
    fn separator_token_is_case_and_hyphen_insensitive() {
        use CommandBarEntry::Separator;
        let c = cfg(
            Some(&["copy", "Separator", "move", "SEPARATOR", "rename"]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(
            l.primary,
            vec![
                cmd("copy"),
                Separator,
                cmd("move"),
                Separator,
                cmd("rename")
            ]
        );
    }

    /// 区切り語はコマンド解決より先に見るので、同名のコマンド語があると区切りが奪われる。
    /// そうなっていないこと。
    #[test]
    fn separator_token_is_not_a_command_word() {
        let sep = command_registry::normalize_word(SEPARATOR_TOKEN);
        for c in command_registry::COMMANDS {
            assert_ne!(command_registry::normalize_word(c.name), sep, "{}", c.name);
            for a in c.aliases {
                assert_ne!(command_registry::normalize_word(a), sep, "{a}");
            }
        }
        assert!(command_registry::by_name(SEPARATOR_TOKEN).is_none());
    }

    /// glyph 有りはそのグリフ、無い内蔵は稲妻、ユーザー定義の名指し帯はターミナル。
    #[test]
    fn glyph_for_falls_back() {
        let with = command_registry::COMMANDS
            .iter()
            .find(|c| c.glyph.is_some())
            .expect("glyph 有り");
        assert_eq!(Some(glyph_for(with.id)), with.glyph);
        let without = command_registry::COMMANDS
            .iter()
            .find(|c| c.glyph.is_none())
            .expect("glyph 無しの内蔵コマンドが 1 件ある");
        assert_eq!(glyph_for(without.id), glyph::LIGHTNING_BOLT);
        assert_eq!(glyph_for(menu::USER_ALIAS_CMD_FIRST), glyph::TERMINAL);
    }

    /// 既定構成を分けると、旧定数（`PRIMARY` / `PRIMARY_GROUP_BREAKS`）そのものになること。
    /// 帯の区切り位置はここから取るので、ずれると #1038 の群の境目が動く。
    #[test]
    fn splitting_the_default_primary_yields_the_previous_breaks() {
        let (ids, breaks) = split_primary(&default_layout().primary);
        assert_eq!(ids, PRIMARY);
        assert_eq!(breaks, PRIMARY_GROUP_BREAKS);
    }

    /// 区切り線は「次のボタンの手前」になる。先頭・連続・末尾は位置を作らない
    /// （`resolve_layout` を通らない並びが来ても、帯に宙に浮いた罫線や重なった罫線を作らない）。
    #[test]
    fn split_primary_ignores_leading_repeated_and_trailing_separators() {
        use CommandBarEntry::{Command, Separator};
        let (ids, breaks) = split_primary(&[
            Separator,
            Command(1),
            Separator,
            Separator,
            Command(2),
            Command(3),
            Separator,
        ]);
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(breaks, vec![1]);
        assert_eq!(split_primary(&[]), (vec![], vec![]));
    }

    /// 内蔵コマンドの表示名はレジストリの `name_key` そのもの。
    #[test]
    fn label_uses_the_registry_for_builtin_commands() {
        crate::tests::i18n::init_i18n();
        let c = command_registry::by_id(menu::IDM_EDIT_COPY).expect("copy");
        assert_eq!(
            label(menu::IDM_EDIT_COPY),
            crate::infrastructure::i18n::tr(c.name_key)
        );
    }
}
