//! テストスレッドのキー状態を整えるテスト共通ヘルパー（#2688, #2690）。
//!
//! 受け手のウィンドウプロシージャは `WM_KEYDOWN` の処理中に `GetKeyState` で修飾キーを読む。
//! スレッドのキー状態は**生まれた瞬間の物理キー状態を引き継ぎ**、メッセージを汲まないテストでは
//! 離しが反映されないので、libtest がワーカースレッドを作った瞬間に机上で修飾キーが押されていると、
//! そのテストの間ずっと修飾キーが残る（実測: 外から Ctrl を 300ms 押す間の `text_body` 全件で
//! 18 回中 2 回、`End` が `Ctrl+End` として末尾へ）。
//! 逆に `SetKeyboardState` で自スレッドの修飾キーを立てられるので、修飾キー付きの実キー経路も
//! テストから表明できる。キー状態はスレッドごとなので、どちらも他のテストには漏れない。

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, SetKeyboardState, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};

/// このスレッドのキー状態で `vks` の押下を一括で書き換える。
unsafe fn set_keys_down(vks: &[VIRTUAL_KEY], down: bool) {
    let mut keys = [0u8; 256];
    unsafe {
        GetKeyboardState(&mut keys).expect("GetKeyboardState");
        for vk in vks {
            keys[vk.0 as usize] = if down { 0x80 } else { 0 };
        }
        SetKeyboardState(&keys).expect("SetKeyboardState");
    }
}

/// このスレッドのキー状態から修飾キー（Ctrl / Shift / Alt / Win）を下ろす。
///
/// キーを送る直前に呼ぶ。下ろすのが送る直前なので、修飾キーがどの経路で立っていても効く。
pub(crate) unsafe fn release_modifier_keys() {
    unsafe {
        set_keys_down(
            &[
                VK_CONTROL,
                VK_LCONTROL,
                VK_RCONTROL,
                VK_SHIFT,
                VK_LSHIFT,
                VK_RSHIFT,
                VK_MENU,
                VK_LMENU,
                VK_RMENU,
                VK_LWIN,
                VK_RWIN,
            ],
            false,
        );
        for vk in [VK_CONTROL, VK_SHIFT, VK_MENU] {
            assert!(
                GetKeyState(vk.0 as i32) >= 0,
                "前提: このスレッドの修飾キー {} が下りている",
                vk.0
            );
        }
    }
}

/// このスレッドのキー状態を「修飾キーは Shift だけが立っている」にする（Shift 付きの実キー
/// 経路を表明するため）。机上から引き継いだ Ctrl / Alt を先に下ろすので、Ctrl も読む経路
/// （←→ の通知判定など）で使っても Ctrl+Shift にならない。
pub(crate) unsafe fn hold_shift() {
    unsafe {
        release_modifier_keys();
        set_keys_down(&[VK_SHIFT, VK_LSHIFT], true);
        assert!(
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            "前提: このスレッドの Shift が立っている"
        );
    }
}
