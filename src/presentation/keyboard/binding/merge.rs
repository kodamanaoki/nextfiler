//! 既定束縛表（[`BINDINGS`](super::BINDINGS)）へ設定ファイル `[keybindings]` を重ねて
//! 実効束縛表を作る（#41）。
//!
//! ## 上書きセマンティクス
//!
//! 設定は `"chord" = "コマンド名"` のマップ（平らな節）と、その後に重ねる文脈別のサブテーブル
//! `[keybindings.list]` / `[keybindings.tree]`（#1351）からなる。記載のない chord は既定のまま。
//!
//! **平らな節**: 1 つの chord を指定すると、その chord は **全フォーカス文脈で再定義**される
//! （既定のその chord 束縛を全 scope 除去してから、コマンド名の固有 scope で 1 件追加する）。
//! 「そのキーが何をするか」を宣言するモデルで、リスト / ツリーで別コマンドにしたいときは
//! 下のセクションを使う。
//!
//! **セクション**: 平らな節をすべて重ねたあとに `list` → `tree` の順で重ねる（同じ chord を
//! 平らな節とセクションが触れば**セクションが勝つ**）。セクションに書いた chord は
//! **その scope だけ**を置き換える:
//! - 同じ chord の、その scope の束縛を除去する。同じ chord に `Scope::Any` の束縛があれば、
//!   反対側の scope（List ↔ Tree）へ付け替えて残す（`scoped` と `Any` が同じ chord に同居しない
//!   不変条件を保つ）。付け替えた片割れは `strict_scope`。
//! - 新しい束縛は `scope = その節の scope`・`strict_scope = true`（横取りレーンが反対側のビューでは
//!   このキーを奪わない）。
//! - 値が空文字列ならその scope だけを無効化する（`Any` は上記のとおり片割れが残る）。
//! - コマンドの固有 scope が `Any` かその節の scope なら可。反対側専用のコマンドは警告して無視する。
//!   ユーザー定義コマンド（scope は `Any`）は可。
//! - `list` / `tree` 以外の節名は警告して無視する。
//!
//! ## 二段ストローク（#1351）
//!
//! キーは `"X K"`（空白区切り・2 打まで）と書ける（平らな節にもセクションにも）。パースは
//! [`parse::parse_key_sequence`]。上書き・無効化・重複の単位は chord 単独ではなく
//! **(1 打目, 2 打目)**——`"X"` の上書きや空値は単打の `X` だけを触り、`"X K"` を触らない。
//! - 1 打目は単打と同じく予約キー（[`parse::is_reserved_with`]）なら警告して無視する。
//!   **2 打目は `Esc`（取消に使う）だけを弾く**。`Enter` / `Tab` / `Ctrl`+英字は 1 打目ではないので可。
//! - **同じ 1 打目の単打とは共存できず、プレフィックスが勝つ。** すべての節を重ねたあとに
//!   `sweep_prefix_conflicts` を 1 回だけ走らせ、二段束縛と scope が重なる単打を除去する
//!   （`Any` の二段は全 scope の単打、`List` / `Tree` の二段はその scope の単打。単打が `Any` なら
//!   反対側へ付け替えて `strict_scope` で残す）。書いた順・BTreeMap の巡回順に依存しない。
//!
//! ## ユーザー定義コマンドの名指し（#1344）
//!
//! 内蔵コマンド名で引けなかった値は、`[[user_commands]]` に付けたエイリアスとして解決する
//! （[`user_entries::find_by_alias`]）。ただし束縛値には**登録の並び順 index を焼き込まない**。
//! 実効表は `[keybindings]` を読み直すまで据え置くので、設定ダイアログで登録を並べ替えると同じ
//! index が別の登録を指してしまう。代わりにエイリアス文字列を [`Effective::user_aliases`] へ積み、
//! その slot を [`menu::USER_ALIAS_CMD_FIRST`] の帯 id として束縛する。押下時に
//! slot → エイリアス → その時点の設定、と解決する。
//!
//! ## フォールバック（起動を妨げない）
//!
//! 次はいずれも `log::warn!` して**そのエントリだけ無視**し、他は適用する:
//! - パース不能な chord 文字列
//! - [`command_registry`](crate::presentation::command_registry) にもユーザー定義コマンドにも
//!   無いコマンド名 → その chord は既定のまま（引き当ては
//!   [`command_for_name`](super::command_for_name)。区切り `-` / `_` と大文字小文字は無視し、
//!   #1355 以前の旧名も受け付ける）
//! - 予約キー（[`parse::is_reserved_with`]。インクリメンタルサーチの起動修飾（#1380）を含む）
//!   への割当（特殊段が先に消費するため効かない）
//! - 別表記で同一 chord への重複指定（後の指定が勝つ）
//! - 名指し帯（[`menu::USER_ALIAS_CMD_CAPACITY`]）に載らない数のユーザー定義コマンド割当
//!
//! 値が空文字列のエントリはその chord を無効化する（既定束縛を除去する）。
//!
//! ## マウスジェスチャ（#1436）
//!
//! `config.toml` の `[mouse_gestures]` も同じ関数（[`build_effective`]）で解決する。
//! [`crate::domain::mouse_gesture::DEFAULT_GESTURE_BINDINGS`] を土台に `bindings` を重ね、
//! コマンド名の解決は [`resolve_target`] を共有する——ユーザー定義コマンドのエイリアス表
//! （[`Effective::user_aliases`]）は `[keybindings]` と同じ slot を使う。`mouse_gestures.enabled`
//! が偽なら [`Effective::gestures`] は空になる。
//!
//! ## コマンドバー（#2604）
//!
//! `[command_bar]` の名前解決も同じ [`resolve_target`] を通す（[`Effective::command_bar`]）。
//! ユーザー定義コマンドの slot は `[keybindings]` / ジェスチャと同じ `user_aliases` を共有する。
//! 既存の slot 番号を変えないよう、解決は最後（ジェスチャ・ダブルクリックの後）に行う。

use super::parse;
use super::{Binding, Chord, IncrementalSearchKeys, Modifiers, Scope};
use crate::domain::config::{AppConfig, KeybindingEntry, KeyboardLayout};
use crate::domain::mouse_gesture::{DEFAULT_GESTURE_BINDINGS, Gesture};
use crate::presentation::command_registry::user_entries;
use crate::presentation::components::menu;
use crate::presentation::components::toolbar::commands::{self, CommandBarLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

/// 実効束縛表と、それが名指ししたユーザー定義コマンドのエイリアス（#1344）。
#[derive(Debug, Clone, Default)]
pub struct Effective {
    /// chord → コマンド id の実効表。
    pub table: Vec<Binding>,
    /// [`menu::USER_ALIAS_CMD_FIRST`] 帯の slot 順に並んだエイリアス。押下時の解決に使う。
    pub user_aliases: Vec<String>,
    /// ジェスチャ → コマンド id の実効表（#1436）。同一ジェスチャは後勝ちで 1 件。
    pub gestures: Vec<(Gesture, usize)>,
    /// ダブルクリック時の修飾キー → コマンド id の実効表（#1737）。同一修飾は 1 件に保つ（別表記で
    /// 重なったときは表記の辞書順で後ろのものが残る。書いた順ではない——警告を出す）。
    pub double_clicks: Vec<(Modifiers, usize)>,
    /// コマンドバーの実効構成（#2604）。ユーザー定義コマンドの slot は `[keybindings]` / ジェスチャと
    /// 同じ `user_aliases` を共有する——ボタンのクリックは `WM_COMMAND` を同期 `SendMessageW` で
    /// 送るので、押した時点の版で slot が解ける。
    pub command_bar: CommandBarLayout,
}

/// 既定表を `config.toml` の `[keybindings]` で上書きした実効束縛表を作る。
///
/// 既定は [`BINDINGS`](super::BINDINGS) に `keyboard_layout` の載せ替え
/// （[`layout_moves`](super::layout_moves)、#1529）を当てたもの。`[keybindings]` が無ければ
/// それをそのまま返す。
pub fn build_effective(config: &AppConfig) -> Effective {
    let mut table: Vec<Binding> = super::BINDINGS.to_vec();
    // 配列別の既定（#1529）。`[keybindings]` より先に当てるので、利用者の明示指定が勝つ。
    let layout = KeyboardLayout::from_config_value(config.keyboard_layout.as_deref());
    for &(from, to) in super::layout_moves(layout) {
        for b in table.iter_mut().filter(|b| b.chord == from) {
            b.chord = to;
        }
    }

    // インクリメンタルサーチの起動修飾（#1380）を config から直接作る。ここではグローバル
    // [`super::isearch_keys`] を読まない——`init_from_config` はこの関数の戻り値を確定させて
    // からグローバルへ格納するため、読むと初期化前は常に既定値になる（テストからも
    // `build_effective` はグローバル無しで直接呼ばれる）。
    let isearch_keys = IncrementalSearchKeys::from_config(config);
    // 予約範囲（起動修飾 + A〜Z、Ctrl+Alt 帯を含む）に入った既定束縛を外す。設定次第で既定表の
    // Ctrl+英字束縛（例: forward="Ctrl" と明示したときの Ctrl+K/M/D/B/O/U）が丸ごと届かなくなるため。
    //
    // 外した束縛のうち #2585 で `Shift` 段から退避してきたものは、退避前の chord が予約に当たらなければ
    // そこへ戻す（[`super::LEGACY_SHIFT_FALLBACKS`]）。`Ctrl` を選び続ける利用者は `Shift` 段が
    // 空いているので、#2585 より前の割当がそのまま使える。警告は出さない——利用者が書いた行ではない。
    let mut restored: Vec<Binding> = Vec::new();
    table.retain(|b| {
        if !parse::is_reserved_with(b.chord, isearch_keys) {
            return true;
        }
        log::info!(
            "incremental_search: 既定束縛 {:?} が起動修飾の予約範囲に入ったため外します。",
            b.chord
        );
        if let Some(&(_, legacy)) = super::LEGACY_SHIFT_FALLBACKS
            .iter()
            .find(|(moved, _)| *moved == b.chord)
            && !parse::is_reserved_with(legacy, isearch_keys)
        {
            restored.push(Binding {
                chord: legacy,
                ..b.clone()
            });
        }
        false
    });
    table.extend(restored);

    let mut user_aliases: Vec<String> = Vec::new();

    if let Some(overrides) = config.keybindings.as_ref() {
        // BTreeMap なのでキー順は決定的。
        let mut seen: Vec<(Chord, Option<Chord>)> = Vec::new();
        for (chord_str, entry) in overrides {
            // サブテーブルは平らな値をすべて重ねたあとに `apply_section` で当てる（#1351）。
            let command_name = match entry {
                KeybindingEntry::Command(name) => name,
                KeybindingEntry::Section(_) => {
                    if section_scope(chord_str).is_none() {
                        log::warn!(
                            "keybindings: 不明な節 '[keybindings.{chord_str}]'（list / tree のみ）。この節を無視します。"
                        );
                    }
                    continue;
                }
            };
            let (chord, then) = match parse::parse_key_sequence(chord_str) {
                Ok(c) => c,
                Err(msg) => {
                    log::warn!("keybindings: {msg} をパースできません。このエントリを無視します。");
                    continue;
                }
            };

            if seen.contains(&(chord, then)) {
                log::warn!(
                    "keybindings: chord '{chord_str}' は既出の chord と重複します。後の指定で上書きします。"
                );
            }
            seen.push((chord, then));

            let name = command_name.trim();
            if name.is_empty() {
                // 無効化: この (chord, then) の束縛を全 scope 除去する。
                table.retain(|b| !(b.chord == chord && b.then == then));
                continue;
            }

            // 内蔵コマンド名 → ユーザー定義コマンドのエイリアス（#1344）の順で引く。内蔵が先なのは
            // 語空間の衝突検査（`user_entries::resolve`）が内蔵を勝たせるのと同じ順序にするため。
            let Some((scope, command)) = resolve_target(config, name, &mut user_aliases) else {
                log::warn!(
                    "keybindings: 不明なコマンド名 '{name}'（chord '{chord_str}'）。既定へフォールバックします。"
                );
                continue;
            };

            if !key_sequence_allowed("keybindings", chord_str, chord, then, isearch_keys) {
                continue;
            }

            // 有効な上書き: この (chord, then) の既定束縛を全 scope 除去してから、固有 scope で 1 件追加。
            table.retain(|b| !(b.chord == chord && b.then == then));
            table.push(Binding {
                chord,
                scope,
                command,
                strict_scope: false,
                then,
            });
        }

        // 文脈別の節（#1351）。平らな値のあとに list → tree の順で重ねるので、同じ chord を
        // 触れば節が勝つ。
        for section_scope in [Scope::List, Scope::Tree] {
            for (name, entry) in overrides {
                if let KeybindingEntry::Section(entries) = entry
                    && self::section_scope(name) == Some(section_scope)
                {
                    apply_section(
                        config,
                        &mut table,
                        section_scope,
                        entries,
                        isearch_keys,
                        &mut user_aliases,
                    );
                }
            }
        }
    }

    // 二段ストロークのプレフィックスと衝突する単打を、全節を重ねたあとに 1 度だけ掃除する。
    sweep_prefix_conflicts(&mut table);

    let gestures = resolve_gestures(config, &mut user_aliases);
    let double_clicks = resolve_double_clicks(config, &mut user_aliases);
    // 既存の slot 番号を変えないよう最後に解決する。
    let command_bar = commands::resolve_layout(config.command_bar.as_ref(), |name| {
        resolve_target(config, name, &mut user_aliases).map(|(_, id)| id)
    });

    Effective {
        table,
        user_aliases,
        gestures,
        double_clicks,
        command_bar,
    }
}

/// `[keybindings]` のサブテーブル名から scope を引く。`list` / `tree` 以外は `None`。
pub(super) fn section_scope(name: &str) -> Option<Scope> {
    match name.trim().to_ascii_lowercase().as_str() {
        "list" => Some(Scope::List),
        "tree" => Some(Scope::Tree),
        _ => None,
    }
}

/// `List` ↔ `Tree` の反対側。`Any` は反対側を持たない。
pub(super) fn opposite_scope(scope: Scope) -> Scope {
    match scope {
        Scope::List => Scope::Tree,
        Scope::Tree => Scope::List,
        Scope::Any => Scope::Any,
    }
}

/// `chord` の `scope` 向け束縛だけを表から外す（#1351）。同じ chord に `Any` の束縛があれば
/// 反対側の scope へ付け替えて `strict_scope` で残す（`scoped` と `Any` が同じ chord に同居しない
/// 不変条件を保つ）。
///
/// 対象は `(chord, then)` が一致する束縛だけ（二段ストロークは 1 打目が同じでも別の束縛、#1351）。
pub(super) fn remove_scope_binding(
    table: &mut Vec<Binding>,
    chord: Chord,
    then: Option<Chord>,
    scope: Scope,
) {
    table.retain(|b| !(b.chord == chord && b.then == then && b.scope == scope));
    let other = opposite_scope(scope);
    for b in table
        .iter_mut()
        .filter(|b| b.chord == chord && b.then == then && b.scope == Scope::Any)
    {
        b.scope = other;
        b.strict_scope = true;
    }
}

/// 1 打目が予約キー、または 2 打目が `Esc`（取消に使う）なら警告して `false`（#1351）。
///
/// 2 打目は予約検査（[`parse::is_reserved_with`]）にかけない: `Enter` / `Tab` / `Ctrl`+英字は
/// 特殊段が単打として先に消費するキーだが、プレフィックスの後ろでは dispatch が 2 打目として拾う。
fn key_sequence_allowed(
    label: &str,
    chord_str: &str,
    chord: Chord,
    then: Option<Chord>,
    isearch_keys: IncrementalSearchKeys,
) -> bool {
    if parse::is_reserved_with(chord, isearch_keys) {
        log::warn!(
            "{label}: chord '{chord_str}' は予約キーのため割当は反映されません。無視します。"
        );
        return false;
    }
    if then.is_some_and(|t| t.key == VK_ESCAPE.0) {
        log::warn!(
            "{label}: chord '{chord_str}' の 2 打目 Esc は取消に使うため割当は反映されません。無視します。"
        );
        return false;
    }
    true
}

/// 二段ストロークのプレフィックスと scope が重なる単打束縛を表から外す（#1351）。
///
/// プレフィックスが勝つ。二段束縛 `(p, scope s)` について、1 打目 `p` と同じ chord の単打を:
/// - `s` が `Any` なら全 scope 分除去する。
/// - `s` が `List` / `Tree` なら、その scope の単打は除去、`Any` の単打は反対側へ付け替えて
///   `strict_scope` で残す（[`remove_scope_binding`]）。反対側専用の単打は残す。
///
/// 全節を重ねたあとに 1 回だけ呼ぶので、書いた順・BTreeMap の巡回順（`"X"` < `"X K"`）に
/// 依存しない。
fn sweep_prefix_conflicts(table: &mut Vec<Binding>) {
    let prefixes: Vec<(Chord, Scope)> = table
        .iter()
        .filter(|b| b.then.is_some())
        .map(|b| (b.chord, b.scope))
        .collect();
    for (prefix, scope) in prefixes {
        let overlaps = |b: &Binding| {
            b.then.is_none()
                && b.chord == prefix
                && (scope == Scope::Any || b.scope == scope || b.scope == Scope::Any)
        };
        if !table.iter().any(overlaps) {
            continue;
        }
        log::warn!(
            "keybindings: '{}' は二段ストロークの 1 打目に使われているため、同じキーの単打の割当（{scope:?}）を外します。",
            parse::display_chord(prefix)
        );
        if scope == Scope::Any {
            table.retain(|b| !(b.then.is_none() && b.chord == prefix));
        } else {
            remove_scope_binding(table, prefix, None, scope);
        }
    }
}

/// `[keybindings.list]` / `[keybindings.tree]`（`section`）の 1 節を表へ重ねる（#1351）。
///
/// 節の chord は `section` の scope だけを置き換える。反対側専用のコマンド・予約キー・
/// パース不能・不明なコマンド名は平らな節と同じく `log::warn!` してそのエントリだけ無視する。
fn apply_section(
    config: &AppConfig,
    table: &mut Vec<Binding>,
    section: Scope,
    entries: &std::collections::BTreeMap<String, String>,
    isearch_keys: IncrementalSearchKeys,
    user_aliases: &mut Vec<String>,
) {
    for (chord_str, command_name) in entries {
        let (chord, then) = match parse::parse_key_sequence(chord_str) {
            Ok(c) => c,
            Err(msg) => {
                log::warn!(
                    "keybindings.{section:?}: {msg} をパースできません。このエントリを無視します。"
                );
                continue;
            }
        };

        let name = command_name.trim();
        if name.is_empty() {
            remove_scope_binding(table, chord, then, section);
            continue;
        }

        let Some((scope, command)) = resolve_target(config, name, user_aliases) else {
            log::warn!(
                "keybindings.{section:?}: 不明なコマンド名 '{name}'（chord '{chord_str}'）。既定へフォールバックします。"
            );
            continue;
        };

        if scope != Scope::Any && scope != section {
            log::warn!(
                "keybindings.{section:?}: '{name}' は {scope:?} 専用コマンドのため、この節には割り当てられません（chord '{chord_str}'）。無視します。"
            );
            continue;
        }

        if !key_sequence_allowed(
            &format!("keybindings.{section:?}"),
            chord_str,
            chord,
            then,
            isearch_keys,
        ) {
            continue;
        }

        remove_scope_binding(table, chord, then, section);
        table.push(Binding {
            chord,
            scope: section,
            command,
            strict_scope: true,
            then,
        });
    }
}

/// `config.toml` の `[mouse_gestures]` を既定へ重ねたジェスチャ実効表（#1436）。
///
/// 無効化（`mouse_gestures_enabled() == false`）なら空表。既定表
/// （[`DEFAULT_GESTURE_BINDINGS`]）へ `bindings` を重ねる。値が空白のみのエントリはその
/// ジェスチャの割当を除去し、コマンド名の解決は `[keybindings]` と共通の [`resolve_target`] を
/// 使う（同じユーザー定義コマンドのエイリアスは同じ slot になる）。
fn resolve_gestures(config: &AppConfig, aliases: &mut Vec<String>) -> Vec<(Gesture, usize)> {
    if !config.mouse_gestures_enabled() {
        return Vec::new();
    }

    let mut resolved: Vec<(Gesture, usize)> = Vec::new();

    for &(notation, command_name) in DEFAULT_GESTURE_BINDINGS {
        let gesture = Gesture::parse(notation).expect("既定のジェスチャ表記は常に妥当");
        let Some((_, command)) = resolve_target(config, command_name, aliases) else {
            continue;
        };
        upsert_gesture(&mut resolved, gesture, command);
    }

    if let Some(overrides) = config
        .mouse_gestures
        .as_ref()
        .and_then(|c| c.bindings.as_ref())
    {
        for (notation, command_name) in overrides {
            let gesture = match Gesture::parse(notation) {
                Ok(g) => g,
                Err(msg) => {
                    log::warn!(
                        "mouse_gestures: '{notation}' をパースできません（{msg}）。このエントリを無視します。"
                    );
                    continue;
                }
            };

            let name = command_name.trim();
            if name.is_empty() {
                resolved.retain(|(g, _)| *g != gesture);
                continue;
            }

            let Some((_, command)) = resolve_target(config, name, aliases) else {
                log::warn!(
                    "mouse_gestures: 不明なコマンド名 '{name}'（ジェスチャ '{notation}'）。無視します。"
                );
                continue;
            };
            upsert_gesture(&mut resolved, gesture, command);
        }
    }

    resolved
}

/// `resolved` の中の同一ジェスチャを 1 件に保ちながら (gesture, command) を反映する。
/// 既出なら値を置き換え（後勝ち）、無ければ追加する。
fn upsert_gesture(resolved: &mut Vec<(Gesture, usize)>, gesture: Gesture, command: usize) {
    if let Some(slot) = resolved.iter().position(|(g, _)| *g == gesture) {
        resolved[slot].1 = command;
    } else {
        resolved.push((gesture, command));
    }
}

/// `config.toml` の `[navigation.double_click]` を解決したダブルクリック実効表（#1737）。
///
/// 「修飾キー表記 → コマンド名」を [`parse::parse_modifiers`] とコマンド名解決
/// （[`resolve_target`]、`[keybindings]` / `[mouse_gestures]` と共通）で解決する。修飾なし
/// （`"none"`/空文字列。[`parse::parse_modifiers`] が `Ok(None)`）は「割当なし」であって
/// 「割当を無効化する」ではない——項目上のダブルクリックは修飾なしでは開く/移動が既定活性の
/// ままで、この設定はそこへ**追加で**修飾キー別の割当を足すだけだから、割り当てる先が無い。
/// 解決結果の scope が [`Scope::Tree`] のコマンドは無視する（ダブルクリックは一覧専用の入口で、
/// ツリー専用コマンドは絶対に効かないため）。
fn resolve_double_clicks(config: &AppConfig, aliases: &mut Vec<String>) -> Vec<(Modifiers, usize)> {
    let mut resolved: Vec<(Modifiers, usize)> = Vec::new();

    let Some(overrides) = config
        .navigation
        .as_ref()
        .and_then(|c| c.double_click.as_ref())
    else {
        return resolved;
    };

    for (notation, command_name) in overrides {
        let mods = match parse::parse_modifiers(notation) {
            Ok(Some(m)) => m,
            Ok(None) => {
                log::warn!(
                    "navigation.double_click: '{notation}' は修飾なしのため割当を反映できません。無視します。"
                );
                continue;
            }
            Err(msg) => {
                log::warn!(
                    "navigation.double_click: '{notation}' をパースできません（{msg}）。このエントリを無視します。"
                );
                continue;
            }
        };

        let name = command_name.trim();
        if name.is_empty() {
            continue;
        }

        let Some((scope, command)) = resolve_target(config, name, aliases) else {
            log::warn!(
                "navigation.double_click: 不明なコマンド名 '{name}'（修飾 '{notation}'）。無視します。"
            );
            continue;
        };

        if scope == Scope::Tree {
            log::warn!(
                "navigation.double_click: '{name}' はツリー専用コマンドのため一覧のダブルクリックには割り当てられません（修飾 '{notation}'）。無視します。"
            );
            continue;
        }

        if let Some(slot) = resolved.iter().position(|(m, _)| *m == mods) {
            // 表は `BTreeMap` なので巡回は表記の辞書順で、書いた順ではない。どちらが残るかを
            // 利用者が予想できないので、黙って上書きせず知らせる。
            log::warn!(
                "navigation.double_click: '{notation}' は別の表記と同じ修飾キーの組です。'{name}' で上書きします。"
            );
            resolved[slot].1 = command;
        } else {
            resolved.push((mods, command));
        }
    }

    resolved
}

/// コマンド名から (scope, コマンド id) を決める。引けなければ `None`。
///
/// ユーザー定義コマンド（#1344）に当たった場合は `aliases` へ登録して、その slot の
/// [`menu::USER_ALIAS_CMD_FIRST`] 帯 id を返す。**同じエイリアスを複数の chord へ割り当てても
/// slot は 1 つ**にする（別 slot にすると、同じコマンドを指す id が複数できて `command_for` の
/// 戻り値どうしを比較できなくなる）。
///
/// scope は [`Scope::Any`] にする。ユーザー定義コマンドの実行可否は、フォーカスがどちらに
/// あるかではなく引数マクロの値が揃っているかで決まる（`UserCommandController` が起動時に
/// 判定してトーストで理由を示す）。
fn resolve_target(
    config: &AppConfig,
    name: &str,
    aliases: &mut Vec<String>,
) -> Option<(Scope, usize)> {
    if let Some(command) = super::command_for_name(name) {
        return Some((command.scope, command.id));
    }

    let entry = user_entries::find_by_alias(config, name)?;
    if let Some(slot) = aliases.iter().position(|a| *a == entry.alias) {
        return Some((Scope::Any, menu::USER_ALIAS_CMD_FIRST + slot));
    }
    if aliases.len() >= menu::USER_ALIAS_CMD_CAPACITY {
        log::warn!(
            "keybindings / mouse_gestures / command_bar: ユーザー定義コマンドへの割当が上限（{}）を超えました。'{name}' は無視します。",
            menu::USER_ALIAS_CMD_CAPACITY
        );
        return None;
    }
    aliases.push(entry.alias);
    Some((Scope::Any, menu::USER_ALIAS_CMD_FIRST + aliases.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::super::{Binding, Chord, Modifiers, Scope, command_for_in};
    use crate::domain::config::{AppConfig, KeybindingEntry, UserCommandConfig};
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::constants::*;
    use std::collections::BTreeMap;

    /// 束縛表だけを見るテスト用の薄い包み（[`super::build_effective`] は #1344 で
    /// エイリアス表も返すようになった）。
    fn build_effective(config: &AppConfig) -> Vec<Binding> {
        super::build_effective(config).table
    }

    /// keybindings マップから AppConfig を作る補助。
    fn config_with(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keybindings: Some(keybindings(pairs)),
            ..Default::default()
        }
    }

    fn keybindings(pairs: &[(&str, &str)]) -> BTreeMap<String, KeybindingEntry> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect()
    }

    /// 文字列 → 文字列のマップ（`[mouse_gestures]` / `[navigation.double_click]` 用）。
    fn string_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// エイリアス付きのユーザー定義コマンドを持つ AppConfig を作る補助（#1344）。
    fn config_with_user_commands(pairs: &[(&str, &str)], user: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keybindings: Some(keybindings(pairs)),
            user_commands: Some(
                user.iter()
                    .map(|(display, alias)| UserCommandConfig {
                        name: Some(display.to_string()),
                        alias: Some(alias.to_string()),
                        program: Some("tool.exe".to_string()),
                        ..Default::default()
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn no_config_returns_defaults() {
        let table = build_effective(&AppConfig::default());
        assert_eq!(table.len(), super::super::BINDINGS.len());
    }

    #[test]
    fn override_rebinds_chord_to_new_command() {
        // J に new_folder を割り当てる（'J' の仮想キーコードは ASCII 大文字と同じ）。
        let table = build_effective(&config_with(&[("J", "new_folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(b'J' as u16), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        // 既定の K→new_folder は残る（別 chord を触っていない）。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// `Shift` 専用の割当が横取りされて dispatch へ届く（#1494）。
    ///
    /// #1381 で見つけたときは逆で、横取り判定が `Shift` 束縛も一律に拾っていたため
    /// **単押しが巻き添えで飲み込まれていた**（`Shift+F` を割り当てると単押しの `F` も横取りされて
    /// 転送先で握りつぶされる。英字は未束縛ならリストでもツリーでも元々何も起きない——先頭文字
    /// ジャンプは無い、#2348——ので画面の差は出ないが、非英字では単押しのコントロール既定を奪う）。`Shift` レーンを分けて
    /// 解消したので、`Ctrl` 版（下）と同じ形をここでも固定する。レーンを分けずに
    /// [`intercept_in_view_of`](super::super::intercept_in_view_of) へ混ぜ戻すと、ここが落ちる。
    #[test]
    fn binding_a_shift_only_chord_reaches_dispatch_without_swallowing_the_plain_key() {
        use super::super::{intercept_in_view_of, intercept_shift_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F8;
        // `Shift`+英字はインクリメンタルサーチの予約（#2585）なので、`Shift` 専用の割当は
        // 英字でない `F8` で見る。既定では `F8` はどちらのレーンにも載らない空きキー。
        assert!(!intercept_in_view_of(
            super::super::BINDINGS,
            VK_F8.0,
            Scope::List
        ));
        assert!(!intercept_shift_in_view_of(
            super::super::BINDINGS,
            VK_F8.0,
            Scope::List
        ));

        let table = build_effective(&config_with(&[("Shift+F8", "toggle-hidden")]));
        // Shift 押下時は横取りされ、転送先の dispatch がコマンドを引ける。
        assert!(intercept_shift_in_view_of(&table, VK_F8.0, Scope::List));
        assert_eq!(
            command_for_in(&table, Chord::shift(VK_F8.0), Scope::List),
            Some(menu::IDM_VIEW_SHOW_HIDDEN)
        );
        // 単押しの `F8` は未束縛のままで、横取りもされない（コントロール既定へ素通しする）。
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F8.0), Scope::List),
            None
        );
        assert!(!intercept_in_view_of(&table, VK_F8.0, Scope::List));
    }

    /// 単押し側に束縛があるキーは、`Shift` 段の割当があっても修飾なしのレーンで拾う（#1494）。
    ///
    /// 修飾なしのレーンを「`Shift` 非押下のときだけ引く」形に変えると、`K`（新しいフォルダー）
    /// だけを割り当てた状態の `Shift+K` が横取りの手前で素通しし、[`command_for_in`] の修飾
    /// フォールバックまで届かなくなる。既定表の `Shift+C` / `Shift+M` などが無事なのも
    /// このレーンのおかげで、`Shift` レーンは**単押しが空いているとき**にだけ効く。
    #[test]
    fn plain_lane_still_covers_the_shift_step_of_a_bound_key() {
        use super::super::{intercept_in_view_of, intercept_shift_in_view_of};
        // `K` は修飾なしの束縛だけを持つ（`Shift+K` は修飾フォールバックで同じコマンド）。
        assert!(intercept_in_view_of(
            super::super::BINDINGS,
            KEY_K,
            Scope::List
        ));
        assert!(!intercept_shift_in_view_of(
            super::super::BINDINGS,
            KEY_K,
            Scope::List
        ));
        assert_eq!(
            command_for_in(super::super::BINDINGS, Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// `Ctrl` 専用の割当が横取りされて dispatch へ届く（#1574）。
    ///
    /// かつては横取り判定が `Ctrl` 束縛を一律に除外していたため、`Ctrl+F6` のように**そのキーに
    /// 非 `Ctrl` 束縛が無い**割当は横取りされず、コントロール既定へ素通しして終わっていた
    /// （`is_reserved` にも該当しないので起動時の警告も出ない）。
    ///
    /// 併せて**単押しを巻き添えにしない**ことも見る
    /// （`binding_a_shift_only_chord_reaches_dispatch_without_swallowing_the_plain_key` と対に
    /// なるテスト）。レーンを分けず
    /// `Ctrl` 束縛を `intercept_in_view_of` へ混ぜて直すと、ここが落ちる。
    #[test]
    fn binding_a_ctrl_only_chord_reaches_dispatch_without_swallowing_the_plain_key() {
        use super::super::{intercept_ctrl_in_view_of, intercept_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        // 既定では `F7` はどちらのレーンにも載らない空きキー。`F6` は #1404 で
        // `focus-other-pane` の既定キーになったので、未束縛の代表は `F7` に移した。
        assert!(!intercept_in_view_of(
            super::super::BINDINGS,
            VK_F7.0,
            Scope::List
        ));
        assert!(!intercept_ctrl_in_view_of(
            super::super::BINDINGS,
            VK_F7.0,
            Scope::List
        ));

        let table = build_effective(&config_with(&[("Ctrl+F7", "toggle-hidden")]));
        // Ctrl 押下時は横取りされ、転送先の dispatch がコマンドを引ける。
        assert!(intercept_ctrl_in_view_of(&table, VK_F7.0, Scope::List));
        assert_eq!(
            command_for_in(&table, Chord::ctrl(VK_F7.0), Scope::List),
            Some(menu::IDM_VIEW_SHOW_HIDDEN)
        );
        // 単押しの `F7` は未束縛のままで、横取りもされない（コントロール既定へ素通しする）。
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F7.0), Scope::List),
            None
        );
        assert!(!intercept_in_view_of(&table, VK_F7.0, Scope::List));
    }

    /// `F11` を拾い直せること（#1531 の移行手段）。プレビューを `F3` へ一本化した際に `F11` は
    /// 予約からも既定束縛からも外れたので、従来の手癖で使いたい利用者は 1 行書けば戻せる。
    /// 予約のままだとこの上書きは `is_reserved` に弾かれて表へ入らない。
    #[test]
    fn f11_can_be_rebound_to_preview() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        let table = build_effective(&config_with(&[("F11", "preview")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F11.0), Scope::List),
            Some(menu::IDM_VIEW_PREVIEW)
        );
    }

    #[test]
    fn override_replaces_existing_chord_meaning() {
        // K を new_file へ差し替える。K→new_folder は消え、K→new_file になる。
        let table = build_effective(&config_with(&[("K", "new_file")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_FILE_NEW)
        );
    }

    #[test]
    fn empty_value_unbinds_chord() {
        let table = build_effective(&config_with(&[("D", "")]));
        // D の削除束縛が消える。ただし Delete キーの削除束縛は別 chord なので残る。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            None
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    /// 既定キーを持たないコマンドへ割り当てられる（#1530）。
    ///
    /// `toggle-hidden` は #1530 以前は `COMMAND_CATALOG` 非掲載で、この設定を書いても
    /// 「不明なコマンド名」として警告ログとともに捨てられていた。
    #[test]
    fn commands_without_a_default_key_can_be_bound() {
        let table = build_effective(&config_with(&[
            ("H", "toggle-hidden"),
            ("Shift+F5", "batch-rename"),
        ]));
        // scope は Any 宣言なので、リスト / ツリーのどちらにフォーカスがあっても効く。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&table, Chord::plain(b'H' as u16), scope),
                Some(menu::IDM_VIEW_SHOW_HIDDEN),
                "{scope:?} で H が隠しファイル表示に解決しない"
            );
        }
        // Shift 専用の割当は完全一致で確定する（素の F5＝更新へ落ちない）。`Shift`+英字は
        // インクリメンタルサーチの予約（#2585）なので `Shift+F5` で見る。
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F5;
        assert_eq!(
            command_for_in(&table, Chord::shift(VK_F5.0), Scope::List),
            Some(menu::IDM_BATCH_RENAME)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F5.0), Scope::List),
            Some(menu::IDM_VIEW_REFRESH),
            "既定の F5（更新）は無傷"
        );
    }

    #[test]
    fn unknown_command_keeps_default() {
        // 不明なコマンド名 → その chord は既定のまま。
        let table = build_effective(&config_with(&[("K", "does_not_exist")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn unparseable_chord_is_ignored() {
        // パース不能な chord → 無視。他の既定は無傷。
        let table = build_effective(&config_with(&[("Alt+Nope", "delete")]));
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_C), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    #[test]
    fn reserved_chord_is_rejected() {
        // 予約キー（S）への割当は無視され、S は束縛されない。
        let table = build_effective(&config_with(&[("S", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_S), Scope::List),
            None
        );
    }

    /// 素通し集合のキー（矢印 / `PageUp` / `PageDown` / `F10`）への割当が実効表へ入り、
    /// **完全一致レーンで横取りされる**（#1575）。
    ///
    /// かつては単独 `PageUp` が予約で捨てられ、矢印と `F10` は表へは入るのにどのレーンにも
    /// 載らず届かなかった。ここでは「表に入る」だけでなく
    /// [`intercept_exact_in_view_of`] が引けることまで見る——表に入っても引かれなければ
    /// 何も起きないのは同じで、それが #1575 の症状そのものだった。
    #[test]
    fn pass_through_keys_can_be_bound_and_are_intercepted() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F10, VK_LEFT, VK_PRIOR};
        let table = build_effective(&config_with(&[
            ("Left", "go-up"),
            ("PageUp", "delete"),
            ("F10", "toggle-hidden"),
        ]));
        for (chord, command) in [
            (Chord::plain(VK_LEFT.0), menu::IDM_NAV_UP),
            (Chord::plain(VK_PRIOR.0), menu::IDM_EDIT_DELETE),
            (Chord::plain(VK_F10.0), menu::IDM_VIEW_SHOW_HIDDEN),
        ] {
            assert_eq!(
                command_for_in(&table, chord, Scope::List),
                Some(command),
                "{chord:?} が実効表へ入っていない"
            );
            assert!(
                intercept_exact_in_view_of(&table, chord, Scope::List),
                "{chord:?} が完全一致レーンで引けない（横取りされず素通しして終わる）"
            );
        }
        // Ctrl+PageUp（タブ操作の既定）は無傷。
        assert_eq!(
            command_for_in(&table, Chord::ctrl(VK_PRIOR.0), Scope::List),
            Some(menu::IDM_TAB_PREV)
        );
    }

    /// 素通し集合のキーは**押している修飾が完全一致するときだけ**奪われる（#1575）。
    ///
    /// 一般のコマンドキーは vkey 単位のレーンで横取りされるので、`Shift+↑` のような「割り当てて
    /// いない修飾段」まで巻き込む。同じ性質を矢印へ持ち込むと
    /// `Up` を割り当てた瞬間に `Shift+↑` の範囲選択が失われるため、このレーンだけは
    /// 完全一致にしてある。`intercept_exact_in_view_of` を `intercept_in_view_of` へ
    /// 差し替える変異はここで落ちる。
    #[test]
    fn binding_an_arrow_does_not_swallow_its_other_modifier_steps() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
        let table = build_effective(&config_with(&[("Up", "go-up")]));
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::plain(VK_UP.0),
            Scope::List
        ));
        // Shift+↑（範囲選択）/ Ctrl+↑ は横取りされない＝コントロール既定のまま。
        for chord in [Chord::shift(VK_UP.0), Chord::ctrl(VK_UP.0)] {
            assert!(
                !intercept_exact_in_view_of(&table, chord, Scope::List),
                "{chord:?} まで奪ってはいけない"
            );
        }
    }

    /// 素通し集合のキーは **`Alt` 段も完全一致**で決まる（#1575。PR#1602 のレビュー指摘）。
    ///
    /// `Alt` 併用は `WM_SYSKEYDOWN` 経路なので、かつては vkey 単位・scope 盲目の
    /// [`intercept_alt_in_view`] が拾っていた。そのままだと「書いた chord そのもの・フォーカス
    /// した側だけ」という約束が **`Alt` 段でだけ破れる**——`Alt+PageUp` だけを割り当てても
    /// [`command_for_in`] の修飾フォールバックで `Shift+Alt+PageUp` が同じコマンドになり、
    /// List 専用の割当がツリー側の同じキーまで飲み込む。
    ///
    /// 既定の履歴移動（`Alt+←` / `Alt+→`）は `Scope::Any` なので完全一致で引ける＝無傷。
    #[test]
    fn binding_an_alt_pass_through_chord_stays_exact() {
        use super::super::{intercept_alt_in_view_of, intercept_exact_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_PRIOR};
        let table = build_effective(&config_with(&[("Alt+PageUp", "mark-invert")]));
        let alt_pgup = Chord {
            key: VK_PRIOR.0,
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert!(intercept_exact_in_view_of(&table, alt_pgup, Scope::List));
        // Shift を足した段は未束縛。完全一致レーンは引かない（vkey 単位の Alt レーンは引く）。
        let shift_alt_pgup = Chord {
            shift: true,
            ..alt_pgup
        };
        assert!(
            !intercept_exact_in_view_of(&table, shift_alt_pgup, Scope::List),
            "Shift+Alt+PageUp まで奪ってはいけない"
        );
        assert!(
            intercept_alt_in_view_of(&table, VK_PRIOR.0, Scope::List),
            "vkey 単位の Alt レーンなら引けてしまう（＝こちらへ渡してはいけない）"
        );
        // List 専用コマンドなのでツリー側は素通し。
        assert!(
            !intercept_exact_in_view_of(&table, alt_pgup, Scope::Tree),
            "ツリー側の Alt+PageUp は奪ってはいけない"
        );
        // 既定の履歴移動（Scope::Any）は完全一致で引ける＝無傷。
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::alt(VK_LEFT.0),
            Scope::Tree
        ));
    }

    /// 素通し集合のキーの横取りは **scope も完全一致**で決まる（#1575）。
    ///
    /// `Left` を一覧専用コマンドへ割り当てても、ツリーの `←`（折りたたみ）は生き残る。他の
    /// レーンは scope を見ない（`intercept_in_view` は vkey だけ）ので、この性質はこのレーン
    /// 固有。矢印は失ったときの痛みが桁違いに大きいため、ここだけ厳しくしてある。
    #[test]
    fn binding_an_arrow_in_one_scope_leaves_the_other_scope_alone() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_LEFT;
        // `mark-invert` は List 専用スコープのコマンド。
        let table = build_effective(&config_with(&[("Left", "mark-invert")]));
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::plain(VK_LEFT.0),
            Scope::List
        ));
        assert!(
            !intercept_exact_in_view_of(&table, Chord::plain(VK_LEFT.0), Scope::Tree),
            "ツリーの ← は奪ってはいけない"
        );
    }

    /// `Shift+Q` の割当は、既定ではインクリメンタルサーチの起動修飾の予約帯に入るので無視され、
    /// 起動修飾を変えれば実効表へ入る（#2585）。
    ///
    /// かつては「GlobalKeyHandler がテーブルを経由せず握る」固定の予約（`is_reserved_with` の
    /// カテゴリ B）を見るテストだった。#2585 でその直書きを撤去したので、予約の根拠は起動修飾だけに
    /// なった——起動修飾を外した設定で入ることを見ないと、固定の予約が復活しても気付けない。
    #[test]
    fn shift_q_follows_the_isearch_reservation_only() {
        let table = build_effective(&config_with(&[("Shift+Q", "copy")]));
        // 実効表そのものに Shift+Q の行が入らないことを見る（`command_for_in` は未束縛の修飾
        // 付き chord を単独キーへフォールバックさせるので、引き当て結果では判定できない）。
        assert!(!table.iter().any(|b| b.chord == Chord::shift(KEY_Q)));
        // 単独 Q（登録フォルダートグル）の既定は不変。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_Q), Scope::List),
            Some(menu::IDM_TOGGLE_REGISTERED_FOLDER)
        );

        let table = build_effective(&config_with_isearch_forward("Alt", &[("Shift+Q", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_Q), Scope::List),
            Some(menu::IDM_EDIT_COPY),
            "起動修飾を Alt にすれば Shift+Q は割り当てられる"
        );
    }

    #[test]
    fn scope_specific_command_lands_in_its_scope() {
        // tree_info を O へ割当 → ツリーで有効、リストでは無効。
        let table = build_effective(&config_with(&[("O", "tree_info")]));
        let o = b'O' as u16;
        assert_eq!(
            command_for_in(&table, Chord::plain(o), Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(command_for_in(&table, Chord::plain(o), Scope::List), None);
    }

    #[test]
    fn same_command_on_multiple_chords() {
        // delete を D（既定）に加えて B へも割当。両方効く。
        let table = build_effective(&config_with(&[("B", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_B), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    // ===== ユーザー定義コマンドの名指し（#1344）=====

    /// エイリアスで名指しした登録が、名指し帯の id として束縛される。
    #[test]
    fn a_user_command_alias_binds_to_the_alias_band() {
        let config = config_with_user_commands(&[("B", "winmerge")], &[("差分", "winmerge")]);
        let effective = super::build_effective(&config);

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            Some(menu::USER_ALIAS_CMD_FIRST)
        );
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    /// **並べ替えても同じ登録を指す**（#1344 の要）。
    ///
    /// 束縛値が `USER_CMD_FIRST + index`（ランチャーの並び順）だと、設定ダイアログで登録を
    /// 入れ替えた瞬間に同じキーが別のコマンドを起動する。実効表は起動時に 1 度作って据え置く
    /// ため、ここで並び順を焼き込むと直せない。slot が指すのはエイリアス文字列なので、
    /// 並びが変わっても id は変わらない。
    #[test]
    fn reordering_the_registrations_does_not_change_the_binding() {
        let before = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            &[("差分", "winmerge"), ("端末", "term")],
        ));
        let after = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            // 並べ替え: winmerge が index 0 → 1 へ動く。
            &[("端末", "term"), ("差分", "winmerge")],
        ));

        assert_eq!(before.user_aliases, after.user_aliases);
        assert_eq!(
            command_for_in(&before.table, Chord::plain(KEY_B), Scope::List),
            command_for_in(&after.table, Chord::plain(KEY_B), Scope::List),
        );
    }

    /// 内蔵コマンド名が先に引かれ、ユーザー定義は内蔵に割り込めない。
    ///
    /// `user_entries::resolve` が内蔵と衝突するエイリアスを落とすので `find_by_alias` も
    /// 引かないが、順序自体もここで固定しておく（片方だけ緩めると食い違う）。
    #[test]
    fn builtin_names_win_over_user_aliases() {
        let config = config_with_user_commands(&[("B", "copy")], &[("横取り", "copy")]);
        let effective = super::build_effective(&config);

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
        assert!(effective.user_aliases.is_empty());
    }

    /// 同じエイリアスを複数の chord へ割り当てても slot は 1 つ。
    ///
    /// slot を別々にすると、同じ登録を指す id が 2 つできて `command_for` の戻り値どうしを
    /// 比較できなくなる（「このキーとあのキーは同じコマンドか」が判定できない）。
    #[test]
    fn one_alias_takes_one_slot_however_many_chords_point_at_it() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge"), ("Shift+B", "winmerge")],
            &[("差分", "winmerge")],
        ));

        assert_eq!(effective.user_aliases.len(), 1);
        let id = Some(menu::USER_ALIAS_CMD_FIRST);
        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            id
        );
        assert_eq!(
            command_for_in(&effective.table, Chord::shift(KEY_B), Scope::List),
            id
        );
    }

    /// 採用されないエイリアス（語形不正）は名指しにも使えず、その chord は既定のまま。
    #[test]
    fn an_unusable_alias_keeps_the_default_binding() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("K", "My Tool")],
            &[("登録", "My Tool")],
        ));

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert!(effective.user_aliases.is_empty());
    }

    /// 名指しはツリーでもリストでも効く（`Scope::Any`）。
    #[test]
    fn a_user_command_binding_works_in_every_focus() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            &[("差分", "winmerge")],
        ));

        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&effective.table, Chord::plain(KEY_B), scope),
                Some(menu::USER_ALIAS_CMD_FIRST),
                "{scope:?}"
            );
        }
    }

    #[test]
    fn overriding_a_chord_redefines_all_scopes() {
        // I は既定でリスト=info・ツリー=tree_info。I を copy へ差し替えると
        // 両 scope の I 束縛が消え、I→copy(Any) になる（既知の制限）。
        let table = build_effective(&config_with(&[("I", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    // --- 配列別の既定（#1529） ---

    fn config_with_layout(layout: Option<&str>, pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keyboard_layout: layout.map(str::to_string),
            keybindings: (!pairs.is_empty()).then(|| keybindings(pairs)),
            ..Default::default()
        }
    }

    fn as_tuples(table: &[Binding]) -> Vec<(Chord, Scope, usize)> {
        table
            .iter()
            .map(|b| (b.chord, b.scope, b.command))
            .collect()
    }

    /// JIS・未設定・未知の値は既定表そのもの（載せ替えなし）。JIS 以外の配列で既定を
    /// 黙って変えないことを固定する。
    #[test]
    fn jis_unset_and_unknown_layouts_keep_the_default_table() {
        for layout in [None, Some("jis"), Some("de")] {
            let table = build_effective(&config_with_layout(layout, &[]));
            assert_eq!(
                as_tuples(&table),
                as_tuples(super::super::BINDINGS),
                "{layout:?}"
            );
        }
    }

    /// US ではピン留めが `^`（`VK_OEM_7`＝US の `'`）から `=`（JIS の `^` と同じ物理位置）へ
    /// 移り、`VK_OEM_7` は空く。横取りも載せ替え後の表から導出される。
    #[test]
    fn us_layout_moves_pin_folder_to_equal() {
        use super::super::intercept_in_view_of;
        let table = build_effective(&config_with_layout(Some("us"), &[]));
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&table, Chord::plain(KEY_EQUAL), scope),
                Some(menu::IDM_PIN_FOLDER),
                "{scope:?}"
            );
            assert_eq!(
                command_for_in(&table, Chord::plain(KEY_CARET), scope),
                None,
                "{scope:?}"
            );
        }
        assert!(intercept_in_view_of(&table, KEY_EQUAL, Scope::List));
        assert!(!intercept_in_view_of(&table, KEY_CARET, Scope::List));
        // `Shift` 段も載せ替え先へ付いていく（keyboard.md の「US では `Shift+=` が埋まり
        // `Shift+^` が空く」の根拠）。
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_EQUAL), Scope::List),
            Some(menu::IDM_PIN_FOLDER)
        );
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_CARET), Scope::List),
            None
        );
        // 載せ替えはピン留めの 1 行だけ。他の束縛は既定表と同じ。
        let jis = as_tuples(super::super::BINDINGS);
        let us = as_tuples(&table);
        assert_eq!(jis.len(), us.len());
        let changed: Vec<_> = jis.iter().zip(&us).filter(|(a, b)| a != b).collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
    }

    /// 載せ替え先は、既定表でどの修飾でも使われておらず、予約キーでもないこと。
    /// 将来 `=` に既定を足すと、US で 2 つのコマンドが同じキーを取り合う前にここが落ちる。
    #[test]
    fn layout_move_targets_are_unused_in_the_default_table() {
        use super::super::{BINDINGS, intercept_in_view_of, layout_moves, parse};
        use crate::domain::config::KeyboardLayout;
        for layout in [KeyboardLayout::Jis, KeyboardLayout::Us] {
            for &(from, to) in layout_moves(layout) {
                assert!(
                    BINDINGS.iter().any(|b| b.chord == from),
                    "{layout:?}: 載せ替え元 {from:?} が既定表に無い"
                );
                assert!(
                    !BINDINGS.iter().any(|b| b.chord.key == to.key),
                    "{layout:?}: 載せ替え先 {to:?} の仮想キーが既定表で使われている"
                );
                assert!(
                    !intercept_in_view_of(BINDINGS, to.key, Scope::List),
                    "{layout:?}"
                );
                assert!(!parse::is_reserved(to), "{layout:?}: {to:?} は予約キー");
            }
        }
    }

    /// `[keybindings]` の明示指定は載せ替えの後に重なるので、利用者の指定が勝つ。
    #[test]
    fn user_keybindings_win_over_the_layout_move() {
        // `=` を無効化すれば US でもピン留めのキーは無くなる。
        let table = build_effective(&config_with_layout(Some("us"), &[("=", "")]));
        assert!(
            !table.iter().any(|b| b.command == menu::IDM_PIN_FOLDER),
            "{:?}",
            as_tuples(&table)
        );
        // `^`（VK_OEM_7）へ書き戻せば、そのキーでも引ける。
        let table = build_effective(&config_with_layout(Some("us"), &[("^", "pin-folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_CARET), Scope::List),
            Some(menu::IDM_PIN_FOLDER)
        );
        // `=` を別のコマンドへ割り当てれば、そちらが勝つ。
        let table = build_effective(&config_with_layout(Some("us"), &[("=", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_EQUAL), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    // ===== インクリメンタルサーチの起動修飾（#1380） =====

    fn config_with_isearch_forward(forward: &str, pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            incremental_search: Some(crate::domain::config::IncrementalSearchConfig {
                forward: Some(forward.to_string()),
                backward: None,
                match_mode: None,
            }),
            keybindings: (!pairs.is_empty()).then(|| keybindings(pairs)),
            ..Default::default()
        }
    }

    // ===== マウスジェスチャ（#1436）=====

    fn config_with_gestures(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: None,
                on_items: None,
                bindings: Some(string_map(pairs)),
            }),
            ..Default::default()
        }
    }

    /// 既定（#2585 から正方向 `Shift`）の実効表に `Shift`+英字の束縛は 1 つも無く、退避先の
    /// `Ctrl+K/M/D/B/O/U` がそのまま載る。英字以外の `Shift+F4` / `Shift+Delete` や単独の英字は
    /// 巻き添えにしない。
    #[test]
    fn default_isearch_keeps_ctrl_letter_defaults_and_no_shift_letters() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F4};

        let table = build_effective(&AppConfig::default());
        for key in KEY_A..=KEY_Z {
            assert!(
                !table.iter().any(|b| b.chord == Chord::shift(key)),
                "Shift+{} が既定の実効表に残っている（インクリメンタルサーチの予約帯）",
                char::from(key as u8)
            );
        }
        for (&(moved, _), command) in super::super::LEGACY_SHIFT_FALLBACKS.iter().zip([
            menu::IDM_TRANSFER_REGISTERED_COPY,
            menu::IDM_TRANSFER_REGISTERED_MOVE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
            menu::IDM_PANE_SYNC_FROM_OTHER,
            menu::IDM_TOOLS_USER_COMMANDS,
        ]) {
            assert_eq!(
                command_for_in(&table, moved, Scope::List),
                Some(command),
                "{moved:?} が退避先として効いていない"
            );
        }
        assert!(table.iter().any(|b| b.chord == Chord::shift(VK_F4.0)));
        assert!(table.iter().any(|b| b.chord == Chord::shift(VK_DELETE.0)));
        for key in [KEY_C, KEY_D, KEY_L, KEY_M, KEY_O, KEY_X] {
            assert!(
                table.iter().any(|b| b.chord == Chord::plain(key)),
                "単独 {} が巻き添えで消えている",
                char::from(key as u8)
            );
        }
    }

    /// `forward = "Ctrl"` を明示した利用者（#2585 の config 移行）: 退避先の `Ctrl`+英字は予約に
    /// 当たって外れ、代わりに退避前の `Shift+C/M/D/L/O/X` が同じコマンドで戻る。
    ///
    /// 落ちるのは、戻し忘れ（この利用者だけ 6 コマンドがキーを失う）・戻し先の取り違え・利用者の
    /// `[keybindings]` より戻しが勝つ（戻しは既定の一部で、利用者の行が後から重なるべき）とき。
    #[test]
    fn explicit_ctrl_forward_restores_legacy_shift_defaults() {
        let table = build_effective(&config_with_isearch_forward("Ctrl", &[]));
        for &(moved, legacy) in super::super::LEGACY_SHIFT_FALLBACKS {
            assert!(
                !table.iter().any(|b| b.chord == moved),
                "{moved:?} は Ctrl 起動修飾の予約帯なので外れているべき"
            );
            let expected = command_for_in(super::super::BINDINGS, moved, Scope::List);
            assert!(expected.is_some(), "前提: {moved:?} は既定表にある");
            assert_eq!(
                command_for_in(&table, legacy, Scope::List),
                expected,
                "{legacy:?} に退避前のコマンドが戻っていない"
            );
        }
        // List 専用の転送は scope ごと戻る（ツリーでは C のコピーへ落ちる、#2585 より前と同じ）。
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_C), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );

        // 利用者の行は戻した既定より後に重なる。
        let table = build_effective(&config_with_isearch_forward(
            "Ctrl",
            &[("Shift+C", "new_file")],
        ));
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_C), Scope::List),
            Some(menu::IDM_FILE_NEW)
        );
    }

    /// `forward = "Ctrl"` を明示した利用者には、#2587 で配った `Ctrl`+英字 10 個も予約に当たって
    /// 外れ、どこへも戻らない（退避ではなく新設なので戻し先が無い）。`Ctrl+Z` / `Ctrl+Y` も外れるので、
    /// この利用者の取り消し / やり直しはメニューとパレットからになる（`Z` / `Y` は #2586 で外した）。
    ///
    /// 落ちるのは、10 個のどれかを [`super::super::LEGACY_SHIFT_FALLBACKS`] へ載せて `Shift` 段へ
    /// 戻してしまう（`Shift`+英字は予約でないこの設定では効いてしまう）か、予約の除去が漏れたとき。
    #[test]
    fn explicit_ctrl_forward_drops_a4_defaults_without_fallback() {
        const A4: [u16; 10] = [
            KEY_A, KEY_C, KEY_F, KEY_L, KEY_T, KEY_V, KEY_W, KEY_X, KEY_Y, KEY_Z,
        ];
        let defaults = build_effective(&AppConfig::default());
        let table = build_effective(&config_with_isearch_forward("Ctrl", &[]));
        for key in A4 {
            let name = char::from(key as u8);
            let Some(command) = defaults
                .iter()
                .find(|b| b.chord == Chord::ctrl(key))
                .map(|b| b.command)
            else {
                panic!("前提: Ctrl+{name} は既定の実効表にある");
            };
            assert!(
                !table.iter().any(|b| b.chord == Chord::ctrl(key)),
                "Ctrl+{name} は Ctrl 起動修飾の予約帯なので外れているべき"
            );
            // そのコマンドが持つ chord は、既定表にもともとあった Ctrl+英字以外のもの
            // （`Ctrl+T` の `new-tab` なら `Ctrl+Insert`）だけ。どこかへ戻っていれば増えている。
            let kept = |t: &[Binding]| -> Vec<Chord> {
                t.iter()
                    .filter(|b| b.command == command)
                    .map(|b| b.chord)
                    .filter(|c| !(c.ctrl && !c.shift && !c.alt && A4.contains(&c.key)))
                    .collect()
            };
            assert_eq!(
                kept(&table),
                kept(&defaults),
                "Ctrl+{name} のコマンドが別の chord へ戻っている"
            );
        }
        for command in [menu::IDM_EDIT_UNDO, menu::IDM_EDIT_REDO] {
            assert!(
                !table.iter().any(|b| b.command == command),
                "forward = \"Ctrl\" では取り消し / やり直しのキーは無い"
            );
        }
    }

    /// 起動修飾を `Alt` にした利用者には `Ctrl` も `Shift` も予約でないので、退避先の `Ctrl`+英字が
    /// そのまま効き、旧 `Shift` 段は戻さない（1 コマンドに 2 キーを占めさせない）。
    #[test]
    fn alt_isearch_keeps_ctrl_defaults_without_legacy_shift() {
        let table = build_effective(&config_with_isearch_forward("Alt", &[]));
        for &(moved, legacy) in super::super::LEGACY_SHIFT_FALLBACKS {
            assert!(table.iter().any(|b| b.chord == moved), "{moved:?} が消えた");
            assert!(
                !table.iter().any(|b| b.chord == legacy),
                "{legacy:?} を戻している"
            );
        }
    }

    fn gesture_id(effective: &super::Effective, notation: &str) -> Option<usize> {
        let gesture = crate::domain::mouse_gesture::Gesture::parse(notation).unwrap();
        effective
            .gestures
            .iter()
            .find(|(g, _)| *g == gesture)
            .map(|(_, id)| *id)
    }

    #[test]
    fn gestures_default_resolves_three() {
        let effective = super::build_effective(&AppConfig::default());
        assert_eq!(effective.gestures.len(), 3);
        assert_eq!(
            gesture_id(&effective, "L"),
            crate::presentation::command_registry::by_name("go-back").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "R"),
            crate::presentation::command_registry::by_name("go-forward").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "U"),
            crate::presentation::command_registry::by_name("go-up").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_override_and_add() {
        let effective = super::build_effective(&config_with_gestures(&[
            ("L", "refresh"),
            ("UD", "refresh"),
        ]));
        assert_eq!(effective.gestures.len(), 4);
        assert_eq!(gesture_id(&effective, "L"), Some(menu::IDM_VIEW_REFRESH));
        assert_eq!(gesture_id(&effective, "UD"), Some(menu::IDM_VIEW_REFRESH));
        // 既定の R / U は無傷。
        assert_eq!(
            gesture_id(&effective, "R"),
            crate::presentation::command_registry::by_name("go-forward").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "U"),
            crate::presentation::command_registry::by_name("go-up").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_empty_value_removes_default() {
        let effective = super::build_effective(&config_with_gestures(&[("U", "")]));
        assert_eq!(effective.gestures.len(), 2);
        assert_eq!(gesture_id(&effective, "U"), None);
    }

    #[test]
    fn gestures_disabled_yields_empty() {
        let config = AppConfig {
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: Some(false),
                on_items: None,
                bindings: None,
            }),
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert!(effective.gestures.is_empty());
    }

    #[test]
    fn gestures_invalid_entry_skipped_others_kept() {
        let effective = super::build_effective(&config_with_gestures(&[
            ("LX", "go-back"),
            ("D", "refresh"),
        ]));
        // 既定 3 件はそのまま残り、"D" が追加される。"LX" はパース不能なので無視。
        assert_eq!(effective.gestures.len(), 4);
        assert_eq!(gesture_id(&effective, "D"), Some(menu::IDM_VIEW_REFRESH));
        assert_eq!(
            gesture_id(&effective, "L"),
            crate::presentation::command_registry::by_name("go-back").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_share_user_alias_slot_with_keybindings() {
        let config = AppConfig {
            keybindings: Some(keybindings(&[("B", "winmerge")])),
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: None,
                on_items: None,
                bindings: Some(string_map(&[("D", "winmerge")])),
            }),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("差分".to_string()),
                alias: Some("winmerge".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
        let keybinding_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List);
        assert_eq!(keybinding_id, Some(menu::USER_ALIAS_CMD_FIRST));
        assert_eq!(gesture_id(&effective, "D"), keybinding_id);
    }

    #[test]
    fn gestures_resolved_without_keybindings_section() {
        // `[keybindings]` が無くても（early return しない）既定ジェスチャは解決される。
        let config = AppConfig {
            keybindings: None,
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert_eq!(effective.gestures.len(), 3);
    }

    // ===== ダブルクリックの修飾キー別コマンド割当（#1737）=====

    fn config_with_double_clicks(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            navigation: Some(crate::domain::config::NavigationConfig {
                blank_double_click_go_up: None,
                double_click: Some(string_map(pairs)),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn double_click_resolves_names_and_aliases() {
        let config = AppConfig {
            navigation: Some(crate::domain::config::NavigationConfig {
                blank_double_click_go_up: None,
                double_click: Some(string_map(&[
                    ("Ctrl", "open-in-new-tab"),
                    ("Alt+Shift", "properties"),
                    ("shift+alt", "winmerge"),
                ])),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            keybindings: Some(keybindings(&[("B", "winmerge")])),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("差分".to_string()),
                alias: Some("winmerge".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let effective = super::build_effective(&config);

        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let alt_shift = Modifiers {
            ctrl: false,
            shift: true,
            alt: true,
        };

        assert_eq!(
            effective
                .double_clicks
                .iter()
                .find(|(m, _)| *m == ctrl)
                .map(|(_, id)| *id),
            crate::presentation::command_registry::by_name("open-in-new-tab").map(|c| c.id)
        );

        // "Alt+Shift" と "shift+alt"（表記違い）は同じ修飾なので 1 件に畳まれ、表記の辞書順で
        // 後ろの "shift+alt"（小文字は大文字より後）が残る。
        let alt_shift_id = effective
            .double_clicks
            .iter()
            .find(|(m, _)| *m == alt_shift)
            .map(|(_, id)| *id);
        assert_eq!(alt_shift_id, Some(menu::USER_ALIAS_CMD_FIRST));
        // ユーザーコマンドのエイリアスは `[keybindings]` と同じ slot を共有する。
        let keybinding_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List);
        assert_eq!(keybinding_id, Some(menu::USER_ALIAS_CMD_FIRST));
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    #[test]
    fn double_click_skips_unknown_invalid_and_tree_only() {
        // ツリー専用コマンドを command_registry から動的に探す。
        let tree_only_name = crate::presentation::command_registry::COMMANDS
            .iter()
            .find(|c| c.scope == Scope::Tree)
            .map(|c| c.name)
            .expect("Scope::Tree のコマンドが1つも無い");

        let effective = super::build_effective(&config_with_double_clicks(&[
            ("Ctrl", "no-such-command"),
            ("Win", "properties"),
            ("none", "properties"),
            ("Alt", tree_only_name),
        ]));

        assert!(
            effective.double_clicks.is_empty(),
            "{:?}",
            effective.double_clicks
        );
    }

    #[test]
    fn double_click_empty_by_default() {
        let effective = super::build_effective(&AppConfig::default());
        assert!(effective.double_clicks.is_empty());
    }

    // ===== 文脈別セクション（#1351）=====

    /// 平らな節 + `list` / `tree` 節から AppConfig を作る補助。
    fn config_with_sections(
        flat: &[(&str, &str)],
        list: &[(&str, &str)],
        tree: &[(&str, &str)],
    ) -> AppConfig {
        let mut map = keybindings(flat);
        if !list.is_empty() {
            map.insert(
                "list".to_string(),
                KeybindingEntry::Section(string_map(list)),
            );
        }
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(string_map(tree)),
            );
        }
        AppConfig {
            keybindings: Some(map),
            ..Default::default()
        }
    }

    fn id_of(name: &str) -> usize {
        super::super::command_for_name(name)
            .unwrap_or_else(|| panic!("{name} は実在するコマンド名のはず"))
            .id
    }

    /// `[keybindings.list]` は List の束縛だけを置き換え、Tree の既定（ツリー版プロパティ）を
    /// 残す。節を「全 scope 再定義」の平らな節と同じ扱いに戻すと、Tree の `I` が消えて落ちる。
    #[test]
    fn list_section_rebinds_only_the_list_scope() {
        let table = build_effective(&config_with_sections(&[], &[("I", "copy")], &[]));
        let i = Chord::plain(KEY_I);
        assert_eq!(command_for_in(&table, i, Scope::List), Some(id_of("copy")));
        assert_eq!(
            command_for_in(&table, i, Scope::Tree),
            Some(menu::IDM_TREE_INFO),
            "Tree の既定は残る"
        );
        let added = table
            .iter()
            .find(|b| b.chord == i && b.scope == Scope::List)
            .expect("List の I");
        assert!(added.strict_scope, "節の束縛は strict");
    }

    /// `Any` の束縛を片方の節で上書きすると、反対側へ付け替えて strict で残る。
    #[test]
    fn section_splits_an_any_binding_into_the_other_scope() {
        let table = build_effective(&config_with_sections(&[], &[], &[("K", "rename")]));
        let k = Chord::plain(KEY_K);
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(id_of("rename"))
        );
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(menu::IDM_DIR_NEW),
            "List 側に既定の new_folder が残る"
        );
        let rest = table
            .iter()
            .find(|b| b.chord == k && b.scope == Scope::List)
            .expect("付け替えた List の K");
        assert!(rest.strict_scope);
        assert!(
            !table.iter().any(|b| b.chord == k && b.scope == Scope::Any),
            "Any の K は残らない"
        );
    }

    /// 節の空値はその scope だけを無効化する（`Any` は片割れが strict で残る）。
    #[test]
    fn empty_value_in_section_unbinds_only_that_scope() {
        let table = build_effective(&config_with_sections(&[], &[("K", "  ")], &[]));
        let k = Chord::plain(KEY_K);
        assert_eq!(command_for_in(&table, k, Scope::List), None);
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(menu::IDM_DIR_NEW)
        );
        let rest = table
            .iter()
            .find(|b| b.chord == k)
            .expect("Tree 側の K が残る");
        assert_eq!(rest.scope, Scope::Tree);
        assert!(rest.strict_scope);

        // スコープ専用の既定（List の I）を list 節で空にすると、Tree の I だけが残る。
        let table = build_effective(&config_with_sections(&[], &[("I", "")], &[]));
        let i = Chord::plain(KEY_I);
        assert_eq!(command_for_in(&table, i, Scope::List), None);
        assert_eq!(
            command_for_in(&table, i, Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
    }

    /// 反対側専用のコマンドは節へ割り当てられず、エントリごと無視される（既定のまま）。
    #[test]
    fn tree_only_command_in_list_section_is_ignored() {
        let table = build_effective(&config_with_sections(
            &[],
            &[("I", "folder-information")],
            &[("A", "information")],
        ));
        let i = Chord::plain(KEY_I);
        assert_eq!(
            command_for_in(&table, i, Scope::List),
            Some(menu::IDM_FILE_INFO),
            "list 節の Tree 専用コマンドは無視"
        );
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert!(table.iter().all(|b| !b.strict_scope));
    }

    /// `list` / `tree` 以外の節名は無視され、既定表は変わらない。
    #[test]
    fn unknown_section_name_is_ignored() {
        let mut map = keybindings(&[]);
        map.insert(
            "grid".to_string(),
            KeybindingEntry::Section(string_map(&[("K", "rename")])),
        );
        let table = build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        });
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert!(table.iter().all(|b| !b.strict_scope));
    }

    /// 平らな節と節が同じ chord を触ると節が勝つ（平らな節 → list → tree の順に重なる）。
    #[test]
    fn flat_then_section_order_section_wins() {
        let table = build_effective(&config_with_sections(
            &[("K", "copy")],
            &[("K", "rename")],
            &[],
        ));
        let k = Chord::plain(KEY_K);
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(id_of("rename"))
        );
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(id_of("copy")),
            "平らな copy（Any）は Tree 側へ付け替わって残る"
        );
    }

    /// 節を重ねた結果でも、同じ chord に scope 専用と `Any` が同居しない。`strict_scope` の
    /// 束縛は `Any` にならない。
    #[test]
    fn sections_keep_scoped_and_any_disjoint() {
        let table = build_effective(&config_with_sections(
            &[("N", "copy"), ("D", "")],
            &[("K", "rename"), ("I", "copy"), ("B", "")],
            &[("K", "copy"), ("X", "rename"), ("A", "")],
        ));
        for bs in table.iter().filter(|b| b.scope != Scope::Any) {
            let clash = table
                .iter()
                .any(|o| o.scope == Scope::Any && o.chord == bs.chord);
            assert!(!clash, "chord {:?} は scope 専用と Any が競合", bs.chord);
        }
        assert!(
            table
                .iter()
                .filter(|b| b.strict_scope)
                .all(|b| b.scope != Scope::Any)
        );
        // 同じ (chord, scope) が二重に載らない。
        for (i, a) in table.iter().enumerate() {
            assert!(
                !table[i + 1..]
                    .iter()
                    .any(|o| o.chord == a.chord && o.scope == a.scope),
                "chord {:?} / {:?} が重複",
                a.chord,
                a.scope
            );
        }
    }

    // ===== 二段ストローク（#1351）=====

    fn seq(table: &[Binding], first: Chord, second: Chord, scope: Scope) -> Option<usize> {
        super::super::sequence_command_in(table, first, second, scope)
    }

    /// 二段束縛が入り、同じ 1 打目の既定の単打（`X` = 実行）はプレフィックスに負けて消える。
    #[test]
    fn sequence_binds_and_prefix_evicts_the_single_binding() {
        let table = build_effective(&config_with(&[("X K", "new-folder")]));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(seq(&table, x, k, Scope::List), Some(menu::IDM_DIR_NEW));
        assert_eq!(command_for_in(&table, x, Scope::List), None);
        assert_eq!(command_for_in(&table, x, Scope::Tree), None);
        // 対照: 2 打目側の単打 K は無傷。
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// 単打と二段を同時に書いても、キー順（BTreeMap は "X" < "X K"）に依らず単打は消える。
    #[test]
    fn sequence_wins_regardless_of_key_order() {
        for (single, seq_key) in [("X", "X K"), ("X", "X A"), ("Shift+F5", "Shift+F5 A")] {
            let table = build_effective(&config_with(&[(single, "copy"), (seq_key, "new-folder")]));
            let chord = super::parse::parse_chord(single).unwrap();
            assert_eq!(
                command_for_in(&table, chord, Scope::List),
                if chord.shift {
                    // Shift+F5 は消え、修飾フォールバック先の既定 F5 も 1 打目ではないので残る。
                    Some(menu::IDM_VIEW_REFRESH)
                } else {
                    None
                },
                "{single} / {seq_key}"
            );
            assert!(table.iter().any(|b| b.then.is_some()));
        }
        // 順序を逆に指定（BTreeMap なので同じ結果になるはずだが、"A X" 側が前になる別 chord で確認）。
        let table = build_effective(&config_with(&[("D", "copy"), ("D A", "new-folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::Tree),
            None
        );
    }

    /// 1 打目が予約キーの二段束縛は表に入らない。
    #[test]
    fn reserved_prefix_is_rejected() {
        let table = build_effective(&config_with(&[
            ("Shift+A K", "new-folder"),
            ("Ctrl+Shift+A K", "new-folder"),
            ("Enter K", "new-folder"),
        ]));
        assert!(table.iter().all(|b| b.then.is_none()));
        // `Ctrl`+英字は既定では予約でない（#2585）ので、1 打目に使える。
        let table = build_effective(&config_with(&[("Ctrl+A K", "new-folder")]));
        assert!(table.iter().any(|b| b.then.is_some()));
    }

    /// 2 打目の `Esc` は取消に使うため入らない。
    #[test]
    fn escape_as_second_stroke_is_rejected() {
        let table = build_effective(&config_with(&[("X Esc", "new-folder")]));
        assert!(table.iter().all(|b| b.then.is_none()));
        // 弾いたので既定の単打 X は残る。
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_X), Scope::List),
            Some(menu::IDM_FILE_EXECUTE)
        );
    }

    /// 2 打目に予約キー（Enter など）は使える。
    #[test]
    fn reserved_second_stroke_is_allowed() {
        let table = build_effective(&config_with(&[("X Enter", "new-folder")]));
        assert_eq!(
            seq(
                &table,
                Chord::plain(KEY_X),
                Chord::plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN.0),
                Scope::List
            ),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// `[tree]` の二段は Tree の単打だけを消し、List の単打 X は strict で残る。
    #[test]
    fn scoped_sequence_leaves_other_scope_single_binding() {
        let table = build_effective(&config_with_sections(&[], &[], &[("X K", "refresh")]));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(command_for_in(&table, x, Scope::Tree), None);
        assert_eq!(
            command_for_in(&table, x, Scope::List),
            Some(menu::IDM_FILE_EXECUTE)
        );
        let rest = table
            .iter()
            .find(|b| b.chord == x && b.then.is_none())
            .expect("List の単打 X");
        assert_eq!(rest.scope, Scope::List);
        assert!(rest.strict_scope);
        assert_eq!(seq(&table, x, k, Scope::Tree), Some(id_of("refresh")));
        assert_eq!(seq(&table, x, k, Scope::List), None);
    }

    /// 同じ (prefix, then) は後勝ちで 1 件。単打 `X` の空値は二段 `X K` を消さない。
    #[test]
    fn sequence_override_is_per_prefix_and_then() {
        let table = build_effective(&config_with_sections(
            &[("X K", "new-folder")],
            &[("X K", "copy")],
            &[],
        ));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(seq(&table, x, k, Scope::List), Some(id_of("copy")));
        assert_eq!(seq(&table, x, k, Scope::Tree), Some(menu::IDM_DIR_NEW));
        assert_eq!(
            table.iter().filter(|b| b.then == Some(k)).count(),
            2,
            "List と Tree に 1 件ずつ"
        );

        let table = build_effective(&config_with(&[("X K", "new-folder"), ("X", "")]));
        assert_eq!(seq(&table, x, k, Scope::List), Some(menu::IDM_DIR_NEW));
        let table = build_effective(&config_with(&[("X K", "new-folder"), ("X K", "")]));
        assert!(table.iter().all(|b| b.then.is_none()));
    }

    // ===== コマンドバー（#2604）=====

    /// セクションが無ければ既定構成。
    #[test]
    fn command_bar_defaults_without_section() {
        assert_eq!(
            super::build_effective(&AppConfig::default()).command_bar,
            super::commands::default_layout()
        );
    }

    /// 名指し帯の slot は `[keybindings]` と共有され、同じ alias は 1 件だけ積まれる。
    #[test]
    fn command_bar_user_alias_shares_the_keybinding_slot() {
        let mut config = config_with_user_commands(&[("B", "winmerge")], &[("差分", "winmerge")]);
        config.command_bar = Some(crate::domain::config::CommandBarConfig {
            primary: Some(vec!["winmerge".to_string()]),
            overflow: None,
        });
        let effective = super::build_effective(&config);
        let key_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List)
            .expect("B は winmerge");
        assert_eq!(
            effective.command_bar.primary,
            vec![super::commands::CommandBarEntry::Command(key_id)]
        );
        assert_eq!(
            menu::user_alias_cmd_slot(key_id),
            Some(0),
            "slot は keybinding と同じ"
        );
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    /// 内蔵コマンド名（エイリアス含む）と区切り語が解決される。
    #[test]
    fn command_bar_resolves_builtin_names() {
        use super::commands::CommandBarEntry::{Command, Separator};
        let config = AppConfig {
            command_bar: Some(crate::domain::config::CommandBarConfig {
                primary: Some(vec![
                    "copy".to_string(),
                    "separator".to_string(),
                    "go-up".to_string(),
                ]),
                overflow: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            super::build_effective(&config).command_bar.primary,
            vec![
                Command(menu::IDM_EDIT_COPY),
                Separator,
                Command(menu::IDM_NAV_UP)
            ]
        );
    }
}
