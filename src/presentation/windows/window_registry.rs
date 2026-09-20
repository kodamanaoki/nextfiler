//! 開いているトップレベルウィンドウの台帳（#798）。
//!
//! 多窓化で「どの窓へ届けるか」を決めなければならない相手が 3 つある:
//!
//! - **IPC**（第 2 インスタンスから転送された起動引数）——最後にアクティブだった窓へ。
//! - **設定変更**——全窓へ（テーマ・ペイン構成・ソートの適用は窓ローカルの仕事）。
//! - **トークン更新タイマー**——1 つの窓だけが叩く。窓ごとに叩くと同じ refresh token で
//!   同時に更新し、使い捨ての refresh token を持つサービス（Box）で片方が invalid_grant になる。
//!
//! それと **プロセスの終わり**。`PostQuitMessage` は最後の窓が壊れたときだけ呼ぶ。
//! **セッション終了**（`WM_ENDSESSION`）は窓を壊さずプロセスごと終わるので、primary が受けた
//! ときに台帳の全窓を [`Registry::end_session_save_order`] の順で保存する（#2194）。
//!
//! 台帳の中身は [`Registry`]（Win32 非依存）で、順序の規約はそこに書いてある。静的な実体は
//! このモジュールの関数からしか触らず、`WM_NCCREATE` / `WM_ACTIVATE` / `WM_DESTROY`
//! （`main_window/lifecycle.rs`）が出入りを記録する。

use std::sync::{Mutex, PoisonError};
use windows::Win32::Foundation::HWND;

use super::main_window::app_message::{AppMessage, post_app_message};

/// 台帳の 1 行。`hwnd` は `isize` で持つ（`HWND` は `Send` でないため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    hwnd: isize,
    /// 登録順の通し番号。**小さいほど古い**。primary（最古の生存窓）の判定に使う。
    seq: u64,
}

/// Win32 非依存の台帳本体。
///
/// `order` は**アクティブ化の新しい順**（先頭が最後にアクティブだった窓）。登録は先頭へ、
/// `touch` は先頭へ移す。primary は `seq` 最小＝最初に建った生存窓で、閉じたら次に古い窓が
/// 引き継ぐ（トークン更新タイマーは全窓が張っているので、引き継ぎに配線は要らない）。
#[derive(Debug, Default)]
pub struct Registry {
    order: Vec<Entry>,
    next_seq: u64,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 窓を登録し、最新のアクティブ窓として先頭に置く。二重登録は無視する。
    pub fn register(&mut self, hwnd: isize) {
        if self.order.iter().any(|e| e.hwnd == hwnd) {
            return;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.order.insert(0, Entry { hwnd, seq });
    }

    /// 窓がアクティブになった。先頭へ移す。未登録なら何もしない。
    pub fn touch(&mut self, hwnd: isize) {
        if let Some(pos) = self.order.iter().position(|e| e.hwnd == hwnd)
            && pos != 0
        {
            let entry = self.order.remove(pos);
            self.order.insert(0, entry);
        }
    }

    /// 窓を外し、残りの窓数を返す。
    pub fn unregister(&mut self, hwnd: isize) -> usize {
        self.order.retain(|e| e.hwnd != hwnd);
        self.order.len()
    }

    /// 最後にアクティブだった窓。
    pub fn most_recent(&self) -> Option<isize> {
        self.order.first().map(|e| e.hwnd)
    }

    /// 最初に建った生存窓か。
    pub fn is_primary(&self, hwnd: isize) -> bool {
        self.primary() == Some(hwnd)
    }

    pub fn contains(&self, hwnd: isize) -> bool {
        self.order.iter().any(|e| e.hwnd == hwnd)
    }

    /// 最初に建った生存窓（primary）。
    pub fn primary(&self) -> Option<isize> {
        self.order.iter().min_by_key(|e| e.seq).map(|e| e.hwnd)
    }

    /// `preferred` が生きていればそれ、閉じていれば**そのとき primary になっている窓**。
    ///
    /// トークン更新の完了通知の宛先。更新を始めた窓（primary）が閉じていたら、最後に
    /// アクティブだった窓ではなく昇格した primary へ届ける——失敗処理はその窓のタイマーを
    /// 止めるので、primary 以外へ届けると昇格した窓のタイマーが残って失敗した更新を
    /// 試行し続ける（レビュー #2094）。
    pub fn alive_or_primary(&self, preferred: isize) -> Option<isize> {
        if self.contains(preferred) {
            Some(preferred)
        } else {
            self.primary()
        }
    }

    /// 全窓（アクティブ化の新しい順）。
    pub fn all(&self) -> Vec<isize> {
        self.order.iter().map(|e| e.hwnd).collect()
    }

    /// セッション終了（`WM_ENDSESSION`）で config を保存する順（#2194）。
    ///
    /// `save_config` は読んで重ねて書くので、**後に書いた窓が `[window]` を決める**。
    /// 「最後に閉じた窓が次回起動の既定」（#798）に合わせ、最後にアクティブだった窓
    /// （[`most_recent`](Self::most_recent)）を**末尾**に置く＝ [`all`](Self::all) の逆順。
    /// `WM_ENDSESSION` はどの窓にも届くが、この順で全窓を書くのは primary が受けた 1 回だけ
    /// （`main_window/lifecycle.rs`）。OS が窓へ届ける順に既定が左右されない。
    pub fn end_session_save_order(&self) -> Vec<isize> {
        self.order.iter().rev().map(|e| e.hwnd).collect()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    order: Vec::new(),
    next_seq: 0,
});

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    // 台帳は Vec 1 本で、途中で panic しうる処理を挟まない。毒化していても中身は健全なので
    // そのまま使う（ここで panic すると `WM_DESTROY` が quit を投げられなくなる）。
    let mut guard = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut guard)
}

fn raw(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut std::ffi::c_void)
}

/// `WM_NCCREATE` で呼ぶ。
pub fn register(hwnd: HWND) {
    with(|r| r.register(raw(hwnd)));
}

/// `WM_ACTIVATE`（`WA_ACTIVE` / `WA_CLICKACTIVE`）で呼ぶ。
pub fn touch(hwnd: HWND) {
    with(|r| r.touch(raw(hwnd)));
}

/// `WM_DESTROY` で呼ぶ。残りの窓数を返す——0 なら呼び出し側が `PostQuitMessage` する。
pub fn unregister(hwnd: HWND) -> usize {
    with(|r| r.unregister(raw(hwnd)))
}

/// 最後にアクティブだった窓。IPC の宛先。
pub fn most_recent() -> Option<HWND> {
    with(|r| r.most_recent()).map(hwnd_of)
}

/// 最初に建った生存窓か。トークン更新タイマーの担い手判定。
pub fn is_primary(hwnd: HWND) -> bool {
    with(|r| r.is_primary(raw(hwnd)))
}

/// `preferred` が生きていればそれ、閉じていれば昇格した primary。トークン更新の背景
/// スレッドが完了通知の宛先を**完了時に**引き直すのに使う（投入時の HWND を固定すると、
/// その窓だけを閉じたときに通知が捨てられる）。窓が 1 枚も無ければ `None`。
pub fn alive_or_primary(preferred: HWND) -> Option<HWND> {
    with(|r| r.alive_or_primary(raw(preferred))).map(hwnd_of)
}

/// 台帳に載っている主窓か。メッセージループがキーフィルターの宛先を決めるのに使う。
pub fn contains(hwnd: HWND) -> bool {
    with(|r| r.contains(raw(hwnd)))
}

/// 全窓（アクティブ化の新しい順）。
pub fn all() -> Vec<HWND> {
    with(|r| r.all()).into_iter().map(hwnd_of).collect()
}

/// セッション終了で config を保存する順（最後にアクティブだった窓が末尾）。
/// `main_window/lifecycle.rs` の `WM_ENDSESSION` が使う（#2194）。
pub fn end_session_save_order() -> Vec<HWND> {
    with(|r| r.end_session_save_order())
        .into_iter()
        .map(hwnd_of)
        .collect()
}

pub fn count() -> usize {
    with(|r| r.len())
}

/// 全窓へ同じ `AppMessage` を投函する。`AppMessage` は `Clone` でないので生成器を受け取る。
pub fn broadcast(make: impl Fn() -> AppMessage) {
    for hwnd in all() {
        post_app_message(hwnd, make());
    }
}

#[cfg(test)]
mod tests {
    use super::Registry;

    #[test]
    fn most_recent_is_none_when_empty() {
        let r = Registry::new();
        assert_eq!(r.most_recent(), None);
        assert!(r.is_empty());
        assert!(!r.is_primary(1));
    }

    /// 登録は先頭へ、`touch` は先頭へ移す。IPC の宛先は「最後にアクティブだった窓」なので、
    /// ここが崩れると転送された引数が裏の窓へ開く。
    #[test]
    fn touch_moves_to_front() {
        let mut r = Registry::new();
        r.register(1);
        r.register(2);
        assert_eq!(r.most_recent(), Some(2), "新しく建った窓が先頭");
        r.touch(1);
        assert_eq!(r.most_recent(), Some(1));
        assert_eq!(r.all(), vec![1, 2]);
        // 二重登録は順序を変えない。
        r.register(2);
        assert_eq!(r.all(), vec![1, 2]);
        // 未登録の touch は何もしない。
        r.touch(9);
        assert_eq!(r.all(), vec![1, 2]);
    }

    /// 完了通知の宛先: 元の窓が生きていればそれ、閉じていれば**昇格した primary**。
    /// 最後にアクティブだった窓へ倒すと、3 窓以上で失敗処理が primary でない窓のタイマーを
    /// 止め、昇格した primary のタイマーが残る（レビュー #2094）。
    #[test]
    fn alive_or_primary_falls_back_to_the_promoted_primary() {
        let mut r = Registry::new();
        r.register(1); // primary
        r.register(2); // 次に古い
        r.register(3);
        r.touch(3); // 最後にアクティブなのは 3
        assert_eq!(r.alive_or_primary(1), Some(1), "生きていれば元の窓");
        r.unregister(1);
        assert_eq!(r.primary(), Some(2));
        assert_eq!(
            r.alive_or_primary(1),
            Some(2),
            "閉じていれば昇格した primary（最後にアクティブな 3 ではない）"
        );
        r.unregister(2);
        assert_eq!(r.alive_or_primary(1), Some(3));
        r.unregister(3);
        assert_eq!(r.alive_or_primary(1), None);
    }

    /// セッション終了の保存順は**最後にアクティブだった窓が末尾**（#2194）。`save_config` は
    /// 後に書いた窓が `[window]` を決めるので、`all()` をそのまま返すと IPC の宛先（先頭）が
    /// 最初に書かれ、最後にアクティブになってから最も時間が経った窓の配置とタブ列が次回起動の
    /// 既定になる。
    #[test]
    fn end_session_save_order_writes_the_most_recent_window_last() {
        let mut r = Registry::new();
        assert!(r.end_session_save_order().is_empty(), "窓が無ければ空");
        r.register(1);
        r.register(2);
        r.register(3);
        r.touch(2);
        assert_eq!(
            r.all(),
            vec![2, 3, 1],
            "前提: 先頭が最後にアクティブだった窓"
        );
        assert_eq!(r.end_session_save_order(), vec![1, 3, 2]);
        assert_eq!(
            r.end_session_save_order().last().copied(),
            r.most_recent(),
            "末尾は most_recent"
        );
        // 閉じた窓は残らず、末尾は昇格した most_recent に追従する。
        r.unregister(2);
        assert_eq!(r.end_session_save_order(), vec![1, 3]);
        assert_eq!(r.end_session_save_order().last().copied(), r.most_recent());
        // 隠れている窓（トレイ格納中）も台帳にある限り含まれる——台帳は表示状態を持たない。
        let mut sorted = r.end_session_save_order();
        sorted.sort_unstable();
        let mut all = r.all();
        all.sort_unstable();
        assert_eq!(sorted, all, "全窓を 1 回ずつ");
    }

    /// primary は最初に建った生存窓。閉じたら次に古い窓が引き継ぐ——トークン更新タイマーの
    /// 担い手が消えると、primary だった窓を閉じた後にトークンが期限切れになる。
    #[test]
    fn unregister_returns_remaining_and_promotes_primary() {
        let mut r = Registry::new();
        r.register(1);
        r.register(2);
        r.register(3);
        r.touch(3);
        assert!(r.is_primary(1));
        assert!(!r.is_primary(3), "最後にアクティブでも primary ではない");

        assert_eq!(r.unregister(1), 2);
        assert!(r.is_primary(2), "次に古い窓が引き継ぐ");
        assert!(r.contains(2));
        assert!(!r.contains(1));

        assert_eq!(r.unregister(3), 1);
        assert_eq!(r.unregister(2), 0, "残 0 で呼び出し側が quit する");
        assert_eq!(r.most_recent(), None);
        // 外した後に建て直しても seq は再利用されない（古い窓と混同しない）。
        r.register(1);
        assert!(r.is_primary(1));
    }
}
