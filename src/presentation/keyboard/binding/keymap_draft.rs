//! キーバインド編集パネル（#1409）の編集状態を持つ、Win32 非依存の純粋モデル。
//!
//! [`KeymapDraft`] は「いま効いている束縛表」（[`merge::build_effective`] の結果）を
//! [`DraftBinding`] の列として複製し、利用者の編集（割当・削除・既定へ戻す）をその列へ当てる。
//! UI は表示・入力の受け口だけを持ち、衝突の判定と置き換えはすべてここが決める。
//!
//! ## 符号化（`config.toml` の `[keybindings]` へ書き戻す方式）
//!
//! 保存するのは**既定表との差分だけ**（[`KeymapDraft::to_entries`]）。既定は
//! `keybindings = None` にした設定から [`merge::build_effective`] で作る（`keyboard_layout` の載せ替えと
//! インクリメンタルサーチ予約の除去が当たったもの）ので、US 配列の既定は差分にならない。
//! 差分は (1 打目, 2 打目) ごとに、既定側の束縛集合 D と draft 側 E を比べて作る。違うグループは
//! 次の候補を順に試し、**merge と同じ手順（平らな値 → list → tree）をそのグループで模擬**した結果が
//! E と一致した最初のものを採る:
//! 平らな `""`（E が空）／平らな名前（E が固有 scope・非 strict の 1 件）／節だけ／
//! 平らな名前＋節／平らな `""`＋節。どれも一致しなければ警告して最後を採る（draft は
//! [`assign`](KeymapDraft::assign) で衝突を残さないので通常は起きない）。
//!
//! - **無変更なら書き戻さない**: 呼び出し側は [`KeymapDraft::is_dirty`] が偽なら `config.toml` へ
//!   何も書かない（手書きの `[keybindings]` を整形し直して壊さないため）。
//! - **変更時は、効いていなかった手書きエントリは残らない**: 不明なコマンド名・予約キーへの割当など
//!   merge が無視していたエントリは、draft に載らないので書き戻しで消える。

use super::merge::{self, Effective};
use super::{Chord, IncrementalSearchKeys, Scope, parse};
use crate::domain::config::{AppConfig, KeybindingEntry};
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use std::collections::BTreeMap;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

/// 束縛の割当先コマンド。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// 内蔵コマンド（`menu::IDM_*`）。
    Builtin(usize),
    /// ユーザー定義コマンド（エイリアス。登録の並び順 index は同一性でない、#1344）。
    User(String),
}

impl Target {
    /// `[keybindings]` に書く値。Builtin はコマンド名、User はエイリアス。
    pub fn config_name(&self) -> String {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id)
                .map(|c| c.name.to_string())
                .unwrap_or_default(),
            Self::User(alias) => alias.clone(),
        }
    }

    /// コマンド固有の scope。Builtin は `Command::scope`、User は `Any`。
    pub fn intrinsic_scope(&self) -> Scope {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id).map_or(Scope::Any, |c| c.scope),
            Self::User(_) => Scope::Any,
        }
    }
}

/// 1 打または 2 打のキー列（二段ストローク、#1351）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySeq {
    pub first: Chord,
    pub then: Option<Chord>,
}

impl KeySeq {
    /// `[keybindings]` のキー文字列。[`parse::format_chord`] で正規化し、二段は半角空白 1 つで連結。
    pub fn to_config_key(&self) -> String {
        match self.then {
            Some(then) => format!(
                "{} {}",
                parse::format_chord(self.first),
                parse::format_chord(then)
            ),
            None => parse::format_chord(self.first),
        }
    }

    /// 画面表示用の表記。
    pub fn display(&self) -> String {
        parse::display_sequence(self.first, self.then)
    }
}

/// 割当時の scope の選び方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeChoice {
    /// 平らな節（コマンドの固有 scope・`strict_scope = false`）。そのキーを全文脈で再定義する。
    Both,
    /// `[keybindings.list]` 節（`strict_scope = true`）。
    List,
    /// `[keybindings.tree]` 節（`strict_scope = true`）。
    Tree,
}

/// draft 上の 1 束縛（`Binding` のコマンドを [`Target`] に置き換えたもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftBinding {
    pub seq: KeySeq,
    pub scope: Scope,
    pub strict: bool,
    pub target: Target,
}

/// 割当を受け付けない理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// 1 打目が予約キー（インクリメンタルサーチの起動修飾を含む）。
    Reserved,
    /// 2 打目が `Esc`（取消に使う）。
    EscapeAsSecond,
    /// そのコマンドに選べない scope（反対側専用のコマンドを節へ割り当てる等）。
    ScopeNotAllowed,
}

/// [`KeymapDraft::check`] の結果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssignCheck {
    pub rejection: Option<Rejection>,
    /// 割当によって除去・付け替えられる既存の束縛（UI の「置き換えます」警告用）。
    pub displaced: Vec<DraftBinding>,
}

/// 編集中のキー束縛表。
#[derive(Clone, Debug)]
pub struct KeymapDraft {
    bindings: Vec<DraftBinding>,
    defaults: Vec<DraftBinding>,
    initial: Vec<DraftBinding>,
    isearch: IncrementalSearchKeys,
}

impl KeymapDraft {
    /// 設定から作る。`bindings` は [`merge::build_effective`] の実効表、`defaults` は
    /// `[keybindings]` を外した設定の実効表。
    pub fn from_config(config: &AppConfig) -> Self {
        let bindings = drafts_from(&merge::build_effective(config));
        let mut bare = config.clone();
        bare.keybindings = None;
        let defaults = drafts_from(&merge::build_effective(&bare));
        Self {
            initial: bindings.clone(),
            bindings,
            defaults,
            isearch: IncrementalSearchKeys::from_config(config),
        }
    }

    pub fn bindings(&self) -> &[DraftBinding] {
        &self.bindings
    }

    pub fn bindings_for(&self, target: &Target) -> Vec<DraftBinding> {
        self.bindings
            .iter()
            .filter(|b| &b.target == target)
            .cloned()
            .collect()
    }

    pub fn defaults_for(&self, target: &Target) -> Vec<DraftBinding> {
        self.defaults
            .iter()
            .filter(|b| &b.target == target)
            .cloned()
            .collect()
    }

    /// そのコマンドに選べる scope。固有 scope が `Any` なら 3 通り、`List` / `Tree` 専用は平らな節だけ。
    pub fn allowed_choices(target: &Target) -> &'static [ScopeChoice] {
        match target.intrinsic_scope() {
            Scope::Any => &[ScopeChoice::Both, ScopeChoice::List, ScopeChoice::Tree],
            Scope::List | Scope::Tree => &[ScopeChoice::Both],
        }
    }

    /// 割当の可否と、置き換えられる既存束縛を調べる（draft は変えない）。
    pub fn check(&self, seq: KeySeq, choice: ScopeChoice, target: &Target) -> AssignCheck {
        if let Some(rejection) = self.reject(seq, choice, target) {
            return AssignCheck {
                rejection: Some(rejection),
                displaced: Vec::new(),
            };
        }
        let mut scratch = self.bindings.clone();
        let displaced = place(
            &mut scratch,
            new_binding(seq, choice, target),
            choice == ScopeChoice::Both,
        );
        AssignCheck {
            rejection: None,
            displaced,
        }
    }

    /// 割り当てる。新しい割当が勝ち、同じキーの既存束縛とプレフィックス衝突は除去・付け替える。
    pub fn assign(
        &mut self,
        seq: KeySeq,
        choice: ScopeChoice,
        target: Target,
    ) -> Result<(), Rejection> {
        if let Some(rejection) = self.reject(seq, choice, &target) {
            return Err(rejection);
        }
        place(
            &mut self.bindings,
            new_binding(seq, choice, &target),
            choice == ScopeChoice::Both,
        );
        Ok(())
    }

    /// 完全一致の 1 件を除去する。
    pub fn remove(&mut self, binding: &DraftBinding) {
        if let Some(i) = self.bindings.iter().position(|b| b == binding) {
            self.bindings.remove(i);
        }
    }

    /// そのコマンドの束縛を既定へ戻す。既定の各束縛は scope / strict のまま、他コマンドとの衝突を
    /// 除去してから足す。
    pub fn reset_command(&mut self, target: &Target) {
        self.bindings.retain(|b| &b.target != target);
        for d in self.defaults_for(target) {
            place(&mut self.bindings, d, false);
        }
    }

    pub fn reset_all(&mut self) {
        self.bindings = self.defaults.clone();
    }

    /// 開いた時点から（順序を無視して）変わったか。
    pub fn is_dirty(&self) -> bool {
        !same_multiset(&self.bindings, &self.initial)
    }

    /// 既定との差分から `[keybindings]` を作る。差分が無ければ `None`（節ごと書かない）。
    pub fn to_entries(&self) -> Option<BTreeMap<String, KeybindingEntry>> {
        let mut seqs: Vec<KeySeq> = Vec::new();
        for b in self.defaults.iter().chain(&self.bindings) {
            if !seqs.contains(&b.seq) {
                seqs.push(b.seq);
            }
        }

        let mut flat: BTreeMap<String, KeybindingEntry> = BTreeMap::new();
        let mut list: BTreeMap<String, String> = BTreeMap::new();
        let mut tree: BTreeMap<String, String> = BTreeMap::new();

        for seq in seqs {
            let d = group(&self.defaults, seq);
            let e = group(&self.bindings, seq);
            if same_multiset(&d, &e) {
                continue;
            }
            let plan = choose_plan(&d, &e, seq);
            let key = seq.to_config_key();
            match &plan.flat {
                Some(Val::Disable) => {
                    flat.insert(key.clone(), KeybindingEntry::Command(String::new()));
                }
                Some(Val::Set(t)) => {
                    flat.insert(key.clone(), KeybindingEntry::Command(t.config_name()));
                }
                None => {}
            }
            for (map, val) in [(&mut list, &plan.list), (&mut tree, &plan.tree)] {
                match val {
                    Some(Val::Disable) => {
                        map.insert(key.clone(), String::new());
                    }
                    Some(Val::Set(t)) => {
                        map.insert(key.clone(), t.config_name());
                    }
                    None => {}
                }
            }
        }

        if !list.is_empty() {
            flat.insert("list".to_string(), KeybindingEntry::Section(list));
        }
        if !tree.is_empty() {
            flat.insert("tree".to_string(), KeybindingEntry::Section(tree));
        }
        (!flat.is_empty()).then_some(flat)
    }

    fn reject(&self, seq: KeySeq, choice: ScopeChoice, target: &Target) -> Option<Rejection> {
        if parse::is_reserved_with(seq.first, self.isearch) {
            return Some(Rejection::Reserved);
        }
        if seq.then.is_some_and(|t| t.key == VK_ESCAPE.0) {
            return Some(Rejection::EscapeAsSecond);
        }
        if !Self::allowed_choices(target).contains(&choice) {
            return Some(Rejection::ScopeNotAllowed);
        }
        None
    }
}

/// 実効表を draft の列へ。名指し帯の id はエイリアスへ引き直す。
fn drafts_from(eff: &Effective) -> Vec<DraftBinding> {
    eff.table
        .iter()
        .filter_map(|b| {
            let target = match menu::user_alias_cmd_slot(b.command) {
                Some(slot) => Target::User(eff.user_aliases.get(slot)?.clone()),
                None => Target::Builtin(b.command),
            };
            Some(DraftBinding {
                seq: KeySeq {
                    first: b.chord,
                    then: b.then,
                },
                scope: b.scope,
                strict: b.strict_scope,
                target,
            })
        })
        .collect()
}

fn new_binding(seq: KeySeq, choice: ScopeChoice, target: &Target) -> DraftBinding {
    let (scope, strict) = match choice {
        ScopeChoice::Both => (target.intrinsic_scope(), false),
        ScopeChoice::List => (Scope::List, true),
        ScopeChoice::Tree => (Scope::Tree, true),
    };
    DraftBinding {
        seq,
        scope,
        strict,
        target: target.clone(),
    }
}

/// `hits` に当たる束縛のうち `scope` と重なるものを除去する。`scope` が `Any` なら全 scope。
/// `List` / `Tree` なら、その scope を除去し、`Any` は反対側へ strict で付け替える
/// （[`merge::remove_scope_binding`] と同じ規則）。除去・付け替えた元の束縛を `displaced` へ積む。
fn remove_overlapping(
    bindings: &mut Vec<DraftBinding>,
    scope: Scope,
    hits: impl Fn(&KeySeq) -> bool,
    displaced: &mut Vec<DraftBinding>,
) {
    let mut kept = Vec::with_capacity(bindings.len());
    for mut b in std::mem::take(bindings) {
        if !hits(&b.seq) {
            kept.push(b);
        } else if scope == Scope::Any || b.scope == scope {
            displaced.push(b);
        } else if b.scope == Scope::Any {
            displaced.push(b.clone());
            b.scope = merge::opposite_scope(scope);
            b.strict = true;
            kept.push(b);
        } else {
            kept.push(b);
        }
    }
    *bindings = kept;
}

/// 新しい束縛を置く。同じキーの既存と二段のプレフィックス衝突を除いてから追加する。
/// `flat_all` が真なら同じキーを全 scope 除去する（平らな節の意味）。除去・付け替えた束縛を返す
/// （新しい束縛と同じ target・キー・scope のものは除く）。
fn place(bindings: &mut Vec<DraftBinding>, new: DraftBinding, flat_all: bool) -> Vec<DraftBinding> {
    let mut displaced = Vec::new();
    let seq = new.seq;
    let same_scope = if flat_all { Scope::Any } else { new.scope };
    remove_overlapping(bindings, same_scope, |s| *s == seq, &mut displaced);
    match seq.then {
        // 二段: 1 打目と同じ chord の単打を外す。
        Some(_) => remove_overlapping(
            bindings,
            new.scope,
            |s| s.then.is_none() && s.first == seq.first,
            &mut displaced,
        ),
        // 単打: それを 1 打目に持つ二段を外す。
        None => remove_overlapping(
            bindings,
            new.scope,
            |s| s.then.is_some() && s.first == seq.first,
            &mut displaced,
        ),
    }
    displaced.retain(|b| !(b.target == new.target && b.seq == new.seq && b.scope == new.scope));
    bindings.push(new);
    displaced
}

fn group(bindings: &[DraftBinding], seq: KeySeq) -> Vec<DraftBinding> {
    bindings.iter().filter(|b| b.seq == seq).cloned().collect()
}

fn same_multiset(a: &[DraftBinding], b: &[DraftBinding]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut rest = b.to_vec();
    for x in a {
        match rest.iter().position(|y| y == x) {
            Some(i) => {
                rest.swap_remove(i);
            }
            None => return false,
        }
    }
    true
}

/// 1 つのキーに書く値。
#[derive(Clone, Debug)]
enum Val {
    /// 空文字列（無効化）。
    Disable,
    Set(Target),
}

/// 1 グループ（同じキー列）の書き方。`None` はその節に書かない。
#[derive(Clone, Debug, Default)]
struct Plan {
    flat: Option<Val>,
    list: Option<Val>,
    tree: Option<Val>,
}

/// merge がこのグループへ当てる手順（平らな値 → list → tree）を既定側 `d` から模擬する。
fn simulate(d: &[DraftBinding], seq: KeySeq, plan: &Plan) -> Vec<DraftBinding> {
    let mut state = d.to_vec();
    match &plan.flat {
        Some(Val::Disable) => state.clear(),
        Some(Val::Set(t)) => {
            state.clear();
            state.push(DraftBinding {
                seq,
                scope: t.intrinsic_scope(),
                strict: false,
                target: t.clone(),
            });
        }
        None => {}
    }
    for (section, val) in [(Scope::List, &plan.list), (Scope::Tree, &plan.tree)] {
        let mut sink = Vec::new();
        match val {
            Some(Val::Disable) => remove_overlapping(&mut state, section, |_| true, &mut sink),
            Some(Val::Set(t)) => {
                let scope = t.intrinsic_scope();
                // merge は反対側専用のコマンドを節へ割り当てない（警告して無視）。
                if scope != Scope::Any && scope != section {
                    continue;
                }
                remove_overlapping(&mut state, section, |_| true, &mut sink);
                state.push(DraftBinding {
                    seq,
                    scope: section,
                    strict: true,
                    target: t.clone(),
                });
            }
            None => {}
        }
    }
    state
}

/// 候補を順に試し、模擬結果が `e` と一致した最初の書き方を返す。
fn choose_plan(d: &[DraftBinding], e: &[DraftBinding], seq: KeySeq) -> Plan {
    let strict_at = |scope: Scope| e.iter().find(|b| b.strict && b.scope == scope);
    let non_strict: Vec<&DraftBinding> = e.iter().filter(|b| !b.strict).collect();
    let set_of = |b: Option<&DraftBinding>| b.map(|b| Val::Set(b.target.clone()));

    let mut candidates: Vec<Plan> = Vec::new();
    // 1) 平らな ""。
    if e.is_empty() {
        candidates.push(Plan {
            flat: Some(Val::Disable),
            ..Plan::default()
        });
    }
    // 2) 平らな名前。
    if let [only] = e
        && !only.strict
        && only.scope == only.target.intrinsic_scope()
    {
        candidates.push(Plan {
            flat: Some(Val::Set(only.target.clone())),
            ..Plan::default()
        });
    }
    // 3) 節だけ。strict な束縛は節へ、既定にあって無くなった scope は節 ""。
    let section_only = |scope: Scope| match strict_at(scope) {
        Some(b) if d.contains(b) => None,
        Some(b) => Some(Val::Set(b.target.clone())),
        None if d.iter().any(|x| x.scope == scope) && !e.iter().any(|x| x.scope == scope) => {
            Some(Val::Disable)
        }
        None => None,
    };
    candidates.push(Plan {
        flat: None,
        list: section_only(Scope::List),
        tree: section_only(Scope::Tree),
    });
    // 4) 平らな名前（非 strict の 1 件）＋節。
    if let [one] = non_strict.as_slice() {
        candidates.push(Plan {
            flat: Some(Val::Set(one.target.clone())),
            list: set_of(strict_at(Scope::List)),
            tree: set_of(strict_at(Scope::Tree)),
        });
    }
    // 5) 平らな ""＋節。
    let fallback = Plan {
        flat: Some(Val::Disable),
        list: set_of(strict_at(Scope::List)),
        tree: set_of(strict_at(Scope::Tree)),
    };
    candidates.push(fallback.clone());

    for plan in candidates {
        if same_multiset(&simulate(d, seq, &plan), e) {
            return plan;
        }
    }
    log::warn!(
        "keymap_draft: '{}' の束縛を [keybindings] へ符号化できませんでした。近似で書き出します。",
        seq.display()
    );
    debug_assert!(false, "キー '{}' の符号化が往復しない", seq.display());
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;
    use crate::presentation::keyboard::constants::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F2, VK_F5};

    /// `J` は既定未割当（constants に定数が無い）。
    const KEY_J: u16 = b'J' as u16;

    fn one(chord: Chord) -> KeySeq {
        KeySeq {
            first: chord,
            then: None,
        }
    }

    fn two(first: Chord, then: Chord) -> KeySeq {
        KeySeq {
            first,
            then: Some(then),
        }
    }

    fn builtin(id: usize) -> Target {
        Target::Builtin(id)
    }

    /// 既定に無い手書きの `[keybindings]` を持つ設定。
    fn hand_written_config() -> AppConfig {
        let mut map = BTreeMap::new();
        map.insert(
            "J".to_string(),
            KeybindingEntry::Command("new_folder".into()),
        );
        map.insert("F2".to_string(), KeybindingEntry::Command(String::new()));
        AppConfig {
            keybindings: Some(map),
            ..Default::default()
        }
    }

    fn config_with_user() -> AppConfig {
        AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("My Tool".into()),
                alias: Some("mytool".into()),
                program: Some("tool.exe".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    fn us_config() -> AppConfig {
        AppConfig {
            keyboard_layout: Some("us".into()),
            ..Default::default()
        }
    }

    /// draft の `to_entries` を設定へ入れて読み直した draft。
    fn reload(config: &AppConfig, draft: &KeymapDraft) -> KeymapDraft {
        let mut c = config.clone();
        c.keybindings = draft.to_entries();
        KeymapDraft::from_config(&c)
    }

    fn assert_round_trip(config: &AppConfig, draft: &KeymapDraft, label: &str) {
        let back = reload(config, draft);
        assert!(
            same_multiset(draft.bindings(), back.bindings()),
            "{label}: 往復で束縛が変わった\n draft={:#?}\n back={:#?}",
            draft.bindings(),
            back.bindings()
        );
    }

    /// 符号化の取り違え（平らな値と節の選択・Any の分割・二段・ユーザーエイリアス・配列別既定）で落ちる。
    #[test]
    fn round_trips_through_build_effective() {
        let mut configs: Vec<(&str, AppConfig)> = vec![
            ("default", AppConfig::default()),
            ("us", us_config()),
            ("hand_written", hand_written_config()),
            ("user", config_with_user()),
        ];
        let mut us_user = config_with_user();
        us_user.keyboard_layout = Some("us".into());
        configs.push(("us_user", us_user));

        type Op = fn(&mut KeymapDraft);
        let ops: Vec<(&str, Op)> = vec![
            ("flat assign", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_DIR_NEW),
                )
                .unwrap();
            }),
            ("flat steals default key", |d| {
                d.assign(
                    one(Chord::plain(VK_F2.0)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("list section on Any key", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("tree section on Any key", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("both sections split Any", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("section on fresh key", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("section over scoped default", |d| {
                // I は List（IDM_FILE_INFO）と Tree（IDM_TREE_INFO）に別々の既定がある。
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("flat over scoped defaults", |d| {
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("two-stroke", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(KEY_K)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("two-stroke on existing single prefix", |d| {
                d.assign(
                    two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("scoped two-stroke on Any single", |d| {
                d.assign(
                    two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
                    ScopeChoice::List,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("single on existing prefix", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(KEY_K)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("remove default", |d| {
                // 手書き設定が F2 を無効化済みなら何もしない。
                if let Some(b) = d
                    .bindings_for(&builtin(menu::IDM_EDIT_RENAME_INLINE))
                    .first()
                    .cloned()
                {
                    d.remove(&b);
                }
            }),
            ("remove scoped default", |d| {
                let b = d.bindings_for(&builtin(menu::IDM_TREE_INFO))[0].clone();
                d.remove(&b);
            }),
            ("remove one of split", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                let b = d.bindings_for(&builtin(menu::IDM_DIR_NEW))[0].clone();
                d.remove(&b);
            }),
            ("reset_command after steal", |d| {
                d.assign(
                    one(Chord::plain(VK_F2.0)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.reset_command(&builtin(menu::IDM_EDIT_RENAME_INLINE));
            }),
            ("reset_command scoped", |d| {
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.reset_command(&builtin(menu::IDM_FILE_INFO));
            }),
            ("user alias flat", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
            ("user alias section", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
            ("user alias two-stroke", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(VK_F5.0)),
                    ScopeChoice::Both,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
        ];

        for (cname, config) in &configs {
            for (oname, op) in &ops {
                // 既定の alias が無い設定では User の割当は reject されないが読み直しで消えるので除く。
                if oname.starts_with("user") && !cname.contains("user") {
                    continue;
                }
                let mut draft = KeymapDraft::from_config(config);
                op(&mut draft);
                assert_round_trip(config, &draft, &format!("{cname} / {oname}"));
            }
        }
    }

    /// 無操作で dirty になる（初期化で既定と初期を取り違える）と落ちる。手書きの keybindings があっても同じ。
    #[test]
    fn untouched_draft_is_not_dirty() {
        assert!(!KeymapDraft::from_config(&AppConfig::default()).is_dirty());
        assert!(!KeymapDraft::from_config(&hand_written_config()).is_dirty());
        assert!(!KeymapDraft::from_config(&us_config()).is_dirty());
    }

    /// 割当で dirty になり、同じ内容へ戻すと（順序が変わっても）dirty でなくなる。
    #[test]
    fn dirty_follows_content_not_order() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        d.assign(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            builtin(menu::IDM_DIR_NEW),
        )
        .unwrap();
        assert!(d.is_dirty());
        d.reset_all();
        assert!(!d.is_dirty());
    }

    /// reset_all が手書きの上書きを残す（既定へ戻さない）と落ちる。
    #[test]
    fn reset_all_yields_no_entries() {
        let mut d = KeymapDraft::from_config(&hand_written_config());
        assert!(d.to_entries().is_some(), "手書き入りは既定との差分がある");
        d.reset_all();
        assert!(d.to_entries().is_none());
    }

    /// US 配列の載せ替え済み既定が差分として書き出されると落ちる。
    #[test]
    fn us_layout_default_produces_no_diff() {
        assert!(
            KeymapDraft::from_config(&us_config())
                .to_entries()
                .is_none()
        );
    }

    /// 割当が既存を置き換えず、または置き換えを報告しないと落ちる。
    #[test]
    fn assign_replaces_and_reports_displaced() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let f2 = one(Chord::plain(VK_F2.0));
        let rename = builtin(menu::IDM_EDIT_RENAME_INLINE);
        let check = d.check(f2, ScopeChoice::Both, &builtin(menu::IDM_FILE_NEW));
        assert_eq!(check.rejection, None);
        assert_eq!(check.displaced.len(), 1);
        assert_eq!(check.displaced[0].target, rename);
        assert!(
            !d.bindings_for(&rename).is_empty(),
            "check は draft を変えない"
        );

        d.assign(f2, ScopeChoice::Both, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        assert!(d.bindings_for(&rename).iter().all(|b| b.seq != f2));
        assert!(
            d.bindings_for(&builtin(menu::IDM_FILE_NEW))
                .iter()
                .any(|b| b.seq == f2)
        );
    }

    /// 単打を既存プレフィックス上へ置いても二段が残る（プレフィックス勝ちの逆）と落ちる。
    #[test]
    fn single_on_a_prefix_removes_the_sequence() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let seq2 = two(Chord::plain(KEY_J), Chord::plain(KEY_K));
        d.assign(seq2, ScopeChoice::Both, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        let check = d.check(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            &builtin(menu::IDM_EDIT_COPY),
        );
        assert_eq!(check.displaced.len(), 1);
        d.assign(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            builtin(menu::IDM_EDIT_COPY),
        )
        .unwrap();
        assert!(d.bindings().iter().all(|b| b.seq != seq2));
    }

    /// 二段を既存の単打の上へ置いても単打が残ると落ちる。
    #[test]
    fn sequence_removes_the_single_on_its_prefix() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let k = one(Chord::plain(KEY_K));
        assert!(d.bindings().iter().any(|b| b.seq == k));
        d.assign(
            two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
            ScopeChoice::Both,
            builtin(menu::IDM_EDIT_COPY),
        )
        .unwrap();
        assert!(d.bindings().iter().all(|b| b.seq != k));
    }

    /// Any の既定キーを片側の節で奪ったとき、元コマンドが反対側へ strict で残らないと落ちる。
    #[test]
    fn scoped_assign_splits_any() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let k = one(Chord::plain(KEY_K));
        d.assign(k, ScopeChoice::List, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        let dir_new = d.bindings_for(&builtin(menu::IDM_DIR_NEW));
        assert!(
            dir_new
                .iter()
                .any(|b| b.seq == k && b.scope == Scope::Tree && b.strict),
            "{dir_new:?}"
        );
        let new_file = d.bindings_for(&builtin(menu::IDM_FILE_NEW));
        assert!(
            new_file
                .iter()
                .any(|b| b.seq == k && b.scope == Scope::List && b.strict)
        );
    }

    /// 予約キー・2 打目 Esc を受け付けてしまうと落ちる。
    #[test]
    fn reserved_and_escape_second_are_rejected() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let t = builtin(menu::IDM_FILE_NEW);
        assert_eq!(
            d.assign(one(Chord::ctrl(KEY_K)), ScopeChoice::Both, t.clone()),
            Err(Rejection::Reserved)
        );
        assert_eq!(
            d.assign(
                two(Chord::plain(KEY_X), Chord::plain(VK_ESCAPE.0)),
                ScopeChoice::Both,
                t.clone()
            ),
            Err(Rejection::EscapeAsSecond)
        );
        assert_eq!(
            d.check(one(Chord::ctrl(KEY_K)), ScopeChoice::Both, &t)
                .rejection,
            Some(Rejection::Reserved)
        );
        assert!(!d.is_dirty());
    }

    /// List 専用コマンドへ Tree の選択を許すと落ちる。
    #[test]
    fn list_only_command_cannot_take_tree_choice() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let list_only = builtin(menu::IDM_FILE_INFO);
        assert_eq!(list_only.intrinsic_scope(), Scope::List);
        assert_eq!(
            KeymapDraft::allowed_choices(&list_only),
            &[ScopeChoice::Both]
        );
        assert_eq!(
            d.assign(one(Chord::plain(KEY_J)), ScopeChoice::Tree, list_only),
            Err(Rejection::ScopeNotAllowed)
        );
    }

    /// 文字列化が parse と往復しない、または二段の連結が空白 1 つでないと落ちる。
    #[test]
    fn key_seq_config_key_round_trips() {
        let s = two(Chord::ctrl(KEY_X), Chord::shift(KEY_K));
        assert_eq!(s.to_config_key(), "Ctrl+X Shift+K");
        assert_eq!(
            parse::parse_key_sequence(&s.to_config_key()).unwrap(),
            (s.first, s.then)
        );
    }
}
