//! 窓ごと再描画する自前描画コントロール向けの hover フェード配線（#682）。
//!
//! [`HoverFade`](super::HoverFade) は純粋な計算だけを持つので、`SetTimer` / `KillTimer` /
//! `InvalidateRect` を繋ぐ側が要る。バー類（コマンドバー・タブバー・パンくず・DriveBar・
//! ホーム・ポップアップメニュー）は hover が変わるたび**窓全体**を `InvalidateRect` する作りで
//! 揃っているため、その配線はここ 1 か所に持つ。
//!
//! 一覧ビュー（`ItemListView`）だけはこれを使わない。大量の行を抱えるので窓全体の再描画は
//! 高く、入場・退場の 2 項目だけを部分再描画する必要がある（#682 の受け入れ条件）。
//!
//! # タイマーの寿命
//!
//! タイマーはフェードが進行中のあいだだけ張る。張っているかどうかは [`FadeClock`] の計時状態が
//! 唯一の記録で、別にフラグを持たない（二重に持つと必ずずれて、止め忘れか二重 `SetTimer` に
//! なる）。`WM_DESTROY` では [`WindowHoverFade::stop`] を呼ぶこと。

use super::{FadeClock, HoverFade, TICK_MS, fade_enabled};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// hover のフェードと、それを進めるタイマー・再描画をまとめて面倒を見る。
///
/// `K` は hover 対象を指すキー（ボタン index、タブ index、「+ ボタン」なら `()` など）。
/// 1 つのコントロールが独立した hover 対象を複数持つ場合（タブ本体と × ボタンは同時に hover
/// する）は、これを対象の種類ごとに持つ。
#[derive(Debug, Clone, Copy)]
pub struct WindowHoverFade<K: Copy + PartialEq> {
    fade: HoverFade<K>,
    clock: FadeClock,
    timer_id: usize,
}

impl<K: Copy + PartialEq> WindowHoverFade<K> {
    /// `timer_id` は同じウィンドウ内で他の `SetTimer` と衝突しない値
    /// （タイマー ID は HWND ローカルなので、コントロールをまたぐ調整は要らない）。
    pub const fn new(timer_id: usize) -> Self {
        Self {
            fade: HoverFade::new(),
            clock: FadeClock::new(),
            timer_id,
        }
    }

    /// hover 対象を `key` へ移す。再描画が要るなら `true`。
    ///
    /// `high_contrast` はコントロールが持っている配色フラグ。ハイコントラストとシステムの
    /// アニメーション無効設定では、1 コマも回さず終端へ落として即時切替に戻す。
    pub fn set_target(&mut self, window: HWND, key: Option<K>, high_contrast: bool) -> bool {
        if !self.fade.set_target(key) {
            return false;
        }
        // ダミーウィンドウ（単体テスト）ではタイマーを張れないので即時扱いにする。
        if window.is_invalid() || !fade_enabled(high_contrast) {
            self.fade.snap();
            self.stop(window);
        } else {
            self.arm(window);
        }
        invalidate(window);
        true
    }

    /// `WM_TIMER` から呼んでフェードを 1 コマ進め、窓を再描画する。収束したらタイマーを止める。
    pub fn tick(&mut self, window: HWND) {
        let dt = self.clock.elapsed_ms();
        if !self.fade.tick(dt) {
            self.stop(window);
        }
        invalidate(window);
    }

    /// `key` に載っている hover の濃さ（0..=1）。
    pub fn alpha(&self, key: K) -> f32 {
        self.fade.alpha(key)
    }

    /// 現在の hover 対象（退場中は含まない）。
    pub fn target(&self) -> Option<K> {
        self.fade.target()
    }

    /// hover もフェードも無い状態へ戻す（対象の並びが作り直されたときなど。
    /// キーが index なら、並べ替えの前後で同じ index が別のものを指す）。
    ///
    /// タイマーは張ったままにする — 次のコマで [`tick`](Self::tick) が「もう動いていない」と
    /// 見て自分で落とす。窓を要求しないので、ハンドルを持たない状態オブジェクトからも呼べる。
    /// **再描画は呼び出し側の責任**（並びの作り直しにはどのみち再描画が伴う）。
    pub fn clear(&mut self) {
        self.fade.clear();
    }

    /// タイマーを落とす。`WM_DESTROY` から必ず呼ぶ。
    pub fn stop(&mut self, window: HWND) {
        if self.clock.is_running() {
            self.clock.stop();
            unsafe {
                let _ = KillTimer(Some(window), self.timer_id);
            }
        }
    }

    fn arm(&mut self, window: HWND) {
        if !self.fade.is_animating() {
            self.stop(window);
            return;
        }
        if self.clock.is_running() {
            return;
        }
        self.clock.start();
        unsafe {
            SetTimer(Some(window), self.timer_id, TICK_MS, None);
        }
    }
}

impl<K: Copy + PartialEq> Default for WindowHoverFade<K> {
    /// タイマー ID 1（バー類は他にタイマーを張っていないコントロールが多い）。
    fn default() -> Self {
        Self::new(1)
    }
}

fn invalidate(window: HWND) {
    if window.is_invalid() {
        return;
    }
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ダミーウィンドウ（`HWND(NULL)`）では `SetTimer` を呼べない。単体テストが状態だけを
    /// 組み立てられるよう、この場合はフェードせず即時で終端に落ちる。
    #[test]
    fn a_dummy_window_settles_immediately_instead_of_arming_a_timer() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        assert!(fade.set_target(HWND::default(), Some(2), false));
        assert_eq!(fade.alpha(2), 1.0);
        assert_eq!(fade.target(), Some(2));
        assert!(!fade.clock.is_running(), "タイマーを張っていないこと");
    }

    #[test]
    fn re_targeting_the_same_key_needs_no_repaint() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        assert!(fade.set_target(HWND::default(), Some(2), false));
        assert!(!fade.set_target(HWND::default(), Some(2), false));
    }

    #[test]
    fn clear_drops_the_hover() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        fade.set_target(HWND::default(), Some(2), false);
        fade.clear();
        assert_eq!(fade.target(), None);
        assert_eq!(fade.alpha(2), 0.0);
    }
}
