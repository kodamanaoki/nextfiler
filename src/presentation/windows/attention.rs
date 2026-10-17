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
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GA_ROOTOWNER, GetAncestor,
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow,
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

/// 前面の窓がどこにあるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreground {
    /// この主窓か、その owned 窓（ダイアログ等）。
    ThisWindow,
    /// 同じプロセスの別の窓（別の主窓・この窓に owned でないモードレス窓）。
    OtherWindowOfThisProcess,
    /// 別のプロセスの窓、または前面の窓が無い。
    Elsewhere,
}

/// 設定と窓の状態から、何をするかを決める。
///
/// - `restore`: 最小化されていて、元に戻す設定がオン。戻し方は**アクティブにしない**
///   （[`apply`] の `SW_SHOWNOACTIVATE`。それでも前面へ来たら直前の前面窓へ返す）ので、
///   前面がどこでもキーボードフォーカスは動かない。
/// - `flash`: 点滅の設定がオンで、前面がこの窓（とその owned 窓）でないか、**この窓が最小化
///   されている**。最小化中の窓が前面扱いになっていても（スレッドのアクティブ窓のまま最小化
///   された）、利用者には見えていないので知らせる。戻した窓は前面に来ないので、戻した後も
///   点滅させる——利用者が気付く手掛かりは点滅のほうになる。
pub fn decide(
    flash_enabled: bool,
    restore_enabled: bool,
    iconic: bool,
    foreground: Foreground,
) -> AttentionActions {
    AttentionActions {
        restore: restore_enabled && iconic,
        flash: flash_enabled && (foreground != Foreground::ThisWindow || iconic),
    }
}

/// 配送先で適用するか。落ち着いた遷移からの投函は、配送までの間に次のジョブ（新規フォルダーへの
/// 移動・列の次のステップ）が投入されて窓が再び処理中なら鳴らさない——そのジョブの完了で
/// もう一度投函される。入力待ちは確かめずに鳴らす（ジョブは走っている最中なので処理中が正しい）。
pub fn should_apply(reason: AttentionReason, window_busy: bool) -> bool {
    match reason {
        AttentionReason::Settled => !window_busy,
        AttentionReason::WaitingForInput => true,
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
    let (iconic, fg, foreground) = unsafe {
        // 常駐でトレイへ隠した窓（`SW_HIDE`）は対象外——戻すとトレイの窓が勝手に画面へ出る。
        // 最小化した窓は `WS_VISIBLE` を保つので、ここでは落ちない。
        if !IsWindow(Some(window)).as_bool() || !IsWindowVisible(window).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        let foreground = if fg.is_invalid() {
            Foreground::Elsewhere
        } else if fg == window || GetAncestor(fg, GA_ROOTOWNER) == window {
            Foreground::ThisWindow
        } else {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                Foreground::OtherWindowOfThisProcess
            } else {
                Foreground::Elsewhere
            }
        };
        (IsIconic(window).as_bool(), fg, foreground)
    };
    let actions = decide(flash_enabled, restore_enabled, iconic, foreground);
    log::info!(
        "attention: reason={reason:?} iconic={iconic} foreground={foreground:?} \
         restore={} flash={}",
        actions.restore,
        actions.flash
    );
    // SAFETY: `window` は直前に `IsWindow` で確かめた、この UI スレッドの主窓。
    unsafe {
        if actions.restore {
            // `SW_RESTORE` は窓をアクティブにする。前面が別プロセスでも前面を取り（#2669 の
            // 実機検証で実測）、全主窓が同じ UI スレッドに乗る（#798）ので別の主窓からも取る
            // ——利用者が別の場所へ打っていたキー（Del・Enter）がこの窓の選択に当たる。
            // `SW_SHOWNOACTIVATE` は前面を動かさず、最小化する前に最大化していた窓は最大化で
            // 戻る（どちらも実測）。
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            // それでも**最小化中にこの窓がスレッドのアクティブ窓になっていた**ら、戻したとたんに
            // 前面へ来る。完了処理で進捗ダイアログを閉じる `restore_parent_and_close` が
            // owner（最小化中の主窓）をアクティブにするので、ジョブの完了では毎回そうなる
            // （#2669 で `WM_ACTIVATE` のバックトレースから実測）。前面が移っていたら、
            // 直前の前面窓へ返す——いまはこのプロセスが前面なので `SetForegroundWindow` が通る。
            // 入力待ちでは、ワーカーが作った確認ダイアログ（owner はこの窓）がこの間に前面を
            // 取っていても返す。応答を待つダイアログでも、利用者が打っていた別の場所のキーを
            // 横取りさせないほうを取る（気付く手掛かりは点滅）。
            if foreground != Foreground::ThisWindow && !fg.is_invalid() {
                let now = GetForegroundWindow();
                if now == window || GetAncestor(now, GA_ROOTOWNER) == window {
                    let returned = SetForegroundWindow(fg).as_bool();
                    log::info!(
                        "attention: restored window took the foreground; returned={returned}"
                    );
                }
            }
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
    use super::Foreground::{Elsewhere, OtherWindowOfThisProcess, ThisWindow};
    use super::*;

    fn actions(restore: bool, flash: bool) -> AttentionActions {
        AttentionActions { restore, flash }
    }

    #[test]
    fn nothing_happens_when_both_settings_are_off() {
        assert_eq!(decide(false, false, true, Elsewhere), actions(false, false));
    }

    /// スレッドのアクティブ窓のまま最小化された窓は前面扱いになるが、見えていないので点滅させる。
    #[test]
    fn a_minimized_window_is_flashed_even_if_it_is_the_foreground() {
        assert_eq!(decide(true, true, true, ThisWindow), actions(true, true));
    }

    #[test]
    fn a_settled_request_is_dropped_when_the_window_is_busy_again() {
        assert!(should_apply(AttentionReason::Settled, false));
        assert!(
            !should_apply(AttentionReason::Settled, true),
            "続けて投入されたジョブ・列の次のステップの前に鳴らした"
        );
    }

    #[test]
    fn a_waiting_request_is_applied_while_the_job_runs() {
        assert!(should_apply(AttentionReason::WaitingForInput, true));
        assert!(should_apply(AttentionReason::WaitingForInput, false));
    }

    #[test]
    fn a_foreground_window_is_not_flashed() {
        assert_eq!(
            decide(true, false, false, ThisWindow),
            actions(false, false)
        );
    }

    #[test]
    fn a_background_window_is_flashed() {
        assert_eq!(decide(true, false, false, Elsewhere), actions(false, true));
        assert_eq!(
            decide(true, false, false, OtherWindowOfThisProcess),
            actions(false, true)
        );
    }

    #[test]
    fn a_minimized_window_is_restored_and_flashed() {
        assert_eq!(decide(true, true, true, Elsewhere), actions(true, true));
    }

    /// 戻し方はアクティブにしない（`SW_SHOWNOACTIVATE`）ので、前面が同じプロセスの別の窓でも
    /// 戻してよい（フォーカスは動かない）。点滅も出す。
    #[test]
    fn a_window_is_restored_even_behind_another_window_of_this_process() {
        assert_eq!(
            decide(true, true, true, OtherWindowOfThisProcess),
            actions(true, true)
        );
    }

    #[test]
    fn restore_alone_does_not_flash() {
        assert_eq!(decide(false, true, true, Elsewhere), actions(true, false));
    }

    #[test]
    fn a_window_that_is_not_minimized_is_not_restored() {
        assert!(!decide(false, true, false, Elsewhere).restore);
    }
}
