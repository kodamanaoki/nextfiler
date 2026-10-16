//! ジョブ完了時・入力待ち時の注意喚起（#2669）。
//!
//! 設定（`[file_operations]` の `attention_flash_taskbar` / `attention_restore_minimized`）が
//! オンなら、窓が前面に無いときタスクバーのボタンを点滅させ、最小化されていれば元のサイズへ
//! 戻す。どちらも既定オフ（現行挙動）。
//!
//! # 契機は 2 つ
//!
//! - **窓が落ち着いた**（[`AttentionReason::Settled`]）。窓ごとの「処理中→落ち着いた」遷移で、
//!   判定は完了時アクション（#1460）の台帳 [`finish_action::sync_window`] が持つ。ジョブ 1 本ごと
//!   （`handle_file_op_complete`）でなく窓の遷移にしてあるのは、内蔵コマンドの列（#1536）の
//!   ステップの合間や、完了に続けて投入するジョブ（新規フォルダーへの移動など）の前に鳴らさない
//!   ため。全窓が落ち着いた時点（予約の判定）にしないのは、別の窓が処理中だとこの窓の完了が
//!   鳴らないため。
//! - **ジョブが利用者の応答を待つ**（[`AttentionReason::WaitingForInput`]）。上書きの確認・
//!   書庫のパスワード。ジョブから利用者へ尋ねる経路は `JobUiDelegate` の 2 メソッドだけで、
//!   製品の実装は `Win32JobUiDelegate` 1 つ（ワーカースレッドで呼ばれる）なので、そこから
//!   [`request_from_worker`] で投函する。
//!
//! どちらも**その場で鳴らさず、窓へ投函して UI スレッドで適用する**。落ち着いた地点は完了処理の
//! 途中で、その残り（続くジョブの投入）より先に判定を確定させないため——配送先でもう一度
//! 「まだ落ち着いているか」を確かめる。入力待ちはワーカースレッドからなので、どのみち投函になる。
//!
//! # 点滅を止めるのは OS
//!
//! `FLASHW_TIMERNOFG` で、窓が前面へ来るまで点滅を続ける。
//!
//! [`finish_action::sync_window`]: crate::presentation::windows::finish_action::sync_window

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GA_ROOTOWNER, GetAncestor,
    GetForegroundWindow, IsIconic, IsWindow, SW_RESTORE, ShowWindow,
};

use crate::domain::config::AppConfig;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// 注意喚起の契機。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionReason {
    /// 窓の処理（ジョブ・内蔵コマンドの列）がすべて終わった。配送先で「まだ落ち着いているか」を
    /// 確かめ直す。
    Settled,
    /// ジョブが利用者の応答を待って止まった（上書きの確認・書庫のパスワード）。
    WaitingForInput,
}

/// 適用する操作。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttentionActions {
    pub restore: bool,
    pub flash: bool,
}

/// 設定と窓の状態から、何をするかを決める。
///
/// - `restore`: 最小化されていて、元に戻す設定がオン。
/// - `flash`: 点滅の設定がオンで、前面がこの窓（とその owned 窓）でない。最小化されている窓は
///   前面になりえないので、戻した後も点滅させる——戻すだけでは前面に来ない（フォアグラウンドの
///   制限）ので、利用者が気付く手掛かりは点滅のほうになる。
pub fn decide(
    flash_enabled: bool,
    restore_enabled: bool,
    iconic: bool,
    foreground_is_ours: bool,
) -> AttentionActions {
    AttentionActions {
        restore: restore_enabled && iconic,
        flash: flash_enabled && !foreground_is_ours,
    }
}

/// ワーカースレッドから注意喚起を頼む（入力待ち）。投函だけで、設定は配送先で読む。
pub fn request_from_worker(window: HWND) {
    let _ = post_app_message(
        window,
        AppMessage::RequestAttention(AttentionReason::WaitingForInput),
    );
}

/// 設定に従って窓へ注意喚起を適用する。UI スレッドから呼ぶ。
pub fn apply(window: HWND, config: &AppConfig, reason: AttentionReason) {
    let flash_enabled = config.attention_flash_taskbar();
    let restore_enabled = config.attention_restore_minimized();
    if !flash_enabled && !restore_enabled {
        return;
    }
    // SAFETY: 読むだけの Win32 呼び出し。`window` が壊れていれば `IsWindow` が偽を返す。
    let (iconic, foreground_is_ours) = unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return;
        }
        let foreground = GetForegroundWindow();
        let ours = !foreground.is_invalid()
            && (foreground == window || GetAncestor(foreground, GA_ROOTOWNER) == window);
        (IsIconic(window).as_bool(), ours)
    };
    let actions = decide(flash_enabled, restore_enabled, iconic, foreground_is_ours);
    log::info!(
        "attention: reason={reason:?} iconic={iconic} foreground_is_ours={foreground_is_ours} \
         restore={} flash={}",
        actions.restore,
        actions.flash
    );
    // SAFETY: `window` は直前に `IsWindow` で確かめた、この UI スレッドの主窓。
    unsafe {
        if actions.restore {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        if actions.flash {
            let info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: window,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 0,
                dwTimeout: 0,
            };
            let _ = FlashWindowEx(&info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_happens_when_both_settings_are_off() {
        assert_eq!(
            decide(false, false, true, false),
            AttentionActions::default()
        );
    }

    #[test]
    fn a_foreground_window_is_not_flashed() {
        assert_eq!(
            decide(true, false, false, true),
            AttentionActions {
                restore: false,
                flash: false
            }
        );
    }

    #[test]
    fn a_background_window_is_flashed() {
        assert_eq!(
            decide(true, false, false, false),
            AttentionActions {
                restore: false,
                flash: true
            }
        );
    }

    #[test]
    fn a_minimized_window_is_restored_and_flashed() {
        assert_eq!(
            decide(true, true, true, false),
            AttentionActions {
                restore: true,
                flash: true
            }
        );
    }

    #[test]
    fn restore_alone_does_not_flash() {
        assert_eq!(
            decide(false, true, true, false),
            AttentionActions {
                restore: true,
                flash: false
            }
        );
    }

    #[test]
    fn a_window_that_is_not_minimized_is_not_restored() {
        assert!(!decide(false, true, false, false).restore);
    }
}
