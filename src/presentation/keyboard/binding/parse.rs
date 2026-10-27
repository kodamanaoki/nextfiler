//! chord 文字列（`"Ctrl+Shift+N"` / `"Delete"` / `"\\"` 等）と [`Chord`] の相互変換（#41）。
//!
//! 設定ファイル `[keybindings]` のキーはこの文字列表現で書く。パーサは
//! 「`Ctrl+` / `Alt+` / `Shift+`（大小無視）の修飾子 + キートークン」を解釈する。
//! `Alt` は履歴移動（`Alt+Left` / `Alt+Right`、#1037）で使う。`Meta` / `Win` 等は未対応
//! （明示的にエラーにする）。
//!
//! ## 物理配列の注意
//!
//! `:`（[`KEY_COLON`] = `VK_OEM_1`）・`^`（[`KEY_CARET`] = `VK_OEM_7`）・
//! `\`（[`KEY_BACKSLASH`] = `VK_OEM_5`）は **JIS 物理配列前提の刻印**。同じ仮想キーコードは
//! ANSI 配列では別の刻印（例 `VK_OEM_1` は ANSI で `;`）になるため、ここで受け付ける記号は
//! 「仮想キーコードに対応する JIS 刻印」であることに注意（[`binding`](super) 冒頭の設計メモ参照）。
//!
//! 例外は `=`（[`KEY_EQUAL`] = `VK_OEM_PLUS`）で、これは **US 刻印**で名付けている。US 配列の
//! ピン留めの既定（#1529）を書き表すために加えたキーで、JIS では同じ仮想キーが `;` キーになる
//! （JIS の `;` と書くと ANSI の `VK_OEM_1` の刻印と紛らわしいため `=` を名前にした）。

use super::{Chord, Modifiers};
use crate::presentation::keyboard::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F4, VK_HOME, VK_INSERT, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

/// 名前付きキー（複数文字トークン）→ 仮想キーコード。小文字で照合する。別名を含む。
const NAMED_KEYS: &[(&str, u16)] = &[
    ("space", VK_SPACE.0),
    ("delete", VK_DELETE.0),
    ("del", VK_DELETE.0),
    ("insert", VK_INSERT.0),
    ("ins", VK_INSERT.0),
    ("home", VK_HOME.0),
    ("end", VK_END.0),
    ("pageup", VK_PRIOR.0),
    ("pgup", VK_PRIOR.0),
    ("prior", VK_PRIOR.0),
    ("pagedown", VK_NEXT.0),
    ("pgdn", VK_NEXT.0),
    ("next", VK_NEXT.0),
    ("left", VK_LEFT.0),
    ("right", VK_RIGHT.0),
    ("up", VK_UP.0),
    ("down", VK_DOWN.0),
    ("tab", VK_TAB.0),
    ("enter", VK_RETURN.0),
    ("return", VK_RETURN.0),
    ("escape", VK_ESCAPE.0),
    ("esc", VK_ESCAPE.0),
    ("backspace", VK_BACK.0),
    ("backslash", KEY_BACKSLASH),
    ("colon", KEY_COLON),
    ("caret", KEY_CARET),
    ("slash", KEY_SLASH),
    ("equal", KEY_EQUAL),
    ("equals", KEY_EQUAL),
];

/// キートークン（修飾子を除いた末尾セグメント）→ 仮想キーコード。
fn key_to_vk(token: &str) -> Option<u16> {
    let t = token.trim();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() == 1 {
        let ch = chars[0];
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase() as u16);
        }
        if ch.is_ascii_digit() {
            // '0'..'9'(0x30..0x39) はそのまま数字キーの仮想キーコード。
            return Some(ch as u16);
        }
        return match ch {
            '\\' => Some(KEY_BACKSLASH),
            ':' => Some(KEY_COLON),
            '^' => Some(KEY_CARET),
            '/' => Some(KEY_SLASH),
            '=' => Some(KEY_EQUAL),
            _ => None,
        };
    }
    let lower = t.to_ascii_lowercase();
    // F1..F24。
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(n) = rest.parse::<u16>()
        && (1..=24).contains(&n)
    {
        return Some(VK_F1.0 + (n - 1));
    }
    NAMED_KEYS
        .iter()
        .find(|(name, _)| *name == lower)
        .map(|(_, vk)| *vk)
}

/// chord 文字列を [`Chord`] へパースする。失敗時は警告に使う説明メッセージを返す。
///
/// 受理例: `"K"` / `"Shift+C"` / `"Ctrl+Insert"` / `"Alt+Left"` / `"Delete"` / `"F2"` /
/// `"\\"` / `":"`。修飾子は `Ctrl` / `Alt` / `Shift`（大小無視）のみ。`Meta` / `Win` 等は
/// 未対応でエラー。
pub fn parse_chord(s: &str) -> Result<Chord, String> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    // 注意: `+` を区切りにして「修飾子 + キー」を分離する。現行の対応キー集合（英数字・
    // F1-24・named/symbol キー `\` `:` `^` `/` `=`）は `+` を含まないため安全だが、将来 `+`
    // （`VK_OEM_PLUS` の Shift 刻印。同じキーはいま `=` と書く）や `;`（ANSI 配列での
    // `VK_OEM_1` 刻印）のように `+` を含む／紛らわしい
    // 記号キーを対応表へ加える場合は、このトークン化（末尾セグメント＝キー）の見直しが必要。
    let parts: Vec<&str> = s.split('+').collect();
    // 末尾セグメントがキー、それ以外が修飾子。
    let (mods, key_seg) = parts.split_at(parts.len() - 1);
    let key_tok = key_seg[0].trim();
    for m in mods {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "" => return Err(format!("空の修飾子があります: '{s}'")),
            "meta" | "win" | "super" | "cmd" => {
                return Err(format!("未対応の修飾子 '{}': '{s}'", m.trim()));
            }
            other => return Err(format!("不明な修飾子 '{other}': '{s}'")),
        }
    }
    let key = key_to_vk(key_tok).ok_or_else(|| format!("不明なキー名 '{key_tok}': '{s}'"))?;
    Ok(Chord {
        key,
        ctrl,
        shift,
        alt,
    })
}

/// 二段ストローク（`"X K"`、#1351）を含みうる chord 文字列を `(1 打目, 2 打目)` へパースする。
///
/// 空白区切りで 2 打まで（連続空白・前後空白は 1 区切り扱い）。各打は [`parse_chord`] で解釈する。
/// 空白が無ければ `(chord, None)`。3 打以上・空文字列はエラー。[`parse_chord`] 自体は変えない
/// （`global_hotkey` が共有する）。
///
/// **`+` に接する空白は打の区切りにしない。** [`parse_chord`] は `+` で割った各トークンを trim
/// するので、#1351 以前は `"Ctrl + Insert"` のような書き方も通っていた。空白で素直に割ると
/// これが 3 打（`Ctrl` / `+` / `Insert`）になって黙って無視される（警告はログにしか出ない）ため、
/// 前の語が `+` で終わるか次の語が `+` で始まるときは同じ打へ繋ぐ。
pub fn parse_key_sequence(s: &str) -> Result<(Chord, Option<Chord>), String> {
    let mut words: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        match words.last_mut() {
            Some(last) if last.ends_with('+') || word.starts_with('+') => last.push_str(word),
            _ => words.push(word.to_string()),
        }
    }
    let mut strokes = words.iter();
    let Some(first) = strokes.next() else {
        return Err(format!("空のキー指定です: '{s}'"));
    };
    let first = parse_chord(first)?;
    let Some(second) = strokes.next() else {
        return Ok((first, None));
    };
    let second = parse_chord(second)?;
    if strokes.next().is_some() {
        return Err(format!(
            "3 打以上のキー列は指定できません（2 打まで）: '{s}'"
        ));
    }
    Ok((first, Some(second)))
}

/// 修飾子だけの文字列（インクリメンタルサーチの起動修飾、#1380）を解釈する。
///
/// [`parse_chord`] と同じ修飾子トークン（`Ctrl`/`Control`/`Shift`/`Alt`、大小無視・順不同）を
/// 受理するが、キーは含まない。`"none"`（大小無視・前後空白は trim）または空文字は
/// 「割り当てなし」＝`Ok(None)`。`Meta`/`Win` 等・キートークンを含む文字列（`"Ctrl+K"` 等）・
/// 空の修飾子（`"Ctrl+"`）はエラー。
pub fn parse_modifiers(s: &str) -> Result<Option<Modifiers>, String> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Ok(None);
    }
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    for m in trimmed.split('+') {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "" => return Err(format!("空の修飾子があります: '{s}'")),
            other => return Err(format!("不明な修飾子 '{other}': '{s}'")),
        }
    }
    Ok(Some(Modifiers { ctrl, shift, alt }))
}

/// 仮想キーコード → 表示用のキー名（正規形）。[`format_chord`] と往復するための逆引き。
///
/// **[`parse_chord`] と往復できる表記であることが不変条件**（`round_trips_via_format` が固定）。
/// 画面に出す表記は [`display_key`] がこれを土台に矢印だけ記号へ置き換えたもので、往復性は
/// ここが担う。モジュール外の読者は [`format_chord`] / [`display_chord`] のどちらかを使うので、
/// この関数自体は私有でよい。
fn vk_to_name(vk: u16) -> String {
    // 英字（0x41..0x5A）/ 数字（0x30..0x39）はそのまま 1 文字。
    if (0x41..=0x5A).contains(&vk) || (0x30..=0x39).contains(&vk) {
        return char::from(vk as u8).to_string();
    }
    // F1..F24。
    if (VK_F1.0..=VK_F1.0 + 23).contains(&vk) {
        return format!("F{}", vk - VK_F1.0 + 1);
    }
    match vk {
        KEY_BACKSLASH => "\\".into(),
        KEY_COLON => ":".into(),
        KEY_CARET => "^".into(),
        KEY_SLASH => "/".into(),
        KEY_EQUAL => "=".into(),
        x if x == VK_SPACE.0 => "Space".into(),
        x if x == VK_DELETE.0 => "Delete".into(),
        x if x == VK_INSERT.0 => "Insert".into(),
        x if x == VK_HOME.0 => "Home".into(),
        x if x == VK_END.0 => "End".into(),
        x if x == VK_PRIOR.0 => "PageUp".into(),
        x if x == VK_NEXT.0 => "PageDown".into(),
        x if x == VK_LEFT.0 => "Left".into(),
        x if x == VK_RIGHT.0 => "Right".into(),
        x if x == VK_UP.0 => "Up".into(),
        x if x == VK_DOWN.0 => "Down".into(),
        x if x == VK_TAB.0 => "Tab".into(),
        x if x == VK_RETURN.0 => "Enter".into(),
        x if x == VK_ESCAPE.0 => "Escape".into(),
        x if x == VK_BACK.0 => "Backspace".into(),
        _ => format!("VK_{vk:#06X}"),
    }
}

/// [`Chord`] を正規形の chord 文字列へ。`Ctrl+` → `Alt+` → `Shift+` → キー名の順で連結する
/// （Windows の慣習的な並び）。
pub fn format_chord(chord: Chord) -> String {
    let mut s = String::new();
    if chord.ctrl {
        s.push_str("Ctrl+");
    }
    if chord.alt {
        s.push_str("Alt+");
    }
    if chord.shift {
        s.push_str("Shift+");
    }
    s.push_str(&vk_to_name(chord.key));
    s
}

/// [`Chord`] を**人が読む表記**へ。[`format_chord`] と同じ連結順で、矢印キーだけを記号へ
/// 置き換える。
///
/// 往復可能な正規形は [`format_chord`] の責務で、そちらは変えない（`Left` ⇄ `←` の往復は
/// [`parse_chord`] が受けないため）。こちらは画面に出す表記の単一ソースで、読者は 2 人いる:
///
/// - ショートカット一覧（#906、[`cheat_sheet`](super::super::cheat_sheet)）— 表示そのもの。
/// - ツールバーのツールチップと「…」オーバーフローメニューの表記（#2372、
///   [`command_registry::shortcut_label`](crate::presentation::command_registry::shortcut_label)）
///   — 実効束縛表から導いた表記。
///
/// 矢印は記号（`Alt+←`）で出す。ここを変えると両方が同時に動くので、片方だけ古くなることが無い。
pub fn display_chord(chord: Chord) -> String {
    let mut s = String::new();
    if chord.ctrl {
        s.push_str("Ctrl+");
    }
    if chord.alt {
        s.push_str("Alt+");
    }
    if chord.shift {
        s.push_str("Shift+");
    }
    s.push_str(&display_key(chord.key));
    s
}

/// 同じコマンドに複数のキーが割り当たっているときの区切り（`D / Delete`）。ショートカット一覧
/// （#906）とツールチップ・「…」の表記（#2372）が共用する。
pub const KEY_SEPARATOR: &str = " / ";

/// 二段ストローク（[`parse_key_sequence`] の戻り値）を**人が読む表記**へ。各打を
/// [`display_chord`] で整形して空白で連結する。単打なら [`display_chord`] と同じ。
pub fn display_sequence(first: Chord, then: Option<Chord>) -> String {
    match then {
        Some(then) => format!("{} {}", display_chord(first), display_chord(then)),
        None => display_chord(first),
    }
}

/// キー名の表示表記。矢印だけ記号にする（それ以外は [`vk_to_name`] の正規形そのまま）。
///
/// 外へ出すのは chord 単位の [`display_chord`] だけ（キー単体の表記を必要とする呼び出し元が
/// 無い）。`lib.rs` を持つこのクレートでは未使用の `pub fn` が `dead_code` に掛からないため、
/// 呼び出し元ができるまで私有のままにする。
fn display_key(vk: u16) -> String {
    match vk {
        x if x == VK_LEFT.0 => "←".into(),
        x if x == VK_RIGHT.0 => "→".into(),
        x if x == VK_UP.0 => "↑".into(),
        x if x == VK_DOWN.0 => "↓".into(),
        _ => vk_to_name(vk),
    }
}

/// この chord が「束縛テーブルへ到達せず効かない」予約キーか（#41）。
///
/// [`isearch_keys()`](super::isearch_keys) が返す実効のインクリメンタルサーチ起動修飾を使う
/// [`is_reserved_with`] への委譲。押下時の実判定と同じ実効値を使うのはこちらだけで、
/// [`merge::build_effective`](super::merge::build_effective) はグローバル初期化前に走るため
/// 別途 `config` から作った値で [`is_reserved_with`] を直接呼ぶ。
pub fn is_reserved(chord: Chord) -> bool {
    is_reserved_with(chord, super::isearch_keys())
}

/// この chord が「束縛テーブルへ到達せず効かない」予約キーか、`keys`（インクリメンタルサーチの
/// 実効起動修飾、#1380）を明示して判定する（#41）。
///
/// 割り当ててもコマンドとして働かないため、マージ時に警告してスキップする対象。3 系統ある
/// （かつての B は #2585 で消えた。見出しの文字は他所の参照のため振り直さない）:
///
/// **A. `dispatch` の特殊段が先に消費する**（[`dispatch`](super::super::handler)）:
/// - 単独（非 `Ctrl`）の `/`（即時フィルター）・`:`（コマンドパレット）・`S`（検索モード）
/// - `Enter` / `Esc` / `Tab` / `Backspace`（モード遷移・テキスト消費。修飾に依らず）
/// - `keys.forward` / `keys.backward` の組み合わせ + 英字（インクリメンタルサーチ。既定は
///   `Shift`+英字 / `Ctrl+Shift`+英字。#2585 より前は `Ctrl`+英字 / `Ctrl+Shift`+英字）。
///   割り当てなし（`None`）の側は予約しない。
///
/// **B.（撤去済み）[`GlobalKeyHandler`](super::super::handlers::global) がテーブルを経由せず
/// 固定コマンドを送るキー**。最後まで残っていた `Shift+Q`（クラウド管理）は、#2585 で `Shift`+英字を
/// インクリメンタルサーチへ明け渡したときに直書きごと撤去した。その前の `F11`（プレビュー切替）は
/// #1531 の一本化で `F3` の通常束縛になり予約から外れた（当時の判定は修飾を見なかったため
/// `Shift+F11` / `Ctrl+F11` も塞いでいた）。
///
/// **C. OS がウィンドウ操作に使う `Alt` 併用キー**（#1037）:
/// - `Alt+F4`（ウィンドウを閉じる）・`Alt+Space`（システムメニュー）。横取りするとこれらが
///   効かなくなるため、[`KeyEventFilter`](crate::presentation::key_event_filter) は
///   既定処理へ委ねる。
///
/// **D. `Ctrl+Alt`+英字（AltGr）は設定に依らず常に予約**（#1380）。国際配列の AltGr 入力が
/// 素の英字コマンドへ化けるのを防ぐ既存の仕組み（#1037）を、起動修飾のカスタマイズが空けて
/// しまわないようにする——ここを外すと `WM_KEYDOWN` の横取りレーンに載らず「設定上は割当できる
/// のに実際には効かない」状態になる。
///
/// # かつてあったカテゴリ「per-control ハンドラーが素通しするキー」（#1575 で解消）
///
/// 単独の `PageUp` / `PageDown` はここで予約していた。素通し集合のキー（矢印 / `PageUp` /
/// `PageDown` / `F10`）は
/// [`intercept_exact_in_view`](super::intercept_exact_in_view) の完全一致レーンで割り当てられる
/// ようになったので、**予約ではなく通常の割当対象**になった。#878 の「単独押下のページ移動を温存」は
/// 未束縛なら素通しという形で維持されている。
///
/// なお矢印と `F10` は当時**このカテゴリにも載っていなかった**（＝設定に書けるのに警告も出ず
/// 効かない）。網羅漏れを予約側で塞ぐか経路を通すかの二択で、後者を採ったのが #1575。
pub fn is_reserved_with(chord: Chord, keys: super::IncrementalSearchKeys) -> bool {
    let k = chord.key;
    let is_alpha = (0x41..=0x5A).contains(&k);
    // A. 特殊段。
    if !chord.ctrl && matches!(k, KEY_SLASH | KEY_COLON | KEY_S) {
        return true;
    }
    if k == VK_RETURN.0 || k == VK_ESCAPE.0 || k == VK_TAB.0 || k == VK_BACK.0 {
        return true;
    }
    if keys.direction(chord).is_some() {
        return true;
    }
    // C. OS がウィンドウ操作に使う Alt 併用キー。
    if chord.alt && (k == VK_F4.0 || k == VK_SPACE.0) {
        return true;
    }
    // D. Ctrl+Alt+英字（AltGr）は設定に依らず常に予約（Shift の有無は問わない）。
    if is_alpha && chord.ctrl && chord.alt {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// インクリメンタルサーチの起動修飾（#1380）。7 通りの非空組み合わせ・`none`/空文字・
    /// 順不同・大小無視・不正値を確かめる。
    #[test]
    fn parses_modifier_only_strings() {
        fn m(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
            Modifiers { ctrl, shift, alt }
        }

        // 7 通りの非空組み合わせ。
        assert_eq!(
            parse_modifiers("Ctrl").unwrap(),
            Some(m(true, false, false))
        );
        assert_eq!(parse_modifiers("Alt").unwrap(), Some(m(false, false, true)));
        assert_eq!(
            parse_modifiers("Shift").unwrap(),
            Some(m(false, true, false))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Shift").unwrap(),
            Some(m(true, true, false))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Alt").unwrap(),
            Some(m(true, false, true))
        );
        assert_eq!(
            parse_modifiers("Alt+Shift").unwrap(),
            Some(m(false, true, true))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Alt+Shift").unwrap(),
            Some(m(true, true, true))
        );

        // 割り当てなし。
        assert_eq!(parse_modifiers("none").unwrap(), None);
        assert_eq!(parse_modifiers("").unwrap(), None);
        assert_eq!(parse_modifiers(" None ").unwrap(), None);
        assert_eq!(parse_modifiers("NONE").unwrap(), None);

        // 順不同・大小無視・別名（control）。
        assert_eq!(
            parse_modifiers("shift+control").unwrap(),
            Some(m(true, true, false))
        );
        assert_eq!(
            parse_modifiers("SHIFT+CTRL").unwrap(),
            Some(m(true, true, false))
        );

        // 不正値。
        assert!(parse_modifiers("Win").is_err());
        assert!(parse_modifiers("Ctrl+K").is_err());
        assert!(parse_modifiers("Ctrl+").is_err());
        assert!(parse_modifiers("foo").is_err());
    }

    #[test]
    fn parses_plain_alpha() {
        let c = parse_chord("K").unwrap();
        assert_eq!(c, Chord::plain(KEY_K));
        // 小文字も受理し大文字へ正規化。
        assert_eq!(parse_chord("k").unwrap(), Chord::plain(KEY_K));
    }

    #[test]
    fn parses_modifiers() {
        assert_eq!(parse_chord("Shift+C").unwrap(), Chord::shift(KEY_C));
        assert_eq!(parse_chord("Ctrl+Insert").unwrap(), Chord::ctrl(KEY_INSERT));
        // 大小・別名・順不同の修飾子。
        assert_eq!(
            parse_chord("control+shift+n").unwrap(),
            Chord {
                key: KEY_N,
                ctrl: true,
                shift: true,
                alt: false
            }
        );
    }

    #[test]
    fn parses_named_and_symbol_keys() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F1, VK_SPACE};
        assert_eq!(parse_chord("Delete").unwrap(), Chord::plain(VK_DELETE.0));
        assert_eq!(parse_chord("del").unwrap(), Chord::plain(VK_DELETE.0));
        assert_eq!(parse_chord("Space").unwrap(), Chord::plain(VK_SPACE.0));
        assert_eq!(parse_chord("F1").unwrap(), Chord::plain(VK_F1.0));
        assert_eq!(parse_chord("F12").unwrap(), Chord::plain(VK_F1.0 + 11));
        assert_eq!(parse_chord("\\").unwrap(), Chord::plain(KEY_BACKSLASH));
        assert_eq!(parse_chord(":").unwrap(), Chord::plain(KEY_COLON));
        assert_eq!(parse_chord("^").unwrap(), Chord::plain(KEY_CARET));
        assert_eq!(
            parse_chord("Backslash").unwrap(),
            Chord::plain(KEY_BACKSLASH)
        );
        // #1529: US 配列のピン留めの既定キー。名前でも書ける。
        assert_eq!(parse_chord("=").unwrap(), Chord::plain(KEY_EQUAL));
        assert_eq!(parse_chord("Equal").unwrap(), Chord::plain(KEY_EQUAL));
        assert_eq!(
            parse_chord("Shift+=").unwrap(),
            Chord {
                key: KEY_EQUAL,
                ctrl: false,
                shift: true,
                alt: false
            }
        );
    }

    #[test]
    fn rejects_invalid() {
        assert!(parse_chord("Ctrl+Nope").is_err());
        assert!(parse_chord("").is_err());
        assert!(parse_chord("Meta+A").is_err());
        assert!(parse_chord("Win+L").is_err());
    }

    /// `Alt` 修飾と矢印キー名（#1037）。順不同・大小無視は他の修飾子と同じ。
    #[test]
    fn parses_alt_and_arrow_keys() {
        assert_eq!(parse_chord("Alt+Left").unwrap(), Chord::alt(VK_LEFT.0));
        assert_eq!(parse_chord("alt+right").unwrap(), Chord::alt(VK_RIGHT.0));
        assert_eq!(parse_chord("Up").unwrap(), Chord::plain(VK_UP.0));
        assert_eq!(parse_chord("Down").unwrap(), Chord::plain(VK_DOWN.0));
        assert_eq!(
            parse_chord("shift+alt+ctrl+K").unwrap(),
            Chord {
                key: KEY_K,
                ctrl: true,
                shift: true,
                alt: true
            }
        );
    }

    #[test]
    fn round_trips_via_format() {
        for s in [
            "K",
            "Shift+C",
            "Ctrl+Insert",
            "Ctrl+Shift+N",
            "Delete",
            "Space",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Alt+Left",
            "Alt+Right",
            "Up",
            "Down",
            "Ctrl+Alt+Shift+K",
            "F2",
            "\\",
            ":",
            "^",
            "/",
        ] {
            let chord = parse_chord(s).unwrap();
            let back = format_chord(chord);
            assert_eq!(back, s, "'{s}' の往復が一致しない (got '{back}')");
            // 逆方向: format 出力を再パースしても同じ chord。
            assert_eq!(parse_chord(&back).unwrap(), chord);
        }
    }

    #[test]
    fn parse_key_sequence_accepts_two_strokes() {
        assert_eq!(
            parse_key_sequence("X K").unwrap(),
            (Chord::plain(KEY_X), Some(Chord::plain(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("Ctrl+X Shift+K").unwrap(),
            (Chord::ctrl(KEY_X), Some(Chord::shift(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("  X   K  ").unwrap(),
            (Chord::plain(KEY_X), Some(Chord::plain(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("X").unwrap(),
            (Chord::plain(KEY_X), None)
        );
        assert!(parse_key_sequence("").is_err());
        assert!(parse_key_sequence("X Bogus").is_err());
    }

    /// `+` の前後の空白は打の区切りにならない（#1351 以前から通っていた書き方の互換）。
    #[test]
    fn spaces_around_plus_stay_within_one_stroke() {
        let ctrl_k = parse_chord("Ctrl+K").unwrap();
        for s in ["Ctrl + K", "Ctrl+ K", "Ctrl +K", "  Ctrl  +  K  "] {
            assert_eq!(parse_key_sequence(s), Ok((ctrl_k, None)), "{s}");
        }
        let x = parse_chord("X").unwrap();
        let shift_k = parse_chord("Shift+K").unwrap();
        assert_eq!(parse_key_sequence("X Shift + K"), Ok((x, Some(shift_k))));
    }

    #[test]
    fn three_strokes_are_rejected() {
        assert!(parse_key_sequence("X K N").is_err());
    }

    #[test]
    fn display_sequence_round_trips() {
        // 矢印は display で記号になり parse できないので除く（`round_trips_via_format` と同じ方針）。
        for s in [
            "K",
            "X K",
            "Ctrl+X Shift+K",
            "F2 Delete",
            "Alt+D Ctrl+Shift+N",
        ] {
            let (first, then) = parse_key_sequence(s).unwrap();
            let shown = display_sequence(first, then);
            assert_eq!(shown, s);
            assert_eq!(parse_key_sequence(&shown).unwrap(), (first, then));
        }
    }

    #[test]
    fn reserved_keys_detected() {
        // 単独の '/' ':' 'S'。
        assert!(is_reserved(Chord::plain(KEY_SLASH)));
        assert!(is_reserved(Chord::plain(KEY_COLON)));
        assert!(is_reserved(Chord::plain(KEY_S)));
        // Shift+S も予約（S は shift を見ない）。
        assert!(is_reserved(Chord::shift(KEY_S)));
        // Shift+英字 / Ctrl+Shift+英字（インクリメンタルサーチの既定、#2585）。
        assert!(is_reserved(Chord::shift(KEY_F)));
        assert!(is_reserved(Chord::ctrl_shift(KEY_F)));
        // Ctrl+英字は #2585 で予約を外れた（既定束縛の帯になった）。
        assert!(!is_reserved(Chord::ctrl(KEY_F)));
        // Enter/Esc/Tab/Backspace。
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_TAB};
        assert!(is_reserved(Chord::plain(VK_RETURN.0)));
        assert!(is_reserved(Chord::plain(VK_ESCAPE.0)));
        assert!(is_reserved(Chord::plain(VK_TAB.0)));
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        // Shift+Q はクラウド管理の直書き（旧カテゴリ B）が #2585 で消えた。予約なのは
        // インクリメンタルサーチの起動キーとしてで、起動修飾を変えれば空く。
        let alt_keys = super::super::IncrementalSearchKeys {
            forward: Some(super::super::Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        assert!(!is_reserved_with(Chord::shift(KEY_Q), alt_keys));
        // F11 は #1531 でここから外れた（プレビューは F3 の通常束縛へ一本化）。修飾を見ない
        // 判定だったので Ctrl+F11 / Shift+F11 も巻き添えで塞がっていた——3 chord とも空く。
        assert!(!is_reserved(Chord::plain(VK_F11.0)));
        assert!(!is_reserved(Chord::ctrl(VK_F11.0)));
        assert!(!is_reserved(Chord::shift(VK_F11.0)));
        // OS がウィンドウ操作に使う Alt 併用キー（#1037）。
        assert!(is_reserved(Chord::alt(VK_F4.0)));
        assert!(is_reserved(Chord::alt(VK_SPACE.0)));
        // Alt なしの F4 / Space は従来どおり（Ctrl+F4 はタブを閉じる実束縛、Space は選択トグル）。
        assert!(!is_reserved(Chord::ctrl(VK_F4.0)));
        assert!(!is_reserved(Chord::plain(VK_SPACE.0)));
    }

    /// 素通し集合のキーは**予約でない**（#1575）。
    ///
    /// 矢印 / `F10` はかつて「予約表に載らないのに割り当てても効かない」状態で、単独の
    /// `PageUp` / `PageDown` は予約だった。完全一致レーン
    /// （[`intercept_exact_in_view`](super::super::intercept_exact_in_view)）を通したので、
    /// **どれも普通に割り当てられる**。ここが落ちるのは予約カテゴリを復活させたとき——その場合は
    /// レーン側も一緒に戻さないと「書けるのに効かない」へ逆戻りする。
    ///
    /// `Alt+PageUp` / `Alt+PageDown` も含めるのは、旧カテゴリ B の条件が `!chord.ctrl` だけで
    /// **`Alt` 併用まで巻き込んで予約していた**ため（`Alt` レーンは当時から生きていたので、
    /// 効くはずの chord を警告付きで捨てていた）。
    #[test]
    fn pass_through_keys_are_not_reserved() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_DOWN, VK_F10, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
        };
        for key in [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_F10.0] {
            for chord in [Chord::plain(key), Chord::shift(key), Chord::ctrl(key)] {
                assert!(!is_reserved(chord), "{chord:?} は予約であってはいけない");
            }
        }
        for key in [VK_PRIOR.0, VK_NEXT.0] {
            for chord in [
                Chord::plain(key),
                Chord::shift(key),
                Chord::ctrl(key),
                Chord::alt(key),
            ] {
                assert!(!is_reserved(chord), "{chord:?} は予約であってはいけない");
            }
        }
    }

    #[test]
    fn non_reserved_defaults_pass() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F5, VK_NEXT, VK_PRIOR};
        // 既定で使う通常のコマンドキーは予約に該当しない。
        // Ctrl+PageUp/PageDown（タブ操作の実束縛）と単独 Q（登録フォルダートグル）も予約しない。
        for c in [
            Chord::plain(KEY_K),
            Chord::plain(KEY_D),
            Chord::ctrl(KEY_K),
            Chord::ctrl(KEY_INSERT),
            Chord::ctrl(VK_PRIOR.0),
            Chord::ctrl(VK_NEXT.0),
            Chord::plain(KEY_Q),
            // 履歴移動の既定（#1037）。
            Chord::alt(VK_LEFT.0),
            Chord::alt(VK_RIGHT.0),
            // 更新の既定（#1044）。かつては予約だったが実束縛になった。Ctrl 併用も
            // 修飾フォールバックで更新へ落ちるため予約しない。
            Chord::plain(VK_F5.0),
            Chord::ctrl(VK_F5.0),
        ] {
            assert!(!is_reserved(c), "{c:?} を予約扱いしてはいけない");
        }
    }

    /// #1380: `is_reserved_with` の予約帯が `IncrementalSearchKeys` に正確に追随する。
    ///
    /// 設定ごとに A〜Z × 修飾 8 通り（ctrl/shift/alt の全組み合わせ）を総当たりし、予約が
    /// 「forward 完全一致 + backward 完全一致 + Ctrl+Alt 帯（AltGr、Shift 有無を問わず） +
    /// 既存の固定予約（`!ctrl && S`）」のどれかに一致することだけを確かめる
    /// （実装をなぞらず、band の集合として独立に再計算する）。
    #[test]
    fn reserved_band_follows_isearch_keys() {
        use super::super::{AppConfig, IncrementalSearchKeys};
        use crate::domain::config::IncrementalSearchConfig;

        fn cfg(forward: Option<&str>, backward: Option<&str>) -> AppConfig {
            AppConfig {
                incremental_search: Some(IncrementalSearchConfig {
                    forward: forward.map(str::to_string),
                    backward: backward.map(str::to_string),
                    match_mode: None,
                }),
                ..Default::default()
            }
        }

        let configs: &[(&str, AppConfig)] = &[
            ("既定", AppConfig::default()),
            ("Alt/Alt+Shift", cfg(Some("Alt"), Some("Alt+Shift"))),
            ("Shift/既定backward", cfg(Some("Shift"), None)),
            ("none/none", cfg(Some("none"), Some("none"))),
            ("Ctrl+Shift のみ", cfg(Some("none"), Some("Ctrl+Shift"))),
        ];

        for (desc, config) in configs {
            let keys = IncrementalSearchKeys::from_config(config);
            for key in 0x41..=0x5Au16 {
                for ctrl in [false, true] {
                    for shift in [false, true] {
                        for alt in [false, true] {
                            let chord = Chord {
                                key,
                                ctrl,
                                shift,
                                alt,
                            };
                            let is_altgr = ctrl && alt;
                            let is_fixed = !ctrl && key == KEY_S;
                            let in_forward = keys.forward.is_some_and(|m| chord.modifiers_match(m));
                            let in_backward =
                                keys.backward.is_some_and(|m| chord.modifiers_match(m));
                            let expected = is_altgr || is_fixed || in_forward || in_backward;
                            assert_eq!(
                                is_reserved_with(chord, keys),
                                expected,
                                "設定 '{desc}' の {chord:?}: 期待={expected}"
                            );
                        }
                    }
                }
            }
        }
    }
}
