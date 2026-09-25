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

use super::Chord;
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
/// - `Command::accel_key` の突合テスト（#1288、[`command_registry`]）— 手書きの `accel-*` が
///   実際の束縛と食い違っていないかを、この表記で照合する。
///
/// 表記の基準は既存の `accel-nav-back = Alt+←`（矢印は記号）に合わせてある。ここを変えると
/// 両方が同時に動くので、片方だけ古くなることが無い。
///
/// [`command_registry`]: crate::presentation::command_registry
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
/// 割り当ててもコマンドとして働かないため、マージ時に警告してスキップする対象。3 系統ある:
///
/// **A. `dispatch` の特殊段が先に消費する**（[`dispatch`](super::super::handler)）:
/// - 単独（非 `Ctrl`）の `/`（即時フィルター）・`:`（コマンドパレット）・`S`（検索モード）
/// - `Enter` / `Esc` / `Tab` / `Backspace`（モード遷移・テキスト消費。修飾に依らず）
/// - `Ctrl`+英字（インクリメンタルサーチ）
///
/// **B. [`GlobalKeyHandler`](super::super::handlers::global) がテーブルを経由せず固定コマンドを送る**:
/// - `Shift+Q`（クラウド管理）。単独 `Q`（登録フォルダートグル）は束縛可能なので `Shift` 限定
///   （`Ctrl+Q` は上の `Ctrl`+英字で予約済み）。
///
/// `F11`（プレビュー切替）はかつてここにあったが、#1531 の一本化で `F3` の通常束縛になり予約から
/// 外れた。当時の判定は修飾を見なかったため `Shift+F11` / `Ctrl+F11` も塞いでいた。
///
/// **C. OS がウィンドウ操作に使う `Alt` 併用キー**（#1037）:
/// - `Alt+F4`（ウィンドウを閉じる）・`Alt+Space`（システムメニュー）。横取りするとこれらが
///   効かなくなるため、[`KeyEventFilter`](crate::presentation::key_event_filter) は
///   既定処理へ委ねる。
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
pub fn is_reserved(chord: Chord) -> bool {
    let k = chord.key;
    // A. 特殊段。
    if !chord.ctrl && matches!(k, KEY_SLASH | KEY_COLON | KEY_S) {
        return true;
    }
    if k == VK_RETURN.0 || k == VK_ESCAPE.0 || k == VK_TAB.0 || k == VK_BACK.0 {
        return true;
    }
    if chord.ctrl && (0x41..=0x5A).contains(&k) {
        return true;
    }
    // B. GlobalKeyHandler がテーブルを経由せず固定コマンドを送るキー。`F11`（プレビュー切替）は
    //    かつてここにあったが、#1531 の一本化で `F3` へ寄せたため予約から外れた（修飾を見ない
    //    判定だったので `Shift+F11` / `Ctrl+F11` も巻き添えで予約されていた）。
    if k == KEY_Q && chord.shift && !chord.ctrl {
        return true;
    }
    // C. OS がウィンドウ操作に使う Alt 併用キー。
    if chord.alt && (k == VK_F4.0 || k == VK_SPACE.0) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn reserved_keys_detected() {
        // 単独の '/' ':' 'S'。
        assert!(is_reserved(Chord::plain(KEY_SLASH)));
        assert!(is_reserved(Chord::plain(KEY_COLON)));
        assert!(is_reserved(Chord::plain(KEY_S)));
        // Shift+S も予約（S は shift を見ない）。
        assert!(is_reserved(Chord::shift(KEY_S)));
        // Ctrl+英字（インクリメンタルサーチ）。
        assert!(is_reserved(Chord::ctrl(KEY_F)));
        // Enter/Esc/Tab/Backspace。
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_TAB};
        assert!(is_reserved(Chord::plain(VK_RETURN.0)));
        assert!(is_reserved(Chord::plain(VK_ESCAPE.0)));
        assert!(is_reserved(Chord::plain(VK_TAB.0)));
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        // GlobalKeyHandler が固定コマンドを送る Shift+Q。
        assert!(is_reserved(Chord::shift(KEY_Q)));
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
            Chord::shift(KEY_C),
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
}
