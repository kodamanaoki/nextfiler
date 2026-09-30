//! 二段ストローク（`"X K" = "コマンド"`）の 1 打目を受けてから 2 打目を待つあいだの状態（#1351）。
//!
//! 束縛表側（プレフィックスの判定・2 打目の引き当て）は
//! [`binding`](crate::presentation::keyboard::binding) が持ち、ここは「いま待っているか」だけを持つ。
//!
//! ## 誰がいつ触るか
//!
//! - **開始**: `dispatch` の段 3 が、押された chord がプレフィックスなら [`begin`](KeyPrefixController::begin)。
//! - **2 打目**: [`KeyEventFilter`] が**グローバル段より手前**で、一覧 / ツリーに居る限り修飾キー
//!   以外を無条件に `dispatch` へ転送する。`dispatch` の先頭が [`take`](KeyPrefixController::take)
//!   して解決する（2 打目は `Enter` / `Tab` / 数字 / `Ctrl`+英字でもよいので、特殊段や
//!   グローバル段より先に拾わないと奪われる）。
//! - **解除**: 上の 2 打目のほか、一覧 / ツリー以外へ届いた打鍵（[`KeyEventFilter`]）、一覧 /
//!   ツリー / ホームのフォーカス獲得、窓の非アクティブ化。**タイムアウトは持たない**
//!   ——待っているあいだはステータスバーに出し続けるので、放置しても状態は見える。
//!
//! 状態は [`Cell`] に置く。[`KeyEventFilter`] と `WM_ACTIVATE` は `&WindowState` しか持たないが、
//! どちらも解除する側なので可変借用を取らずに書けるようにしておく。
//!
//! [`KeyEventFilter`]: crate::presentation::key_event_filter
//! [`Cell`]: std::cell::Cell

use super::WindowState;
use crate::presentation::keyboard::binding::{Chord, Scope};

/// 待っている 1 打目と、それを押したときのフォーカス文脈。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingPrefix {
    pub chord: Chord,
    /// 2 打目はこの scope で引く。フォーカスが変われば解除されるので、2 打目の時点でも同じ。
    pub scope: Scope,
}

pub struct KeyPrefixController;

impl KeyPrefixController {
    /// 1 打目を受けて待ちに入る。
    pub fn begin(state: &WindowState, chord: Chord, scope: Scope) {
        state
            .ui
            .pending_prefix
            .set(Some(PendingPrefix { chord, scope }));
        super::StatusUiController::update_status_info(state);
    }

    /// 待ちを取り出して解除する（2 打目の解決に使う）。待っていなければ `None`。
    pub fn take(state: &WindowState) -> Option<PendingPrefix> {
        let pending = state.ui.pending_prefix.take();
        if pending.is_some() {
            super::StatusUiController::update_status_info(state);
        }
        pending
    }

    /// 待っていれば解除する（フォーカス移動・非アクティブ化・一覧 / ツリー外への打鍵）。
    pub fn cancel(state: &WindowState) {
        let _ = Self::take(state);
    }

    /// 待っているか。
    pub fn is_pending(state: &WindowState) -> bool {
        state.ui.pending_prefix.get().is_some()
    }
}
