//! ショートカット一覧（チートシート）の内容モデル（#906）。
//!
//! `F1`（[`IDM_HELP_SHORTCUTS`](crate::presentation::components::menu::IDM_HELP_SHORTCUTS)）で開くダイアログ
//! （[`shortcut_help_dialog`](crate::presentation::dialogs::shortcut_help_dialog)）へ渡す
//! 「カテゴリ → 行」の並びをここで組み立てる。Win32 に一切触れない純粋なデータ生成なので、
//! 内容そのものをユニットテストで固定できる。
//!
//! ## 二本立てにする理由
//!
//! 行の出どころは 2 つある。
//!
//! 1. **束縛テーブル**（[`binding::effective`]）— chord → Command ID。キー表記はここから
//!    機械的に導くので、既定の割当を変えても `config.toml` の `[keybindings]`（#41）で
//!    再割当しても、一覧は何もせずに追随する。表示名は Command ID から
//!    [`command_registry`] を引く（#876 の単一レジストリ）。
//! 2. **[`SPECIAL_KEYS`]**（手書き）— 束縛テーブルに載らないキー。`/` `:` `S` のモード起動、
//!    `Enter` / `Esc` / `Tab` / `Backspace`、`Ctrl`+英字のインクリメンタルサーチ、
//!    [`GlobalKeyHandler`](super::handlers::global) が固定で処理する `Shift+Q`、
//!    ツリー自身の既定である `↑` `↓` `←` `→`。**どこにも表として存在しない**ため、ここが唯一の
//!    掲載元になる。
//!
//! 手書き側が古くなる危険はテスト `special_keys_never_shadow_the_binding_table` が塞ぐ。
//! 掲載した chord が「予約キーでもなく束縛テーブルからも引ける」状態になったら
//! （＝二重掲載になったら）落ちる。
//!
//! [`command_registry`]: crate::presentation::command_registry

use super::binding::{self, Category, Chord, Scope, parse};
use super::constants::{KEY_A, KEY_COLON, KEY_Q, KEY_S, KEY_SLASH};
use crate::infrastructure::i18n::{tr, tr_args};
use crate::presentation::command_registry;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_OEM_4, VK_OEM_6, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};

/// 同じコマンドに複数のキーが割り当たっているときの区切り（`D / Delete`）。
const KEY_SEPARATOR: &str = " / ";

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
    /// 二重掲載の検出に使う chord。`keys` が範囲表記（`Ctrl+A` 〜 `Ctrl+Z`）のときは代表 1 件。
    ///
    /// 表示には使わない**検査専用**のフィールドで、読むのは
    /// `special_keys_never_shadow_the_binding_table` だけ。
    #[cfg_attr(not(test), allow(dead_code))]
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
    sk(
        Category::Misc,
        "Ctrl+A 〜 Ctrl+Z",
        "shortcut-special-incremental-search",
        None,
        &[g(KEY_A, true, false)],
    ),
    sk(
        Category::Misc,
        "Ctrl+Shift+A 〜 Ctrl+Shift+Z",
        "shortcut-special-incremental-search-back",
        None,
        &[g(KEY_A, true, true)],
    ),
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

/// 一覧の全内容を組み立てる。空になったカテゴリは落とす（設定で全解除された場合）。
pub fn build() -> Vec<ShortcutCategory> {
    Category::ALL
        .iter()
        .filter_map(|&category| {
            let mut entries: Vec<ShortcutEntry> = command_registry::COMMANDS
                .iter()
                .filter(|c| c.category == category)
                .filter_map(bound_entry)
                .collect();
            entries.extend(
                SPECIAL_KEYS
                    .iter()
                    .filter(|s| s.category == category)
                    .map(|s| ShortcutEntry {
                        keys: s.keys.to_string(),
                        description: tr(s.label_key),
                        note: s.note_key.map(tr),
                    }),
            );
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

/// `[keybindings]` がユーザー定義コマンドを名指しした束縛の行（#1344）。
///
/// これを出さないと、`K` を `win-merge` へ割り当てた利用者の一覧から `K` の行が**丸ごと
/// 消える**（既定の「新しいフォルダー」は解除済み、名指し先は
/// [`command_registry`] に無い専用 id 帯）。実際には効くキーが「割り当て無し」に見えるので、
/// 一覧としては嘘になる。内蔵コマンドの側は [`bound_entry`] が拾うのでここでは扱わない。
///
/// 出す文言はエイリアスそのものにする。表示名（「差分を取る」）は設定を読まないと分からず、
/// 一覧の生成は Win32 にも I/O にも触れない純粋関数に保ちたいため。エイリアスはパレットの
/// 行にも併記される名前なので、それだけで登録は特定できる。
fn user_command_entries() -> Vec<ShortcutEntry> {
    let mut rows: Vec<(&'static str, Vec<String>)> = Vec::new();
    for b in binding::effective() {
        let Some(alias) = binding::user_command_alias(b.command) else {
            continue;
        };
        // 同じエイリアスへ複数の chord を割り当てられる（slot は 1 つ）。1 行にまとめる。
        match rows.iter_mut().find(|(a, _)| *a == alias) {
            Some((_, keys)) => keys.push(parse::display_chord(b.chord)),
            None => rows.push((alias, vec![parse::display_chord(b.chord)])),
        }
    }
    rows.into_iter()
        .map(|(alias, keys)| ShortcutEntry {
            keys: keys.join(KEY_SEPARATOR),
            description: tr_args("shortcut-user-command", &[("alias", alias.to_string())]),
            note: None,
        })
        .collect()
}

/// 束縛テーブル由来の 1 行。キーが 1 つも割り当たっていなければ `None`。
///
/// **既定キーを持たないコマンドはここで落ちる**——`copy-path` や `toggle-hidden` のように
/// メニュー / パレット専用のコマンドは、利用者が `[keybindings]` で割り当てた時点から
/// 一覧へ現れる（#1530）。`config.toml` で `""` を割り当てて無効化した場合も同じ。
fn bound_entry(command: &command_registry::Command) -> Option<ShortcutEntry> {
    let keys: Vec<String> = binding::effective()
        .iter()
        .filter(|b| b.command == command.id && b.scope == command.scope)
        .map(|b| parse::display_chord(b.chord))
        .collect();
    if keys.is_empty() {
        return None;
    }
    Some(ShortcutEntry {
        keys: keys.join(KEY_SEPARATOR),
        description: tr(command.name_key),
        note: scope_note(command.scope),
    })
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
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F1};

    /// 一覧が参照する i18n キーの全列挙（翻訳漏れ検査用）。
    fn all_message_keys() -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = Category::ALL.iter().map(|c| c.title_key()).collect();
        keys.extend([
            "shortcut-entry-note",
            "shortcut-scope-list",
            "shortcut-scope-tree",
            "shortcut-scope-address-bar",
        ]);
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
    /// 形式が崩れていると [`bound_entry`] が `tr()` に未定義キーを渡し、実機では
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
