//! グローバルホットキー（#1441）の chord の解釈・検証と、Win32 の 2 つの表現との変換。
//!
//! 前面化のホットキーは `RegisterHotKey` で OS に登録するため、**アプリのどの窓より手前**で
//! 奪われる——`WM_KEYDOWN` として届く前に `WM_HOTKEY` へ化けるので、同じ chord を
//! `[keybindings]` に書いていてもそちらは影に入る。だから受け付ける集合は
//! `[keybindings]` と同じパーサ（[`parse_chord`]）と同じ予約述語（[`is_reserved`]）で決め、
//! さらに「`Ctrl` か `Alt` を含む」ことを要求する（修飾なしの `F12` や `Shift+A` を OS 全体
//! から奪うと、他のアプリで `F12` や大文字の `A` が打てなくなる。設定パネルの hotkey
//! コントロールも `HKCOMB_NONE | HKCOMB_S` で同じ 2 形を拒む）。加えて、chord は config に
//! **書けて読み戻せる**名前を持たなければならない——hotkey コントロールはテンキーや OEM 記号
//! も受けるが、`format_chord` がそれらを `VK_0x..` と書き、`parse_chord` はその形を受けない。
//! 例外は `VK_OEM_PLUS` で、#1529 で `=` という名前を持ったので通る（JIS 配列では `;` キーを
//! 押しても config には `=` と書かれる。名前が US 刻印なのは `parse` 冒頭の注記のとおり）。
//!
//! 入口は 2 つ——config の手書き値（`[resident] hotkey`、起動時と設定変更時に
//! [`parse_global_hotkey`]）と、設定パネルの hotkey コントロール（`msctls_hotkey32`、
//! [`from_hotkey_control`] → [`validate_global_hotkey`]）——で、判定はどちらも
//! [`validate_global_hotkey`] 1 か所を通る。
//!
//! `Win` 修飾は受け付けない。パーサが `Win+` をエラーにする（`[keybindings]` と同じ）のと、
//! hotkey コントロールが `HOTKEYF_*` に `Win` を持たないのが揃っているので、ここだけ広げると
//! 設定パネルで入れられない値が config にだけ書ける非対称になる。

use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::binding::parse::{format_chord, is_reserved, parse_chord};
use windows::Win32::UI::Controls::{HOTKEYF_ALT, HOTKEYF_CONTROL, HOTKEYF_SHIFT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};

/// グローバルホットキーとして受け付けられない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRejection {
    /// chord 文字列を解釈できない（[`parse_chord`] の説明メッセージ）。hotkey コントロール
    /// 由来の chord では「config に書ける名前を持たないキー」（テンキー・OEM 記号等）。
    Unparsable(String),
    /// `Ctrl` も `Alt` も無い。OS 全体からその素のキー（`Shift` だけなら大文字や記号）を
    /// 奪うことになる。
    NoModifier,
    /// `[keybindings]` でも予約されている chord（インクリメンタルサーチの起動修飾+英字＝既定は
    /// `Shift`+英字、`Alt+F4` / `Alt+Space` など）。
    Reserved,
}

/// chord がグローバルホットキーとして登録できるか。
///
/// 予約の判定は `[keybindings]` の [`is_reserved`] をそのまま使う。**ここで独自の集合を
/// 持たない**——修飾+英字の予約帯（#1379 原則 2）が `[keybindings]` 側で広がったり
/// 狭まったり、起動修飾の設定（`[incremental_search]`、#1380）で動いたりしたとき、こちらだけ
/// 古い集合を見続けないため。
///
/// その帰結として、#2585 で起動修飾の既定が `Ctrl` から `Shift` へ移ったとき、`Ctrl`+英字
/// （`Ctrl+E` など）も登録できるようになった——`Alt`+英字が以前から登録できたのと同じ扱いで、
/// どの chord を OS 全体から奪うかは利用者が選ぶ。`[keybindings]` の既定（`Ctrl+K` など）と
/// 重ねれば、冒頭の注記どおりそちらが影に入る。
pub fn validate_global_hotkey(chord: Chord) -> Result<(), HotkeyRejection> {
    if !(chord.ctrl || chord.alt) {
        return Err(HotkeyRejection::NoModifier);
    }
    if is_reserved(chord) {
        return Err(HotkeyRejection::Reserved);
    }
    // config を往復できるか。`[keybindings]` のキー名表に無い仮想キーは `VK_0x..` と書かれ、
    // 次の起動で `Unparsable` になる（設定パネルで通したのに効かない）。
    if let Err(reason) = parse_chord(&format_chord(chord)) {
        return Err(HotkeyRejection::Unparsable(reason));
    }
    Ok(())
}

/// config の文字列（`[resident] hotkey`）を検証済みの [`Chord`] へ。
pub fn parse_global_hotkey(s: &str) -> Result<Chord, HotkeyRejection> {
    let chord = parse_chord(s).map_err(HotkeyRejection::Unparsable)?;
    validate_global_hotkey(chord)?;
    Ok(chord)
}

/// `RegisterHotKey` に渡す（修飾, 仮想キー）。`MOD_NOREPEAT` を付けて長押しの自動繰り返しで
/// `WM_HOTKEY` が連打されないようにする（前面化を繰り返しても害は無いが、無駄な再描画を
/// 起こさない）。
pub fn to_register_args(chord: Chord) -> (HOT_KEY_MODIFIERS, u32) {
    let mut modifiers = MOD_NOREPEAT;
    if chord.ctrl {
        modifiers |= MOD_CONTROL;
    }
    if chord.alt {
        modifiers |= MOD_ALT;
    }
    if chord.shift {
        modifiers |= MOD_SHIFT;
    }
    (modifiers, chord.key as u32)
}

/// hotkey コントロール（`HKM_GETHOTKEY` の戻り値）→ [`Chord`]。下位バイトが仮想キー、
/// 上位バイトが `HOTKEYF_*`。仮想キーが 0（未入力）なら `None`。
///
/// `HOTKEYF_EXT`（拡張キー。テンキーの `Enter` と本体の `Enter` を区別する印）は捨てる
/// ——`RegisterHotKey` は仮想キーで登録するので、どちらの `Enter` でも同じ chord になる。
pub fn from_hotkey_control(word: u16) -> Option<Chord> {
    let vk = word & 0xFF;
    if vk == 0 {
        return None;
    }
    let flags = (word >> 8) as u32;
    Some(Chord {
        key: vk,
        ctrl: flags & HOTKEYF_CONTROL != 0,
        alt: flags & HOTKEYF_ALT != 0,
        shift: flags & HOTKEYF_SHIFT != 0,
    })
}

/// [`Chord`] → hotkey コントロールへ入れる語（`HKM_SETHOTKEY` の `wParam`）。
pub fn to_hotkey_control(chord: Chord) -> u16 {
    let mut flags: u32 = 0;
    if chord.ctrl {
        flags |= HOTKEYF_CONTROL;
    }
    if chord.alt {
        flags |= HOTKEYF_ALT;
    }
    if chord.shift {
        flags |= HOTKEYF_SHIFT;
    }
    ((flags as u16) << 8) | (chord.key & 0xFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::binding::parse::format_chord;
    use windows::Win32::UI::Controls::HOTKEYF_EXT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F12, VK_HOME, VK_RETURN};

    /// 修飾なし・`Shift` だけのキーは OS 全体から素のキー（大文字・記号）を奪うので登録しない
    /// （設定パネルの `HKCOMB_NONE | HKCOMB_S` と同じ 2 形）。
    #[test]
    fn a_global_hotkey_needs_ctrl_or_alt() {
        for text in ["F12", "Home", "Shift+F12", "Shift+A", "Shift+1"] {
            assert_eq!(
                parse_global_hotkey(text),
                Err(HotkeyRejection::NoModifier),
                "{text}"
            );
        }
    }

    /// config に書けない名前のキー（テンキー・OEM 記号）は、hotkey コントロールが受けても
    /// 登録しない——書いても次の起動で読めない。
    #[test]
    fn keys_without_a_config_name_are_rejected() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_NUMPAD0, VK_OEM_MINUS};
        for vk in [VK_NUMPAD0.0, VK_OEM_MINUS.0] {
            let chord = Chord {
                key: vk,
                ctrl: true,
                alt: true,
                shift: false,
            };
            assert!(
                matches!(
                    validate_global_hotkey(chord),
                    Err(HotkeyRejection::Unparsable(_))
                ),
                "vk={vk:#x}"
            );
        }
    }

    /// 予約の集合は `[keybindings]` の `is_reserved` と同一で、独自に持たない。
    /// 既定の起動修飾では `Shift`+英字・`Ctrl+Shift`+英字（インクリメンタルサーチ）と
    /// `Ctrl+Alt`+英字（AltGr、設定に依らず予約）が予約になる。`Ctrl`+英字は予約でなく
    /// 通る（#2585 より前は予約だった）。
    #[test]
    fn reserved_chords_are_rejected_with_the_same_predicate_as_keybindings() {
        for text in ["Ctrl+Alt+E", "Ctrl+Shift+Q", "Alt+F4", "Alt+Space"] {
            let chord = parse_chord(text).unwrap();
            assert!(is_reserved(chord), "{text} は [keybindings] でも予約のはず");
            assert_eq!(
                parse_global_hotkey(text),
                Err(HotkeyRejection::Reserved),
                "{text}"
            );
        }
        // `Ctrl`+英字は既定の起動修飾では予約でない。
        assert!(!is_reserved(parse_chord("Ctrl+E").unwrap()));
        assert!(parse_global_hotkey("Ctrl+E").is_ok());
    }

    /// keyboard.md「既定で空いているキー」の帯（ファンクション段・名前付きキー）に修飾を
    /// 足した chord は通る。
    #[test]
    fn free_chords_are_accepted() {
        for text in [
            "Ctrl+Alt+F12",
            "Ctrl+Shift+F9",
            "Alt+Shift+Home",
            "Ctrl+Alt+4",
        ] {
            let chord = parse_global_hotkey(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert_eq!(format_chord(chord), text, "正規形で往復する");
        }
    }

    #[test]
    fn unparsable_text_is_reported() {
        assert!(matches!(
            parse_global_hotkey("Win+F12"),
            Err(HotkeyRejection::Unparsable(_))
        ));
        assert!(matches!(
            parse_global_hotkey("Ctrl+NoSuchKey"),
            Err(HotkeyRejection::Unparsable(_))
        ));
        assert!(matches!(
            parse_global_hotkey(""),
            Err(HotkeyRejection::Unparsable(_))
        ));
    }

    /// hotkey コントロールの語と `Chord` は往復し、`HOTKEYF_EXT` は捨てる。未入力（vk=0）は `None`。
    #[test]
    fn hotkey_control_word_round_trips() {
        let chord = Chord {
            key: VK_F12.0,
            ctrl: true,
            alt: true,
            shift: false,
        };
        let word = to_hotkey_control(chord);
        assert_eq!(word & 0xFF, VK_F12.0);
        assert_eq!(from_hotkey_control(word), Some(chord));

        let with_ext = word | ((HOTKEYF_EXT as u16) << 8);
        assert_eq!(
            from_hotkey_control(with_ext),
            Some(chord),
            "拡張キーの印は chord に載らない"
        );

        let all = Chord {
            key: VK_HOME.0,
            ctrl: true,
            alt: true,
            shift: true,
        };
        assert_eq!(from_hotkey_control(to_hotkey_control(all)), Some(all));

        assert_eq!(from_hotkey_control(0), None);
        assert_eq!(
            from_hotkey_control((HOTKEYF_CONTROL as u16) << 8),
            None,
            "修飾だけで仮想キーが無い語は未入力"
        );
    }

    /// `RegisterHotKey` の引数には修飾と `MOD_NOREPEAT` が載る。
    #[test]
    fn register_args_carry_modifiers_and_norepeat() {
        let chord = parse_global_hotkey("Ctrl+Shift+F9").unwrap();
        let (modifiers, vk) = to_register_args(chord);
        assert_eq!(vk, 0x78, "VK_F9");
        assert_eq!(modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(
            modifiers & MOD_ALT,
            HOT_KEY_MODIFIERS(0),
            "押していない修飾は載らない"
        );

        // 予約側でも変換自体は純粋（検証は呼び出し側）。
        let enter = Chord {
            key: VK_RETURN.0,
            ctrl: false,
            alt: true,
            shift: false,
        };
        assert_eq!(to_register_args(enter), (MOD_ALT | MOD_NOREPEAT, 0x0D));
    }
}
