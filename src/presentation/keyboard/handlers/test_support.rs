//! キーボードハンドラ群（#895）のテスト共有ヘルパ。
//!
//! 各 [`KeyHandler`](super::KeyHandler) 実装は「キー 1 打を消費したか（戻り値 `bool`）」と
//! 「メインウィンドウへ何を送ったか（[`KeyboardStateProvider::send_message`]）」の 2 つで
//! 観測できる。ここには全ハンドラのテストで共通に要る記録型プロバイダと `MSG` 組み立てを置き、
//! 個々のファイルは自分の関心軸（どの chord がどう振り分けられるか）の表だけを持つ。
//!
//! [`key_event_filter`](crate::presentation::key_event_filter) のテストも同じモックを使う
//! （かつては同型のモックを私有で持っていた）。

#![allow(dead_code)]

use super::KeyboardStateProvider;
use crate::presentation::windows::main_window::app_message::{AppMessage, WM_APP_DISPATCH};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_COMMAND, WM_KEYDOWN};

/// テスト用の非 NULL な擬似 HWND。`id` が異なれば別ウィンドウとして扱われる（実体は無い）。
pub(crate) fn test_hwnd(id: usize) -> HWND {
    HWND(null_mut::<c_void>().wrapping_add(id))
}

/// `WM_KEYDOWN` の `MSG` を組み立てる。`wParam` に仮想キーコードを載せる
/// （ハンドラは転送時に引数の `vkey` ではなく `message.wParam` を読む）。
pub(crate) fn key_msg(hwnd: HWND, vkey: u16) -> MSG {
    MSG {
        hwnd,
        message: WM_KEYDOWN,
        wParam: WPARAM(vkey as usize),
        lParam: LPARAM(0),
        time: 0,
        pt: Default::default(),
    }
}

/// ハンドラがメインウィンドウへ送ったメッセージ 1 件（デコード済み）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    /// [`send_key_event_via`](crate::presentation::windows::main_window::app_message::send_key_event_via)
    /// が送る `WM_APP_DISPATCH` + [`AppMessage::KeyEvent`]。載っている仮想キーコードを持つ。
    KeyEvent(u16),
    /// `WM_COMMAND`。`WPARAM` の Command ID（`IDM_*`）を持つ。
    Command(usize),
    /// 上記以外のメッセージ（メッセージ ID のみ）。
    Other(u32),
}

/// 記録されたままの生メッセージ。`WM_APP_DISPATCH` の `LPARAM` は
/// `Box::into_raw(Box<AppMessage>)` の生ポインタなので、回収は [`Inner::drain`] に一本化する。
///
/// 宛先 `HWND` は保持しない。各ハンドラは構築時に受け取った `main_hwnd` へしか送らないため、
/// 記録しても検証力が増えない。
struct RawMessage {
    msg: u32,
    wparam: usize,
    lparam: isize,
}

#[derive(Default)]
struct Inner {
    focus: Mutex<isize>,
    key_states: Mutex<HashMap<i32, i16>>,
    /// 子 → 親。
    parents: Mutex<HashMap<isize, isize>>,
    /// 親 → 子の列（`is_child` 用）。
    children: Mutex<HashMap<isize, Vec<isize>>>,
    window_long_ptrs: Mutex<HashMap<(isize, i32), isize>>,
    sent: Mutex<Vec<RawMessage>>,
    /// [`KeyboardStateProvider::def_window_proc`] へ渡されたメッセージ ID の列（#1037）。
    /// `sent` とは別に持つ（メインウィンドウへの送信ではなく、既定処理への委譲のため）。
    def_window_procs: Mutex<Vec<u32>>,
}

impl Inner {
    /// 記録を空にし、`WM_APP_DISPATCH` に載った `Box<AppMessage>` を回収しながらデコードする。
    /// 搬送 1 件につきちょうど 1 回だけ `Box::from_raw` するため、回収はこの関数に集約する。
    fn drain(&self) -> Vec<Sent> {
        // Drop からも呼ぶため、ロック汚染で二重 panic（＝abort）にならないようにする。
        // abort するとアサート失敗の本当の原因が見えなくなる。
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Vec<RawMessage> = std::mem::take(&mut *sent);
        drop(sent);
        raw.into_iter()
            .map(|m| {
                if m.msg == WM_APP_DISPATCH {
                    // 送信側が Box::into_raw で載せたポインタ。ここで所有権を回収して解放する。
                    let app = unsafe { *Box::from_raw(m.lparam as *mut AppMessage) };
                    match app {
                        AppMessage::KeyEvent { vkey } => Sent::KeyEvent(vkey),
                        _ => Sent::Other(m.msg),
                    }
                } else if m.msg == WM_COMMAND {
                    Sent::Command(m.wparam)
                } else {
                    Sent::Other(m.msg)
                }
            })
            .collect()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // 検査されなかった記録も、載っている Box を解放してから捨てる（テストのリーク防止）。
        let _ = self.drain();
    }
}

/// [`KeyboardStateProvider`] の記録型モック。
///
/// `Clone` は内部状態を**共有**する（`MockDriveBar` / `MockAddressBar` と同じ流儀）。
/// `Box<dyn KeyboardStateProvider>` へ入れた後は中を覗けないので、差し込む前に観測用の
/// クローンを取っておく。
#[derive(Clone, Default)]
pub(crate) struct RecordingProvider {
    inner: Arc<Inner>,
}

impl RecordingProvider {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_focus(&self, hwnd: HWND) {
        *self.inner.focus.lock().unwrap() = hwnd.0 as isize;
    }

    pub(crate) fn set_key_state(&self, vkey: i32, state: i16) {
        self.inner.key_states.lock().unwrap().insert(vkey, state);
    }

    /// `Shift` を押下状態にする（`get_key_state` が負を返す）。
    pub(crate) fn press_shift(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
        self.set_key_state(VK_SHIFT.0 as i32, -1);
    }

    /// `Ctrl` を押下状態にする。
    pub(crate) fn press_ctrl(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
        self.set_key_state(VK_CONTROL.0 as i32, -1);
    }

    pub(crate) fn set_parent(&self, child: HWND, parent: HWND) {
        self.inner
            .parents
            .lock()
            .unwrap()
            .insert(child.0 as isize, parent.0 as isize);
        self.inner
            .children
            .lock()
            .unwrap()
            .entry(parent.0 as isize)
            .or_default()
            .push(child.0 as isize);
    }

    pub(crate) fn set_window_long_ptr(&self, hwnd: HWND, index: i32, value: isize) {
        self.inner
            .window_long_ptrs
            .lock()
            .unwrap()
            .insert((hwnd.0 as isize, index), value);
    }

    /// 記録を取り出して空にする。2 度目の呼び出しは空を返す。
    pub(crate) fn take_sent(&self) -> Vec<Sent> {
        self.inner.drain()
    }

    /// 既定処理へ委譲されたメッセージ ID の列を取り出して空にする（#1037）。
    pub(crate) fn take_def_window_procs(&self) -> Vec<u32> {
        std::mem::take(&mut *self.inner.def_window_procs.lock().unwrap())
    }
}

impl KeyboardStateProvider for RecordingProvider {
    fn get_focus(&self) -> HWND {
        HWND(*self.inner.focus.lock().unwrap() as *mut c_void)
    }

    fn get_key_state(&self, vkey: i32) -> i16 {
        *self
            .inner
            .key_states
            .lock()
            .unwrap()
            .get(&vkey)
            .unwrap_or(&0)
    }

    fn is_child(&self, parent: HWND, child: HWND) -> bool {
        self.inner
            .children
            .lock()
            .unwrap()
            .get(&(parent.0 as isize))
            .is_some_and(|c| c.contains(&(child.0 as isize)))
    }

    fn get_parent(&self, hwnd: HWND) -> HWND {
        let parent = self
            .inner
            .parents
            .lock()
            .unwrap()
            .get(&(hwnd.0 as isize))
            .copied()
            .unwrap_or(0);
        HWND(parent as *mut c_void)
    }

    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
        self.inner
            .window_long_ptrs
            .lock()
            .unwrap()
            .get(&(hwnd.0 as isize, index))
            .copied()
            .unwrap_or(0)
    }

    fn send_message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        self.inner.sent.lock().unwrap().push(RawMessage {
            msg,
            wparam: wparam.0,
            lparam: lparam.0,
        });
        LRESULT(0)
    }

    fn def_window_proc(&self, _hwnd: HWND, msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> LRESULT {
        self.inner.def_window_procs.lock().unwrap().push(msg);
        LRESULT(0)
    }
}

/// キー 1 打をハンドラへ通した結果。全ハンドラ共通の判定軸。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 消費せず、コントロールの既定処理へ素通しする（`handle` が `false`）。
    PassThrough,
    /// 消費し、メインウィンドウへ `KeyEvent(vkey)` を転送する。
    Forward(u16),
    /// 消費し、メインウィンドウへ `WM_COMMAND(id)` を送る。
    Command(usize),
    /// 消費するが何も送らない（握り潰し）。
    Swallow,
}

/// `handle` の戻り値と送信記録から [`Outcome`] を組み立てる。
pub(crate) fn outcome_of(consumed: bool, sent: Vec<Sent>) -> Outcome {
    match (consumed, sent.as_slice()) {
        (false, []) => Outcome::PassThrough,
        (true, []) => Outcome::Swallow,
        (true, [Sent::KeyEvent(vkey)]) => Outcome::Forward(*vkey),
        (true, [Sent::Command(id)]) => Outcome::Command(*id),
        // 素通しなのに送信した / 複数送った、は仕様外。表の期待値と必ず食い違わせて落とす。
        other => panic!("想定外の結果: consumed={:?}, sent={:?}", other.0, sent),
    }
}
