//! 設定ダイアログ「カスタマイズ › コマンドバー」（#2605）の編集モデル。Win32 に触れない。
//!
//! 帯の並び（`primary`）と「…」の並び（`overflow`）を、境界を挟んだ 1 本の並びとして編集する。
//! 境界をまたぐ移動（帯の末尾で「下へ」→「…」の先頭）もここで扱う。
//!
//! 読み込みは本番と同じ [`resolve_layout`] を通す（不明名・配線されていないコマンド・重複の扱いを
//! 帯と食い違わせない）。ユーザー定義コマンドの名指し帯 id は実効表の構築順で決まり、ダイアログの
//! 中では引けないので、この中だけの仮の slot を振ってエイリアスへ戻す。
//!
//! 書き戻し（[`CommandBarDraft::to_config`]）は**変更があったときだけ**呼ばれる前提で、正規の名前
//! （コマンド名・エイリアス・`"separator"`）で両方の列を書く。既定と同じ並びならセクションごと
//! 消す（`None`）。手書きの不明名は変更した時点で残らない——キーバインドの編集と同じ扱い。

use crate::domain::config::{AppConfig, CommandBarConfig};
use crate::presentation::command_registry::{self, Category, normalize_word, user_entries};
use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;
use crate::presentation::keyboard::binding::command_for_name;

use super::{CommandBarEntry, CommandBarLayout, SEPARATOR_TOKEN, default_layout, resolve_layout};

/// 並びの 1 要素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftItem {
    /// 内蔵コマンド（`IDM_*`）。
    Builtin(usize),
    /// ユーザー定義コマンド（設定に書かれたままのエイリアス）。
    User(String),
    /// 区切り線。
    Separator,
}

impl DraftItem {
    /// `[command_bar]` へ書く名前。
    pub fn config_name(&self) -> String {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id)
                .map(|c| c.name.to_string())
                .unwrap_or_default(),
            Self::User(alias) => alias.clone(),
            Self::Separator => SEPARATOR_TOKEN.to_string(),
        }
    }

    /// 一覧に出す表示名。区切り線は空（呼び出し側が罫線の表記を当てる）。
    pub fn label(&self) -> String {
        match self {
            Self::Builtin(id) => super::label(*id),
            Self::User(alias) => alias.clone(),
            Self::Separator => String::new(),
        }
    }

    /// 帯で描くのと同じグリフ。区切り線は `None`。ユーザー定義コマンドの名指し帯 id は
    /// ダイアログの中では引けないので、[`glyph_for`](super::glyph_for) が名指し帯へ当てる
    /// ターミナルを直接返す。
    pub fn glyph(&self) -> Option<u16> {
        match self {
            Self::Builtin(id) => Some(super::glyph_for(*id)),
            Self::User(_) => Some(glyph::TERMINAL),
            Self::Separator => None,
        }
    }
}

/// 並びのどちらの列か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    /// 帯へ直接置く並び。
    Primary,
    /// 「…」へ収める並び。
    Overflow,
}

/// 一覧の 1 行（帯の並び → 境界 → 「…」の並び）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Item {
        column: Column,
        index: usize,
        item: DraftItem,
    },
    /// 帯と「…」の境界。選べるが、移動・削除の対象にはならない。
    Boundary,
}

/// 追加の候補 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub item: DraftItem,
    pub label: String,
}

/// コマンドバー構成の編集中の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBarDraft {
    primary: Vec<DraftItem>,
    overflow: Vec<DraftItem>,
    /// 開いた時点の並び。無変更の判定に使う。
    initial: (Vec<DraftItem>, Vec<DraftItem>),
    /// 候補に出すユーザー定義コマンドのエイリアス（設定の登録順）。
    user_aliases: Vec<String>,
}

/// 実効構成（id の並び）を編集用の並びへ戻す。`aliases` は仮 slot の割当表。
fn items_of(entries: &[CommandBarEntry], aliases: &[String]) -> Vec<DraftItem> {
    entries
        .iter()
        .filter_map(|e| match *e {
            CommandBarEntry::Separator => Some(DraftItem::Separator),
            CommandBarEntry::Command(id) => match menu::user_alias_cmd_slot(id) {
                Some(slot) => aliases.get(slot).cloned().map(DraftItem::User),
                None => Some(DraftItem::Builtin(id)),
            },
        })
        .collect()
}

fn default_items() -> (Vec<DraftItem>, Vec<DraftItem>) {
    let CommandBarLayout { primary, overflow } = default_layout();
    (items_of(&primary, &[]), items_of(&overflow, &[]))
}

/// `items[index]` が [`normalized`] で残るか（同じ規則を 1 要素について問う）。
fn survives(items: &[DraftItem], index: usize) -> bool {
    if items[index] != DraftItem::Separator {
        return true;
    }
    // 前にコマンドがあり（連続の 2 本目以降や先頭でない）、後ろにもコマンドがある（末尾でない）
    // 区切り線だけが残る。連続のうち残るのは最初の 1 本。
    let previous_is_command = index > 0 && items[index - 1] != DraftItem::Separator;
    let has_command_after = items[index + 1..]
        .iter()
        .any(|i| *i != DraftItem::Separator);
    previous_is_command && has_command_after
}

/// 区切り線の連続を 1 つにし、先頭・末尾を除く（読み込み側 `normalize_separators` と同じ規則）。
fn normalized(items: &[DraftItem]) -> Vec<DraftItem> {
    let mut out: Vec<DraftItem> = Vec::with_capacity(items.len());
    for item in items {
        if *item == DraftItem::Separator && matches!(out.last(), None | Some(DraftItem::Separator))
        {
            continue;
        }
        out.push(item.clone());
    }
    if out.last() == Some(&DraftItem::Separator) {
        out.pop();
    }
    out
}

impl CommandBarDraft {
    /// 設定の `[command_bar]` から作る。
    pub fn from_config(config: &AppConfig) -> Self {
        let mut aliases: Vec<String> = Vec::new();
        let layout = resolve_layout(config.command_bar.as_ref(), |name| {
            if let Some(c) = command_for_name(name) {
                return Some(c.id);
            }
            let entry = user_entries::find_by_alias(config, name)?;
            let slot = match aliases.iter().position(|a| *a == entry.alias) {
                Some(slot) => slot,
                None => {
                    if aliases.len() >= menu::USER_ALIAS_CMD_CAPACITY {
                        return None;
                    }
                    aliases.push(entry.alias);
                    aliases.len() - 1
                }
            };
            Some(menu::USER_ALIAS_CMD_FIRST + slot)
        });
        let primary = items_of(&layout.primary, &aliases);
        let overflow = items_of(&layout.overflow, &aliases);
        Self {
            initial: (primary.clone(), overflow.clone()),
            primary,
            overflow,
            user_aliases: user_entries::user_entries(config)
                .into_iter()
                .map(|e| e.alias)
                .collect(),
        }
    }

    pub fn primary(&self) -> &[DraftItem] {
        &self.primary
    }

    pub fn overflow(&self) -> &[DraftItem] {
        &self.overflow
    }

    fn column(&self, column: Column) -> &Vec<DraftItem> {
        match column {
            Column::Primary => &self.primary,
            Column::Overflow => &self.overflow,
        }
    }

    fn column_mut(&mut self, column: Column) -> &mut Vec<DraftItem> {
        match column {
            Column::Primary => &mut self.primary,
            Column::Overflow => &mut self.overflow,
        }
    }

    /// 一覧の行（帯の並び → 境界 → 「…」の並び）。
    pub fn rows(&self) -> Vec<Row> {
        let item_rows = |column: Column, items: &[DraftItem]| {
            items
                .iter()
                .enumerate()
                .map(move |(index, item)| Row::Item {
                    column,
                    index,
                    item: item.clone(),
                })
                .collect::<Vec<_>>()
        };
        let mut rows = item_rows(Column::Primary, &self.primary);
        rows.push(Row::Boundary);
        rows.extend(item_rows(Column::Overflow, &self.overflow));
        rows
    }

    fn is_placed(&self, item: &DraftItem) -> bool {
        self.primary.contains(item) || self.overflow.contains(item)
    }

    /// 追加できるコマンド。`WM_COMMAND` に配線された内蔵コマンド（カテゴリ順・宣言順）と、
    /// エイリアスを持つユーザー定義コマンド。配置済みのものは出さない（同じコマンドを 2 度
    /// 置けば読み込みで後のほうが捨てられるだけなので、最初から選ばせない）。
    ///
    /// `filter` は大小を無視した部分一致で、表示名とコマンド名（`-` / `_` を無視）のどちらかに
    /// 当たれば残す。
    pub fn candidates(&self, filter: &str) -> Vec<Candidate> {
        let needle = filter.trim().to_lowercase();
        let word = normalize_word(filter.trim());
        let builtin = Category::ALL.iter().flat_map(|category| {
            command_registry::COMMANDS
                .iter()
                .filter(move |c| c.category == *category && c.in_palette)
                .map(|c| DraftItem::Builtin(c.id))
        });
        let user = self.user_aliases.iter().cloned().map(DraftItem::User);
        builtin
            .chain(user)
            .filter(|item| !self.is_placed(item))
            .map(|item| Candidate {
                label: item.label(),
                item,
            })
            .filter(|c| {
                needle.is_empty()
                    || c.label.to_lowercase().contains(&needle)
                    || normalize_word(&c.item.config_name()).contains(&word)
            })
            .collect()
    }

    /// コマンドを `column` の `at`（挿入位置。`None` なら末尾）へ足す。配置済みなら何もしない。
    /// 足した位置を返す。区切り線は [`insert_separator`](Self::insert_separator) で足す。
    pub fn add(&mut self, column: Column, at: Option<usize>, item: DraftItem) -> Option<usize> {
        if item == DraftItem::Separator || self.is_placed(&item) {
            return None;
        }
        let list = self.column_mut(column);
        let at = at.map_or(list.len(), |i| i.min(list.len()));
        list.insert(at, item);
        Some(at)
    }

    /// `column` の `at`（挿入位置）へ区切り線を足せるか。
    ///
    /// 並びは常に区切り線を整えた形（連続なし・先頭末尾なし）で持つ。整えると消える位置——列の
    /// 先頭・末尾・既存の区切り線の隣——には足させない。足せてしまうと、プレビューには出るのに
    /// 帯には出ず、しかも並びが変わった扱いで `[command_bar]` を書き直す。
    pub fn can_insert_separator(&self, column: Column, at: usize) -> bool {
        let list = self.column(column);
        at > 0
            && at < list.len()
            && list[at - 1] != DraftItem::Separator
            && list[at] != DraftItem::Separator
    }

    /// 区切り線を `column` の `at`（挿入位置）へ足す。足せない位置なら何もしない。
    pub fn insert_separator(&mut self, column: Column, at: usize) -> Option<usize> {
        if !self.can_insert_separator(column, at) {
            return None;
        }
        self.column_mut(column).insert(at, DraftItem::Separator);
        Some(at)
    }

    pub fn remove(&mut self, column: Column, index: usize) {
        let list = self.column_mut(column);
        if index < list.len() {
            list.remove(index);
        }
        self.normalize();
    }

    /// 区切り線を整える（削除・移動で区切り線が隣り合ったり端に出たりしたとき）。
    fn normalize(&mut self) {
        self.primary = normalized(&self.primary);
        self.overflow = normalized(&self.overflow);
    }

    /// 移動の後始末: 区切り線を整え、移した要素が整えた後に居る位置を返す。
    ///
    /// 整えると移した要素より前の区切り線が消えうるので、整える前の位置をそのまま返すと別の
    /// 行を指す（`[copy, separator, move]` で copy を下へ → `[copy, move]` なのに 1 番目＝move を
    /// 選び、続く操作が別のコマンドに効く）。移した要素自身が消えた（端へ出た区切り線）ときは、
    /// その場所に詰めて来た行（無ければ列の末尾）を返す。
    fn settle(&mut self, (column, index): (Column, usize)) -> (Column, usize) {
        let before = self.column(column).clone();
        self.normalize();
        let after = self.column(column);
        // 整える前の index までに残った要素の数が、整えた後の位置。消えた要素は数えない。
        let kept_before = before[..index]
            .iter()
            .enumerate()
            .filter(|(i, _)| survives(&before, *i))
            .count();
        (column, kept_before.min(after.len().saturating_sub(1)))
    }

    /// 1 つ上へ。「…」の先頭は帯の末尾へ移る。移った先を返す。
    pub fn move_up(&mut self, column: Column, index: usize) -> Option<(Column, usize)> {
        if index >= self.column(column).len() {
            return None;
        }
        match (column, index) {
            (Column::Primary, 0) => None,
            (Column::Overflow, 0) => {
                let item = self.overflow.remove(0);
                self.primary.push(item);
                Some(self.settle((Column::Primary, self.primary.len() - 1)))
            }
            (_, i) => {
                self.column_mut(column).swap(i - 1, i);
                Some(self.settle((column, i - 1)))
            }
        }
    }

    /// 1 つ下へ。帯の末尾は「…」の先頭へ移る。移った先を返す。
    pub fn move_down(&mut self, column: Column, index: usize) -> Option<(Column, usize)> {
        let len = self.column(column).len();
        if index >= len {
            return None;
        }
        match column {
            Column::Primary if index + 1 == len => {
                let item = self.primary.remove(index);
                self.overflow.insert(0, item);
                Some(self.settle((Column::Overflow, 0)))
            }
            Column::Overflow if index + 1 == len => None,
            _ => {
                self.column_mut(column).swap(index, index + 1);
                Some(self.settle((column, index + 1)))
            }
        }
    }

    /// 既定の並びへ戻す。
    pub fn reset_to_default(&mut self) {
        (self.primary, self.overflow) = default_items();
    }

    /// 開いた時点から並びが変わったか。比べるのは区切り線を整えた形どうし（読み込みは
    /// `resolve_layout` が整えた後なので、initial は既に整った形）。
    pub fn is_dirty(&self) -> bool {
        (normalized(&self.primary), normalized(&self.overflow))
            != (self.initial.0.clone(), self.initial.1.clone())
    }

    /// 書き戻す `[command_bar]`。区切り線を整えたうえで既定と同じなら `None`（セクションを消す）。
    pub fn to_config(&self) -> Option<CommandBarConfig> {
        let primary = normalized(&self.primary);
        let overflow = normalized(&self.overflow);
        if (primary.clone(), overflow.clone()) == default_items() {
            return None;
        }
        let names = |items: &[DraftItem]| items.iter().map(DraftItem::config_name).collect();
        Some(CommandBarConfig {
            primary: Some(names(&primary)),
            overflow: Some(names(&overflow)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;

    fn builtin(name: &str) -> DraftItem {
        DraftItem::Builtin(
            command_registry::by_name(name)
                .unwrap_or_else(|| panic!("{name}"))
                .id,
        )
    }

    fn config_with(primary: Option<&[&str]>, overflow: Option<&[&str]>) -> AppConfig {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        AppConfig {
            command_bar: Some(CommandBarConfig {
                primary: primary.map(v),
                overflow: overflow.map(v),
            }),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("WinMerge".into()),
                program: Some("winmerge.exe".into()),
                alias: Some("wm".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    /// 書いた config を本番と同じ解決（`resolve_layout`）に通して draft へ戻す。
    fn reload(draft: &CommandBarDraft, base: &AppConfig) -> CommandBarDraft {
        let mut config = base.clone();
        config.command_bar = draft.to_config();
        CommandBarDraft::from_config(&config)
    }

    /// 設定が無ければ既定の並びで、開いただけでは変更ありにならない。
    #[test]
    fn from_default_config_is_the_default_layout_and_clean() {
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let (primary, overflow) = default_items();
        assert_eq!(draft.primary(), primary.as_slice());
        assert_eq!(draft.overflow(), overflow.as_slice());
        assert!(!draft.is_dirty());
        assert!(draft.primary().contains(&DraftItem::Separator));
    }

    /// 不明名を含む手書きの設定も、何もしなければ変更なしと判定される（OK で書き戻さない）。
    #[test]
    fn unchanged_draft_does_not_touch_config() {
        let config = config_with(Some(&["copy", "no-such", "wm"]), Some(&[]));
        let draft = CommandBarDraft::from_config(&config);
        assert_eq!(
            draft.primary(),
            &[builtin("copy"), DraftItem::User("wm".into())]
        );
        assert!(!draft.is_dirty());
    }

    /// 既定へ戻すと `None`（セクションを消す）を書く。
    #[test]
    fn reset_to_default_writes_none() {
        let mut draft = CommandBarDraft::from_config(&config_with(Some(&["copy"]), None));
        assert!(draft.to_config().is_some());
        draft.reset_to_default();
        assert!(draft.is_dirty());
        assert_eq!(draft.to_config(), None);
    }

    /// 書いた設定を読み直すと同じ並び（区切り線を整えた後）に戻る。正規名で書かれる。
    #[test]
    fn written_config_resolves_back_to_the_draft() {
        let base = config_with(None, None);
        let mut draft = CommandBarDraft::from_config(&base);
        draft.add(Column::Primary, None, DraftItem::User("wm".into()));
        assert_eq!(draft.insert_separator(Column::Overflow, 1), Some(1));
        draft.move_down(Column::Primary, 0);

        let written = draft.to_config().expect("既定と違う");
        assert!(
            written
                .primary
                .as_ref()
                .unwrap()
                .contains(&"wm".to_string())
        );
        assert!(
            written
                .overflow
                .as_ref()
                .unwrap()
                .contains(&SEPARATOR_TOKEN.to_string())
        );
        let again = reload(&draft, &base);
        assert_eq!(again.primary(), normalized(draft.primary()).as_slice());
        assert_eq!(again.overflow(), normalized(draft.overflow()).as_slice());
    }

    /// 区切り線は整えると消える位置（列の端・区切り線の隣）へは足せず、削除や移動で端や隣どうしに
    /// 出た区切り線はその場で整える。整えた結果が開いた時点と同じなら変更なし。
    #[test]
    fn separators_only_go_where_they_survive() {
        let config = config_with(Some(&["copy", "move"]), Some(&[]));
        let mut draft = CommandBarDraft::from_config(&config);
        assert_eq!(draft.insert_separator(Column::Primary, 0), None, "先頭");
        assert_eq!(draft.insert_separator(Column::Primary, 2), None, "末尾");
        assert_eq!(draft.insert_separator(Column::Overflow, 0), None, "空の列");
        assert_eq!(draft.insert_separator(Column::Primary, 1), Some(1));
        assert_eq!(
            draft.insert_separator(Column::Primary, 1),
            None,
            "区切り線の前"
        );
        assert_eq!(
            draft.insert_separator(Column::Primary, 2),
            None,
            "区切り線の後"
        );
        assert_eq!(
            draft.to_config().unwrap().primary.unwrap(),
            vec!["copy".to_string(), SEPARATOR_TOKEN.into(), "move".into()]
        );

        // 足した区切り線を消せば開いた時点と同じ（変更なし）。
        draft.remove(Column::Primary, 1);
        assert!(!draft.is_dirty());

        // 区切り線の後ろのコマンドを消すと、末尾に残る区切り線も一緒に消える。
        draft.insert_separator(Column::Primary, 1);
        draft.remove(Column::Primary, 2);
        assert_eq!(draft.primary(), &[builtin("copy")]);

        // 区切り線を先頭へ動かすと消える。
        draft.add(Column::Primary, None, builtin("move"));
        draft.insert_separator(Column::Primary, 1);
        draft.move_up(Column::Primary, 1);
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
    }

    /// 移動で区切り線が消えても、返す位置は移したコマンド自身を指す（PR#2817 の P2）。
    #[test]
    fn move_returns_where_the_moved_command_lands_after_normalizing() {
        let config = config_with(Some(&["copy", "separator", "move"]), Some(&["delete"]));
        let mut draft = CommandBarDraft::from_config(&config);
        // 下へ: [separator, copy, move] → 先頭の区切り線が消えて [copy, move]。copy は 0 番目。
        let to = draft.move_down(Column::Primary, 0).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 0));

        // 上へ: [copy, separator, move] で move を上へ → [copy, move, separator] → [copy, move]。
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Primary, 2).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 1));

        // 区切り線そのものを先頭へ動かして消えたときは、そこへ詰めて来た行を指す。
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Primary, 1).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 0));

        // 境界をまたいで帯の末尾へ上げたとき、帯の区切り線の扱いに関わらず移した要素を指す。
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Overflow, 0).unwrap();
        assert_eq!(draft.primary().get(to.1), Some(&builtin("delete")));
    }

    /// 境界をまたぐ移動: 帯の末尾の「下へ」は「…」の先頭へ、「…」の先頭の「上へ」は帯の末尾へ。
    #[test]
    fn move_crosses_the_boundary_both_ways() {
        let mut draft =
            CommandBarDraft::from_config(&config_with(Some(&["copy", "move"]), Some(&["delete"])));
        assert_eq!(
            draft.move_down(Column::Primary, 1),
            Some((Column::Overflow, 0))
        );
        assert_eq!(draft.primary(), &[builtin("copy")]);
        assert_eq!(draft.overflow(), &[builtin("move"), builtin("delete")]);

        assert_eq!(
            draft.move_up(Column::Overflow, 0),
            Some((Column::Primary, 1))
        );
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(draft.overflow(), &[builtin("delete")]);

        assert_eq!(
            draft.move_up(Column::Primary, 0),
            None,
            "帯の先頭は動かない"
        );
        assert_eq!(
            draft.move_down(Column::Overflow, 0),
            None,
            "「…」の末尾は動かない"
        );
        assert_eq!(
            draft.move_up(Column::Primary, 1),
            Some((Column::Primary, 0))
        );
        assert_eq!(draft.primary(), &[builtin("move"), builtin("copy")]);
    }

    /// 配置済みのコマンドと `WM_COMMAND` に配線されていないコマンドは候補に出ない。
    #[test]
    fn candidates_exclude_placed_and_unwired_commands() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let candidates = draft.candidates("");
        for c in &candidates {
            assert!(!draft.is_placed(&c.item), "{c:?} は配置済み");
            if let DraftItem::Builtin(id) = c.item {
                assert!(command_registry::by_id(id).unwrap().in_palette, "{c:?}");
            }
        }
        let wired = command_registry::COMMANDS
            .iter()
            .filter(|c| c.in_palette)
            .count();
        let placed = draft
            .primary()
            .iter()
            .chain(draft.overflow())
            .filter(|i| **i != DraftItem::Separator)
            .count();
        assert_eq!(candidates.len(), wired - placed);

        let mut draft = draft;
        let first = candidates[0].item.clone();
        draft.add(Column::Primary, None, first.clone());
        assert!(!draft.candidates("").iter().any(|c| c.item == first));
        assert_eq!(
            draft.add(Column::Overflow, None, first),
            None,
            "2 度は置けない"
        );
    }

    /// 絞り込みは表示名にもコマンド名（区切りを無視）にも当たる。
    #[test]
    fn candidates_filter_by_display_and_command_name() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let refresh = builtin("refresh");
        assert!(
            draft
                .candidates("REFRESH")
                .iter()
                .any(|c| c.item == refresh)
        );
        let label = refresh.label();
        assert!(draft.candidates(&label).iter().any(|c| c.item == refresh));
        assert!(draft.candidates("zzz-no-such-command").is_empty());
    }

    /// エイリアスを持つユーザー定義コマンドは候補に出る。
    #[test]
    fn user_alias_commands_are_candidates() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&config_with(None, None));
        let user = DraftItem::User("wm".into());
        assert!(draft.candidates("").iter().any(|c| c.item == user));
        assert_eq!(user.glyph(), Some(glyph::TERMINAL));
    }

    /// 行は帯の並び → 境界 → 「…」の並びで、境界はちょうど 1 つ。
    #[test]
    fn rows_put_the_boundary_between_the_columns() {
        let draft = CommandBarDraft::from_config(&config_with(Some(&["copy"]), Some(&["delete"])));
        assert_eq!(
            draft.rows(),
            vec![
                Row::Item {
                    column: Column::Primary,
                    index: 0,
                    item: builtin("copy"),
                },
                Row::Boundary,
                Row::Item {
                    column: Column::Overflow,
                    index: 0,
                    item: builtin("delete"),
                },
            ]
        );
    }
}
