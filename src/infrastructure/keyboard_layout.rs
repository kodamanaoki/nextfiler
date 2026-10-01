//! 装着中のキーボード配列の判定（#1529）。
//!
//! 初回起動時に 1 度だけ呼ばれ、結果は `config.toml` の `keyboard_layout` へ保存される
//! （以後は保存値に従う）。判定するのは「既定キーバインドの配列差をどちらで持つか」だけ。
//!
//! # なぜ `GetKeyboardType` でなく `MapVirtualKeyExW` か
//!
//! 知りたいのは「`VK_OEM_7` を押すと何が打たれるか」——JIS なら `^`、US なら `'`——である。
//! `GetKeyboardType(0)`（日本語キーボードは 7）はキーボードの種別を返すが、実際に仮想キーを
//! 刻印へ対応づけるのは入力中のレイアウト（HKL）なので、両者が食い違う構成（JIS 配列の機械で
//! 101 レイアウトを使う等）で誤る。レイアウトそのものに `VK_OEM_7` の文字を問えば、判定対象と
//! 判定根拠が一致する。

use crate::domain::config::{AppConfig, KeyboardLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VK_TO_CHAR, MapVirtualKeyExW, VK_OEM_7,
};

/// 呼び出しスレッドの入力レイアウトから配列を判定する。
pub fn detect() -> KeyboardLayout {
    // SAFETY: 引数 0 は呼び出しスレッド自身。HKL を返すだけで失敗しない。
    let hkl = unsafe { GetKeyboardLayout(0) };
    // SAFETY: 値渡しのみ。対応が無ければ 0 が返る。
    let mapped = unsafe { MapVirtualKeyExW(VK_OEM_7.0 as u32, MAPVK_VK_TO_CHAR, Some(hkl)) };
    let ch = vk_to_char_result(mapped);
    let layout = classify(ch);
    log::info!(
        "keyboard layout detected: {} (hkl={:#x}, VK_OEM_7 -> {ch:?})",
        layout.as_config_value(),
        hkl.0 as usize
    );
    layout
}

/// `config.keyboard_layout` が未確定なら、装着中の配列を判定して埋める。埋めたら `true`。
///
/// 既定キーバインドの配列差（#1529）は束縛表を作るたびに効くので、表を作る入口はすべてここを
/// 通す: 起動時（`main`）・設定の保存後の作り直し（`SettingsChanged`、#1409）・キーバインド
/// パネルの既定列。起動時だけで埋めると、利用者が `keyboard_layout` の行を消して設定ダイアログの
/// OK を押したときに、US 配列でも JIS の既定（ピン留めが `^`）へ切り替わる。
pub fn fill_if_missing(config: &mut AppConfig) -> bool {
    if config.keyboard_layout.is_some() {
        return false;
    }
    config.keyboard_layout = Some(detect().as_config_value().to_string());
    true
}

/// `MapVirtualKeyExW(MAPVK_VK_TO_CHAR)` の戻り値を文字へ。
///
/// 下位ワードが文字で、デッドキー（US-International の `'` など）は最上位ビットが立つ。
/// デッドキーでも刻印は同じなので、ビットを落として文字として扱う。0 は対応なし。
fn vk_to_char_result(mapped: u32) -> Option<char> {
    let code = mapped & 0xFFFF;
    if code == 0 {
        None
    } else {
        char::from_u32(code)
    }
}

/// `VK_OEM_7` が打つ文字から配列を決める。
///
/// `'` を打つ配列だけを US とし、それ以外（JIS の `^`・独仏など別の配列・取得失敗）は
/// JIS 既定のまま——既定表の挙動を変えない側へ倒す。
fn classify(oem7: Option<char>) -> KeyboardLayout {
    match oem7 {
        Some('\'') => KeyboardLayout::Us,
        _ => KeyboardLayout::Jis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apostrophe_is_us() {
        assert_eq!(classify(Some('\'')), KeyboardLayout::Us);
    }

    #[test]
    fn caret_is_jis() {
        assert_eq!(classify(Some('^')), KeyboardLayout::Jis);
    }

    /// JIS でも US でもない配列（独の `Ä` など）と取得失敗は、既定表を変えない JIS へ寄せる。
    #[test]
    fn other_layouts_and_failure_stay_jis() {
        assert_eq!(classify(Some('Ä')), KeyboardLayout::Jis);
        assert_eq!(classify(None), KeyboardLayout::Jis);
    }

    /// デッドキー（最上位ビット）でも文字として読む。US-International の `'` がこれ。
    #[test]
    fn dead_key_bit_is_ignored() {
        assert_eq!(vk_to_char_result(0x8000_0027), Some('\''));
        assert_eq!(vk_to_char_result(0x0000_005E), Some('^'));
        assert_eq!(vk_to_char_result(0), None);
    }
}
