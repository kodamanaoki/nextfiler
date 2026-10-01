//! ショートカット一覧（チートシート）の内容モデル（#906）。
//!
//! `F1`（[`IDM_HELP_SHORTCUTS`](crate::presentation::components::menu::IDM_HELP_SHORTCUTS)）で開くダイアログ
//! （[`shortcut_help_dialog`](crate::presentation::dialogs::shortcut_help_dialog)）へ渡す
//! 「カテゴリ → 行」の並びをここで組み立てる。Win32 に一切触れない純粋なデータ生成なので、
//! 内容そのものをユニットテストで固定できる。
//!
//! ## 出どころを分ける理由
//!
//! 行の出どころは 3 つある。
//!
//! 1. **束縛テーブル**（[`binding::effective`]）— chord → Command ID。キー表記はここから
//!    機械的に導くので、既定の割当を変えても `config.toml` の `[keybindings]`（#41）で
//!    再割当しても、一覧は何もせずに追随する。表示名は Command ID から
//!    [`command_registry`] を引く（#876 の単一レジストリ）。
//! 2. **[`SPECIAL_KEYS`]**（手書き）— 束縛テーブルに載らないキー。`/` `:` `S` のモード起動、
//!    `Enter` / `Esc` / `Tab` / `Backspace`、[`GlobalKeyHandler`](super::handlers::global) が
//!    固定で処理する `Shift+Q`、ツリー自身の既定である `↑` `↓` `←` `→`。**どこにも表として
//!    存在しない**ため、ここが唯一の掲載元になる。
//! 3. **インクリメンタルサーチの行**（[`isearch_entries`]）— 起動修飾が `[incremental_search]`
//!    （#1380）で変わるので、手書きせず実効値から組み立てる。
//!
//! 手書き側が古くなる危険はテスト `special_keys_never_shadow_the_binding_table` が塞ぐ。
//! 掲載した chord が「予約キーでもなく束縛テーブルからも引ける」状態になったら
//! （＝二重掲載になったら）落ちる。
//!
//! [`command_registry`]: crate::presentation::command_registry

use super::binding::{self, Category, Chord, IncrementalSearchKeys, Modifiers, Scope, parse};
use super::constants::{KEY_A, KEY_COLON, KEY_Q, KEY_S, KEY_SLASH, KEY_Z};
use crate::infrastructure::i18n::{tr, tr_args};
use crate::presentation::command_registry;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_OEM_4, VK_OEM_6, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};

/// 同じコマンドに複数のキーが割り当たっているときの区切り（`D / Delete`）。
pub(crate) const KEY_SEPARATOR: &str = " / ";

/// 一覧 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    /// キー表記。複数割当は [`KEY_SEPARATOR`] で連結する。
    pub keys: String,
    /// 動作の表示名（i18n 解決済み）。
    pub description: String,
    /// 「どこにフォーカスがあるとき効くか」の注記。フォーカス非依存なら `None`。
    pub note: Option<String>,
}

impl ShortcutEntry {
    /// 動作列に出す文字列。注記があれば括弧書きで添える。
    ///
    /// **括弧は組版ごと i18n へ出す。** ここで `（）` を直書きすると英語 UI でも全角括弧が出る
    /// （約物は言語ごとに違う）。合成そのものを Fluent のメッセージにして、日本語は `（）`、
    /// 英語は半角括弧 + 前スペースを各ロケールが決める。
    pub fn description_with_note(&self) -> String {
        match &self.note {
            Some(note) => tr_args(
                "shortcut-entry-note",
                &[
                    ("description", self.description.clone()),
                    ("note", note.clone()),
                ],
            ),
            None => self.description.clone(),
        }
    }
}

/// 見出し 1 つとその配下の行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutCategory {
    pub category: Category,
    /// 見出し（i18n 解決済み）。
    pub title: String,
    pub entries: Vec<ShortcutEntry>,
}

/// 束縛テーブルに載らないキー 1 件（[`SPECIAL_KEYS`] の要素）。
struct SpecialKey {
    category: Category,
    /// キー表記。束縛テーブルを経由しないキーなので、ここが正典になる。
    keys: &'static str,
    /// 動作の i18n キー。
    label_key: &'static str,
    /// フォーカス注記の i18n キー（`shortcut-scope-*`）。不要なら `None`。
    note_key: Option<&'static str>,
    /// この行が表す chord。表示には使わず、2 か所が読む:
    ///
    /// - `special_keys_never_shadow_the_binding_table` — 二重掲載の検出。
    /// - [`build_with`] — インクリメンタルサーチの起動修飾（#1380）に重なった行を出さない判定。
    guards: &'static [Chord],
}

const fn sk(
    category: Category,
    keys: &'static str,
    label_key: &'static str,
    note_key: Option<&'static str>,
    guards: &'static [Chord],
) -> SpecialKey {
    SpecialKey {
        category,
        keys,
        label_key,
        note_key,
        guards,
    }
}

/// [`SPECIAL_KEYS`] の `guards` を組み立てる補助（`Chord` のコンストラクタは
/// [`binding`](super::binding) 内の私有関数なので、ここでは構造体リテラルで作る）。
const fn g(key: u16, ctrl: bool, shift: bool) -> Chord {
    Chord {
        key,
        ctrl,
        shift,
        alt: false,
    }
}

/// ツリーにフォーカスがあるときだけの注記。
const NOTE_TREE: Option<&str> = Some("shortcut-scope-tree");
/// アドレスバー（Omnibar）で入力しているときだけの注記。
const NOTE_ADDRESS_BAR: Option<&str> = Some("shortcut-scope-address-bar");
/// 一覧をグループ表示している（#880）ときだけの注記。
const NOTE_LIST_GROUP: Option<&str> = Some("shortcut-scope-list-group");
/// プレビューペイン（本文）にフォーカスがあるときだけの注記（#1362）。
const NOTE_PREVIEW: Option<&str> = Some("shortcut-scope-preview");
/// プレビューの検索バーで入力しているときだけの注記（#1362）。
const NOTE_PREVIEW_FIND: Option<&str> = Some("shortcut-scope-preview-find");
/// プレビューが画像を映しているときだけの注記（#1488）。
const NOTE_PREVIEW_IMAGE: Option<&str> = Some("shortcut-scope-preview-image");

/// 束縛テーブルに載らないキーの正典（#906）。
///
/// 出典は `docs/dev/specs/operations/keyboard.md` と [`binding`](super::binding) 冒頭の
/// 「テーブルに載せないキー（特殊段）」。ここへ足すときは、その chord が
/// [`parse::is_reserved`] か未束縛のどちらかであること（＝束縛テーブル側と二重にならないこと）を
/// 確かめる。テストが機械的に見張る。
const SPECIAL_KEYS: &[SpecialKey] = &[
    // ---- ナビゲーション ----
    sk(
        Category::Navigation,
        "Enter",
        "shortcut-special-open",
        None,
        &[g(VK_RETURN.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "Backspace",
        "shortcut-special-parent",
        None,
        &[g(VK_BACK.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "Tab / Shift+Tab",
        "shortcut-special-cycle-focus",
        None,
        // `Tab` は修飾に依らず予約（`parse::is_reserved`）。`Shift+Tab` は逆回り（#1532）なので、
        // 一覧にも衝突検出にも両方を載せる。
        &[g(VK_TAB.0, false, false), g(VK_TAB.0, false, true)],
    ),
    sk(
        Category::Navigation,
        "↑ / ↓",
        "shortcut-special-tree-move",
        NOTE_TREE,
        &[g(VK_UP.0, false, false), g(VK_DOWN.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "→",
        "shortcut-special-tree-expand",
        NOTE_TREE,
        &[g(VK_RIGHT.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "←",
        "shortcut-special-tree-collapse",
        NOTE_TREE,
        &[g(VK_LEFT.0, false, false)],
    ),
    // ---- 表示 ----
    // グループ見出しの折りたたみ/展開（#1292）。ツリーの ←/→ と同じ chord だが、効くフォーカスが
    // 違う（あちらはツリー、こちらはグループ表示中の一覧）ので別の行として出す。
    sk(
        Category::View,
        "←",
        "shortcut-special-group-collapse",
        NOTE_LIST_GROUP,
        &[g(VK_LEFT.0, false, false)],
    ),
    sk(
        Category::View,
        "→",
        "shortcut-special-group-expand",
        NOTE_LIST_GROUP,
        &[g(VK_RIGHT.0, false, false)],
    ),
    // プレビュー本文内検索（#1362）。`/` と `Enter` は上の行と同じ chord だが、効くフォーカスが
    // 違う（あちらは一覧、こちらはプレビュー）ので別の行として出す——グループ表示の ←/→ と同じ扱い。
    sk(
        Category::View,
        "/",
        "shortcut-special-preview-find",
        NOTE_PREVIEW,
        &[g(KEY_SLASH, false, false)],
    ),
    sk(
        Category::View,
        "Enter / Shift+Enter",
        "shortcut-special-preview-find-step",
        NOTE_PREVIEW_FIND,
        &[g(VK_RETURN.0, false, false), g(VK_RETURN.0, false, true)],
    ),
    // 画像の回転（#1488）。`[` / `]` は `parse::key_to_vk` が chord として受けない記号なので、
    // `[keybindings]` へ書くことができない＝束縛テーブルと恒久に衝突しない。だからここへ
    // 載せても、利用者が割り当てられるキーは 1 つも減らない。
    sk(
        Category::View,
        "[ / ]",
        "shortcut-special-preview-rotate",
        NOTE_PREVIEW_IMAGE,
        &[g(VK_OEM_4.0, false, false), g(VK_OEM_6.0, false, false)],
    ),
    // ---- その他（入力モード・ヘルプ）----
    sk(
        Category::Misc,
        "/",
        "shortcut-special-filter",
        None,
        &[g(KEY_SLASH, false, false)],
    ),
    // 即時フィルターの照合語の保持（#1347）。入力中の Shift+Enter で今の照合語を保持へ移す
    // （入力を空にして押すと解除）。
    sk(
        Category::Misc,
        "Shift+Enter",
        "shortcut-special-filter-hold",
        NOTE_ADDRESS_BAR,
        &[g(VK_RETURN.0, false, true)],
    ),
    sk(
        Category::Misc,
        "S",
        "shortcut-special-search",
        None,
        &[g(KEY_S, false, false)],
    ),
    sk(
        Category::Misc,
        ":",
        "shortcut-special-palette",
        None,
        &[g(KEY_COLON, false, false)],
    ),
    // インクリメンタルサーチの 2 行はここに置かない。起動修飾が設定で変わる（#1380）ので、
    // 表記を [`isearch_entries`] が実効値から組み立て、この直後（`:` の行の後）へ差し込む。
    sk(
        Category::Misc,
        "Shift+Q",
        "shortcut-special-cloud-manage",
        None,
        &[g(KEY_Q, false, true)],
    ),
    sk(
        Category::Misc,
        "Escape",
        "shortcut-special-exit-confirm",
        None,
        &[g(VK_ESCAPE.0, false, false)],
    ),
    sk(
        Category::Misc,
        "Ctrl+Backspace",
        "shortcut-special-word-delete",
        NOTE_ADDRESS_BAR,
        &[g(VK_BACK.0, true, false)],
    ),
];

/// インクリメンタルサーチの行を差し込む位置（この i18n キーの行の直後）。
const ISEARCH_ROWS_AFTER: &str = "shortcut-special-palette";

/// 一覧の全内容を組み立てる。空になったカテゴリは落とす（設定で全解除された場合）。
pub fn build() -> Vec<ShortcutCategory> {
    build_with(binding::isearch_keys())
}

/// [`build`] の本体。インクリメンタルサーチの起動修飾を引数で受け取る（#1380。グローバルは
/// テストから差し替えられない）。
fn build_with(keys: IncrementalSearchKeys) -> Vec<ShortcutCategory> {
    Category::ALL
        .iter()
        .filter_map(|&category| {
            let mut entries: Vec<ShortcutEntry> = command_registry::COMMANDS
                .iter()
                .filter(|c| c.category == category)
                .flat_map(bound_entries)
                .collect();
            for s in SPECIAL_KEYS.iter().filter(|s| s.category == category) {
                // 起動修飾がこのキーに重なる設定（`Shift` を選んだときの `Shift+Q` など）では、
                // そのキーを押すとサーチが始まるので行を出さない。
                if s.guards
                    .iter()
                    .any(|&chord| keys.direction(chord).is_some())
                {
                    continue;
                }
                entries.push(ShortcutEntry {
                    keys: s.keys.to_string(),
                    description: tr(s.label_key),
                    note: s.note_key.map(tr),
                });
                if s.label_key == ISEARCH_ROWS_AFTER {
                    entries.extend(isearch_entries(keys));
                }
            }
            if category == Category::FileOps {
                entries.extend(user_command_entries());
            }
            (!entries.is_empty()).then_some(ShortcutCategory {
                category,
                title: tr(category.title_key()),
                entries,
            })
        })
        .collect()
}

/// インクリメンタルサーチの行（#1380）。起動修飾の実効値から `Alt+A 〜 Alt+Z` のように組み、
/// 割り当てなしの方向は行ごと出さない。
fn isearch_entries(keys: IncrementalSearchKeys) -> Vec<ShortcutEntry> {
    let range = |m: Modifiers| {
        let at = |key| {
            parse::display_chord(Chord {
                key,
                ctrl: m.ctrl,
                shift: m.shift,
                alt: m.alt,
            })
        };
        format!("{} 〜 {}", at(KEY_A), at(KEY_Z))
    };
    let mut entries: Vec<ShortcutEntry> = [
        (keys.forward, "shortcut-special-incremental-search"),
        (keys.backward, "shortcut-special-incremental-search-back"),
    ]
    .into_iter()
    .filter_map(|(m, label_key)| {
        m.map(|m| ShortcutEntry {
            keys: range(m),
            description: tr(label_key),
            note: None,
        })
    })
    .collect();
    // 検索中だけ効く操作（#2293）。束縛表の外（`keyboard/search.rs` のモーダル層）で固定なので
    // 表記も固定。どちらの方向も割り当てなしならサーチ自体が始まらないので出さない。
    if !entries.is_empty() {
        entries.extend(
            ISEARCH_OPS_ROWS
                .iter()
                .map(|&(keys, label_key)| ShortcutEntry {
                    keys: keys.to_string(),
                    description: tr(label_key),
                    note: Some(tr(NOTE_ISEARCH)),
                }),
        );
    }
    entries
}

/// インクリメンタルサーチ中だけ効く操作の行（#2293）。`(表記, i18n キー)`。
const ISEARCH_OPS_ROWS: &[(&str, &str)] = &[
    ("↑ / ↓", "shortcut-special-isearch-move"),
    ("Ctrl+Space", "shortcut-special-isearch-mark-all"),
    ("Tab", "shortcut-special-isearch-match-mode"),
    ("Shift+Space", "shortcut-special-isearch-marked-only"),
];

/// インクリメンタルサーチ中だけの注記（#2293）。
const NOTE_ISEARCH: &str = "shortcut-scope-isearch";

/// `[keybindings]` がユーザー定義コマンドを名指しした束縛の行（#1344）。
///
/// これを出さないと、`K` を `win-merge` へ割り当てた利用者の一覧から `K` の行が**丸ごと
/// 消える**（既定の「新しいフォルダー」は解除済み、名指し先は
/// [`command_registry`] に無い専用 id 帯）。実際には効くキーが「割り当て無し」に見えるので、
/// 一覧としては嘘になる。内蔵コマンドの側は [`bound_entries`] が拾うのでここでは扱わない。
///
/// 出す文言はエイリアスそのものにする。表示名（「差分を取る」）は設定を読まないと分からず、
/// 一覧の生成は Win32 にも I/O にも触れない純粋関数に保ちたいため。エイリアスはパレットの
/// 行にも併記される名前なので、それだけで登録は特定できる。
fn user_command_entries() -> Vec<ShortcutEntry> {
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    for b in binding::effective().iter() {
        let Some(alias) = binding::user_command_alias(b.command) else {
            continue;
        };
        // 同じエイリアスへ複数の chord を割り当てられる（slot は 1 つ）。1 行にまとめる。
        match rows.iter_mut().find(|(a, _)| *a == alias) {
            Some((_, keys)) => keys.push(parse::display_sequence(b.chord, b.then)),
            None => rows.push((alias, vec![parse::display_sequence(b.chord, b.then)])),
        }
    }
    rows.into_iter()
        .map(|(alias, keys)| ShortcutEntry {
            keys: keys.join(KEY_SEPARATOR),
            description: tr_args("shortcut-user-command", &[("alias", alias)]),
            note: None,
        })
        .collect()
}

/// 束縛テーブル由来の行。キーが 1 つも割り当たっていなければ空。
///
/// **既定キーを持たないコマンドはここで落ちる**——`copy-path` や `toggle-hidden` のように
/// メニュー / パレット専用のコマンドは、利用者が `[keybindings]` で割り当てた時点から
/// 一覧へ現れる（#1530）。`config.toml` で `""` を割り当てて無効化した場合も同じ。
///
/// コマンドを指す束縛は**すべて**出す。`[keybindings.list]` / `[keybindings.tree]`（#1351）では
/// `Any` のコマンドが片方の文脈専用の束縛を持ちうるので、コマンドの scope ではなく**束縛側の
/// scope** で行を分け、注記もそこから出す（束縛の scope が同じものは 1 行にまとめる）。
/// 二段ストローク（`X K`）は 2 打を空白で連結した表記で出る。
fn bound_entries(command: &command_registry::Command) -> Vec<ShortcutEntry> {
    bound_entries_in(&binding::effective(), command)
}

/// [`bound_entries`] の本体。引く束縛表を明示的に受け取る（テストがグローバルの実効表を
/// 触らずに、割り当て後の一覧を確かめられるようにするため）。
fn bound_entries_in(
    table: &[binding::Binding],
    command: &command_registry::Command,
) -> Vec<ShortcutEntry> {
    [Scope::Any, Scope::List, Scope::Tree]
        .into_iter()
        .filter_map(|scope| {
            let keys: Vec<String> = table
                .iter()
                .filter(|b| b.command == command.id && b.scope == scope)
                .map(|b| parse::display_sequence(b.chord, b.then))
                .collect();
            (!keys.is_empty()).then(|| ShortcutEntry {
                keys: keys.join(KEY_SEPARATOR),
                description: tr(command.name_key),
                note: scope_note(scope),
            })
        })
        .collect()
}

/// フォーカス文脈の注記。`Any` は「どこでも効く」ので付けない。
fn scope_note(scope: Scope) -> Option<String> {
    match scope {
        Scope::Any => None,
        Scope::List => Some(tr("shortcut-scope-list")),
        Scope::Tree => Some(tr("shortcut-scope-tree")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::binding::BINDINGS;
    use crate::presentation::keyboard::binding::merge;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F1};

    /// コマンド 1 つの行（単一 scope の束縛なら高々 1 行）。既定表の検査用。
    fn bound_entry(command: &command_registry::Command) -> Option<ShortcutEntry> {
        bound_entries(command).into_iter().next()
    }

    /// 実効表を config から作る（グローバルの実効表を触らない）。
    fn effective_table(flat: &[(&str, &str)], tree: &[(&str, &str)]) -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let mut map: std::collections::BTreeMap<String, KeybindingEntry> = flat
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(
                    tree.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
        }
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// 二段ストロークは 2 打を空白で連結した表記で出る。`bound_entries_in` が `then` を
    /// 落とすと `X` だけが出て、実際には効かない単打に見える。
    #[test]
    fn sequence_binding_is_listed_as_two_strokes() {
        let table = effective_table(&[("X K", "new-folder")], &[]);
        let cmd = binding::command_for_name("new-folder").expect("new-folder");
        let entries = bound_entries_in(&table, cmd);
        assert_eq!(entries.len(), 1);
        // 既定の単打 K も同じコマンド。二段と並んで同じ行に出る。
        assert_eq!(entries[0].keys, "K / X K");
    }

    /// `[keybindings.tree]` で `Any` のコマンドをツリー専用に割り当てると、束縛側の scope で
    /// 注記が付く（コマンド側の scope は `Any` なので注記が消える、という退行を防ぐ）。
    #[test]
    fn scoped_user_binding_appears_with_its_note() {
        let table = effective_table(&[], &[("F", "refresh")]);
        let cmd = binding::command_for_name("refresh").expect("refresh");
        let tree_row = bound_entries_in(&table, cmd)
            .into_iter()
            .find(|e| e.keys.split(KEY_SEPARATOR).any(|k| k == "F"))
            .expect("F の行が出る");
        assert_eq!(tree_row.note, scope_note(Scope::Tree));
        assert!(tree_row.note.is_some());
    }

    /// 一覧が参照する i18n キーの全列挙（翻訳漏れ検査用）。
    fn all_message_keys() -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = Category::ALL.iter().map(|c| c.title_key()).collect();
        keys.extend([
            "shortcut-entry-note",
            "shortcut-scope-list",
            "shortcut-scope-tree",
            "shortcut-scope-address-bar",
            // インクリメンタルサーチの行（#1380）は SPECIAL_KEYS に載らないので別に挙げる。
            "shortcut-special-incremental-search",
            "shortcut-special-incremental-search-back",
            NOTE_ISEARCH,
        ]);
        keys.extend(ISEARCH_OPS_ROWS.iter().map(|&(_, label)| label));
        for s in SPECIAL_KEYS {
            keys.push(s.label_key);
            if let Some(n) = s.note_key {
                keys.push(n);
            }
        }
        for c in command_registry::COMMANDS {
            keys.push(c.name_key);
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// 一覧に出しうる全コマンドが表示名の i18n キーを持つ（#906 / #1530）。
    ///
    /// 形式が崩れていると [`bound_entries`] が `tr()` に未定義キーを渡し、実機では
    /// `No localization for id: "…"` が行に出る。#906 着手時点ではレジストリ未登録が 15 件
    /// あった。**割当可能なコマンドがレジストリ全件になった（#1530）ので、走査先も
    /// カタログからレジストリへ広げる**——非掲載だった 49 件も割り当てられた瞬間に一覧へ出る。
    #[test]
    fn every_command_has_a_display_name() {
        for c in command_registry::COMMANDS {
            assert!(
                c.name_key.starts_with("cmd-") || c.name_key.starts_with("menu-"),
                "'{}' の name_key '{}' が表示名キーの形式でない",
                c.name,
                c.name_key
            );
        }
    }

    /// 既定の束縛はすべて一覧のどこかに出る（#906）。
    ///
    /// カテゴリ振り分けの取りこぼし（`Category::ALL` への載せ忘れなど）で、束縛はあるのに
    /// 一覧から消えるのを防ぐ。i18n 未初期化の単体テストでは説明文がキーそのものになるため、
    /// 突き合わせはキー表記だけで行う。
    #[test]
    fn every_default_binding_appears_in_the_sheet() {
        let sheet = build();
        let shown: Vec<&str> = sheet
            .iter()
            .flat_map(|c| c.entries.iter())
            .flat_map(|e| e.keys.split(KEY_SEPARATOR))
            .collect();
        for bnd in BINDINGS {
            let keys = parse::display_chord(bnd.chord);
            assert!(
                shown.contains(&keys.as_str()),
                "既定束縛 {keys} が一覧に出ていない"
            );
        }
    }

    /// 手書きの [`SPECIAL_KEYS`] が束縛テーブルと二重掲載にならない（#906）。
    ///
    /// 掲載してよいのは「予約キー（束縛テーブルへ到達しない）」か「未束縛」のどちらかだけ。
    /// 将来どれかを実束縛へ格上げしたとき（`F5` が #1044 でそうなったように）、ここが落ちて
    /// 手書き側の削除を促す。
    #[test]
    fn special_keys_never_shadow_the_binding_table() {
        for s in SPECIAL_KEYS {
            for &chord in s.guards {
                let reserved = parse::is_reserved(chord);
                let unbound = [Scope::List, Scope::Tree]
                    .iter()
                    .all(|&scope| binding::command_for(chord, scope).is_none());
                assert!(
                    reserved || unbound,
                    "特殊キー '{}' の {chord:?} は束縛テーブルからも引ける（二重掲載）",
                    s.keys
                );
            }
        }
    }

    /// インクリメンタルサーチの行は起動修飾の実効値に追随する（#1380）。
    ///
    /// 既定は従来どおりの表記、`Alt` / `Alt+Shift` ではその表記、割り当てなしの方向は行ごと
    /// 消える。`Shift` を起動修飾にすると、押すとサーチが始まる `Shift+Q` の行も消える。
    #[test]
    fn isearch_rows_follow_settings() {
        fn keys_of(sheet: &[ShortcutCategory], label: &str) -> Vec<String> {
            let description = tr(label);
            sheet
                .iter()
                .flat_map(|c| c.entries.iter())
                .filter(|e| e.description == description)
                .map(|e| e.keys.clone())
                .collect()
        }
        let m = |ctrl, shift, alt| Some(Modifiers { ctrl, shift, alt });
        const FWD: &str = "shortcut-special-incremental-search";
        const BACK: &str = "shortcut-special-incremental-search-back";
        const CLOUD: &str = "shortcut-special-cloud-manage";
        const MARK_ALL: &str = "shortcut-special-isearch-mark-all";
        const MATCH_MODE: &str = "shortcut-special-isearch-match-mode";
        const MARKED_ONLY: &str = "shortcut-special-isearch-marked-only";
        const MOVE: &str = "shortcut-special-isearch-move";

        let sheet = build_with(IncrementalSearchKeys::default());
        assert_eq!(keys_of(&sheet, FWD), ["Ctrl+A 〜 Ctrl+Z"]);
        assert_eq!(keys_of(&sheet, BACK), ["Ctrl+Shift+A 〜 Ctrl+Shift+Z"]);
        assert_eq!(keys_of(&sheet, CLOUD), ["Shift+Q"]);
        // 検索中だけの操作（#2293）。`keyboard/search.rs` の `search_ops_action` と同じ chord。
        assert_eq!(keys_of(&sheet, MARK_ALL), ["Ctrl+Space"]);
        assert_eq!(keys_of(&sheet, MATCH_MODE), ["Tab"]);
        assert_eq!(keys_of(&sheet, MARKED_ONLY), ["Shift+Space"]);
        assert_eq!(keys_of(&sheet, MOVE), ["↑ / ↓"]);

        let sheet = build_with(IncrementalSearchKeys {
            forward: m(false, false, true),
            backward: m(false, true, true),
        });
        assert_eq!(keys_of(&sheet, FWD), ["Alt+A 〜 Alt+Z"]);
        assert_eq!(keys_of(&sheet, BACK), ["Alt+Shift+A 〜 Alt+Shift+Z"]);

        let sheet = build_with(IncrementalSearchKeys {
            forward: None,
            backward: None,
        });
        assert!(keys_of(&sheet, FWD).is_empty());
        assert!(keys_of(&sheet, BACK).is_empty());
        assert!(
            keys_of(&sheet, MARK_ALL).is_empty(),
            "サーチが始まらない設定では検索中の操作の行も出さない（#2293）"
        );

        let sheet = build_with(IncrementalSearchKeys {
            forward: m(false, true, false),
            backward: None,
        });
        assert_eq!(keys_of(&sheet, FWD), ["Shift+A 〜 Shift+Z"]);
        assert!(keys_of(&sheet, BACK).is_empty());
        assert!(
            keys_of(&sheet, CLOUD).is_empty(),
            "Shift 起動修飾では Shift+Q の行を出さない"
        );
    }

    /// [`SPECIAL_KEYS`] のカテゴリはすべて [`Category::ALL`] に載っている（＝行が消えない）。
    #[test]
    fn special_key_categories_are_all_listed() {
        for s in SPECIAL_KEYS {
            assert!(
                Category::ALL.contains(&s.category),
                "特殊キー '{}' のカテゴリ {:?} が Category::ALL に無い",
                s.keys,
                s.category
            );
        }
    }

    /// 一覧が使う i18n キーが日本語・英語の両方に存在する（#906 の受け入れ条件「日英両対応」）。
    ///
    /// `include_str!` はこのソースからの相対パスでコンパイル時に解決される。片方だけ翻訳を
    /// 足した状態でマージされるのを防ぐ。
    #[test]
    fn every_message_key_is_translated_in_both_locales() {
        let ja = include_str!("../../../assets/i18n/ja/nextfiler.ftl");
        let en = include_str!("../../../assets/i18n/en/nextfiler.ftl");
        for key in all_message_keys() {
            for (lang, src) in [("ja", ja), ("en", en)] {
                assert!(
                    src.lines().any(|l| l
                        .strip_prefix(key)
                        .is_some_and(|rest| rest.starts_with(" ="))),
                    "i18n キー '{key}' が {lang} に無い"
                );
            }
        }
    }

    /// 矢印は記号で表示する（既存の `accel-nav-back = Alt+←` と揃える）。
    /// それ以外は `format_chord` の正規形そのままで、往復性を壊していないことも押さえる。
    #[test]
    fn arrows_are_displayed_as_symbols() {
        let alt = |key| Chord {
            key,
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert_eq!(parse::display_chord(alt(VK_LEFT.0)), "Alt+←");
        assert_eq!(parse::display_chord(alt(VK_RIGHT.0)), "Alt+→");
        assert_eq!(
            parse::display_chord(g(VK_DELETE.0, false, true)),
            "Shift+Delete"
        );
        let plain_delete = g(VK_DELETE.0, false, false);
        assert_eq!(
            parse::display_chord(plain_delete),
            parse::format_chord(plain_delete)
        );
    }

    /// 複数キーを持つコマンドは 1 行にまとめる（削除 = `D / Delete`）。
    #[test]
    fn multiple_chords_share_one_row() {
        let delete = binding::command_for_name("delete").expect("delete はレジストリにある");
        let entry = bound_entry(delete).expect("既定キーがある");
        assert_eq!(entry.keys, "D / Delete");
        assert_eq!(entry.note, None, "フォーカス非依存に注記は付けない");
    }

    /// フォーカス依存のコマンドには注記が付く。`I` はリスト版とツリー版が別行で並ぶ。
    #[test]
    fn focus_scoped_commands_carry_a_note() {
        let by_name = |name: &str| {
            binding::command_for_name(name)
                .and_then(bound_entry)
                .unwrap_or_else(|| panic!("'{name}' の行が作れない"))
        };
        let list = by_name("information");
        let tree = by_name("folder-information");
        assert_eq!(list.keys, "I");
        assert_eq!(tree.keys, "I");
        assert!(list.note.is_some(), "リスト専用には注記が要る");
        assert!(tree.note.is_some(), "ツリー専用には注記が要る");
        assert_ne!(list.note, tree.note, "注記でどちらの文脈かが分かる");
    }

    /// `F1`（本 Issue の入口）自身が「その他」カテゴリに出る。
    #[test]
    fn the_help_key_itself_is_listed() {
        let misc = build()
            .into_iter()
            .find(|c| c.category == Category::Misc)
            .expect("その他カテゴリがある");
        assert!(
            misc.entries.iter().any(|e| e.keys == "F1"),
            "F1 自身が一覧に出ていない"
        );
        assert_eq!(
            binding::command_for(g(VK_F1.0, false, false), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
    }

    /// 空のカテゴリは見出しごと落とす（設定で全部解除されたとき見出しだけが残らない）。
    #[test]
    fn built_categories_are_never_empty() {
        for c in build() {
            assert!(!c.entries.is_empty(), "見出し '{}' の中身が空", c.title);
        }
    }
}
