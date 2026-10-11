//! 自前ポップアップメニューのモーダルループ（#853）。
//!
//! `TrackPopupMenu` が OS の中で回していたループを持ち直す部分。開いているポップアップを
//! 親から子へ積んだ [`Session::levels`] として持ち、入力を「どの階層のどの項目か」へ翻訳する。
//!
//! # なぜメッセージを配らずにここで処理するのか
//!
//! ポップアップは `WS_EX_NOACTIVATE` でフォーカスを奪わない（標準メニューと同じ）。つまり
//! キーボードメッセージの宛先は呼び出し元のビューのままで、素直に `DispatchMessage` すると
//! ↑↓ が一覧のカーソル移動として食われ、アプリのキーフィルター（#838）やアクセラレータにも
//! 横取りされる。**キーとマウスはループの中で直接解釈し、配らない**。
//!
//! マウスはルートのポップアップへ `SetCapture` して集める。捕捉が誰かに奪われたら（別ウィンドウの
//! `SetCapture`・`WM_CANCELMODE` 相当）、メニューを閉じる方へ倒す。

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PtInRect,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetWindowRect, HMENU, KillTimer, MSG, PostQuitMessage, SetTimer,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TRACK_POPUP_MENU_FLAGS, TrackPopupMenu, TranslateMessage, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

use std::collections::HashMap;

use super::layout::{self, Hit};
use super::window::{self, RenderItem};
use super::{LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind};

/// サブメニューを hover で開くまでの猶予（ミリ秒）。標準メニューと同じく、項目の上を
/// 通り過ぎただけで開かないための間。
const SUBMENU_DELAY_MS: u32 = 300;
/// スクロール矢印を hover しているときの送り間隔（ミリ秒）。
const SCROLL_INTERVAL_MS: u32 = 60;

const TIMER_SUBMENU: usize = 1;
const TIMER_SCROLL: usize = 2;

/// 開いているポップアップ 1 枚。
///
/// 位置と大きさは `GetWindowRect` で都度読む（ウィンドウが唯一の真値。ここへ写しを置くと
/// スクロールや再配置で食い違う）。
struct Level {
    hwnd: HWND,
    /// ルートからこの階層に至る項目インデックスの列。ルートは空。
    path: Vec<usize>,
}

/// メニュー表示中の状態。
struct Session<'a> {
    root: &'a [PopupItem],
    /// 遅延サブメニュー（#1359）の供給側。遅延項目を持たないメニューでは `None`。
    lazy: Option<&'a dyn LazySubmenuSource>,
    /// 遅延サブメニューの、**開いたときに引いた中身**（key → 項目）。
    ///
    /// 階層の経路（[`Level::path`]）は表示順インデックスの列なので、遅延項目の下を辿るには
    /// 中身の実体がどこかに要る。供給側の中身は取得の完了で変わるため、開くたびと完了の通知の
    /// たびにここを引き直す——**開いている階層の窓と、ここの写しが常に同じ版**になるように。
    materialized: HashMap<usize, Vec<PopupItem>>,
    style: MenuPopupStyle,
    owner: HWND,
    /// 親から子の順に積んだポップアップ。先頭がルートで、少なくとも 1 枚ある。
    levels: Vec<Level>,
    /// 選ばれたコマンド id。0 は「何も選ばれなかった」。
    result: usize,
    /// ループを抜けるか。
    finished: bool,
    /// スクロール矢印を hover 中の (階層, 1 回あたりの送り量)。
    scrolling: Option<(usize, i32)>,
}

/// ポップアップを出して、選ばれたコマンド id を返す。
///
/// `exclude` は覆ってはいけない画面矩形（[`layout::place_root`] 参照、#2558）。
///
/// # Safety
///
/// UI スレッドから、有効な `owner` を渡して呼ぶこと。
pub(crate) unsafe fn run(
    items: &[PopupItem],
    style: MenuPopupStyle,
    owner: HWND,
    anchor: (i32, i32),
    exclude: Option<RECT>,
    lazy: Option<&dyn LazySubmenuSource>,
) -> Option<usize> {
    if items.is_empty() {
        return Some(0);
    }
    let work = work_area(POINT {
        x: anchor.0,
        y: anchor.1,
    });
    let max_height = layout::root_max_height(work, exclude);
    let (hwnd, width, height) =
        unsafe { window::create(owner, render_items(items), style, max_height) }?;
    let (x, y) = layout::place_root(anchor, (width, height), work, exclude);
    unsafe { window::show_at(hwnd, x, y, width, height) };

    let mut session = Session {
        root: items,
        lazy,
        materialized: HashMap::new(),
        style,
        owner,
        levels: vec![Level {
            hwnd,
            path: Vec::new(),
        }],
        result: 0,
        finished: false,
        scrolling: None,
    };
    unsafe { session.pump() };
    Some(session.result)
}

impl Session<'_> {
    /// ルートのポップアップ（捕捉とタイマーの宛先）。
    fn root_hwnd(&self) -> HWND {
        self.levels[0].hwnd
    }

    /// 一番手前のポップアップの階層番号。
    fn top(&self) -> usize {
        self.levels.len() - 1
    }

    /// モーダルループ。
    ///
    /// # Safety
    /// UI スレッドから 1 回だけ呼ぶこと。
    unsafe fn pump(&mut self) {
        let root = self.root_hwnd();
        unsafe {
            SetCapture(root);
            let mut msg = MSG::default();
            while !self.finished {
                let got = GetMessageW(&mut msg, None, 0, 0);
                if got.0 <= 0 {
                    // WM_QUIT（0）または失敗（-1）。終了要求は握り潰さず投げ直す。
                    if got.0 == 0 {
                        PostQuitMessage(msg.wParam.0 as i32);
                    }
                    break;
                }
                if !self.handle(&msg) {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                // 捕捉を奪われた（別ウィンドウの SetCapture・ドラッグ開始など）ら閉じる。
                // `WM_CAPTURECHANGED` は WndProc へ SendMessage されるためこのループには
                // 現れない。毎回 1 回の API 呼び出しで見るほうが取りこぼしが無い。
                if !self.finished && GetCapture() != root {
                    self.cancel();
                }
            }
            let _ = KillTimer(Some(root), TIMER_SUBMENU);
            let _ = KillTimer(Some(root), TIMER_SCROLL);
            // **自分が持っているときだけ**手放す。`ReleaseCapture` はスレッドの現在の捕捉を
            // 解くので、上の「奪われたら閉じる」経路で無条件に呼ぶと、**奪った側**の捕捉まで
            // 解いてしまう（始まったばかりのドラッグが捕捉なしで宙に浮く）。捕捉を失った側は
            // 自分の状態を畳むだけでよい。
            if GetCapture() == root {
                let _ = ReleaseCapture();
            }
            while let Some(level) = self.levels.pop() {
                window::destroy(level.hwnd);
            }
        }
    }

    /// メッセージをメニューの操作として解釈する。消費したら `true`。
    ///
    /// # Safety
    /// [`pump`](Self::pump) の中からのみ呼ぶこと。
    unsafe fn handle(&mut self, msg: &MSG) -> bool {
        unsafe {
            match msg.message {
                WM_MOUSEMOVE => {
                    self.on_mouse_move(msg.pt);
                    true
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                    // 外側の押下で閉じる。内側は離したときに実行する（標準メニューと同じ）。
                    // 外側の**離し**では閉じない（`release_target`、#2556）。
                    // 標準メニューと違い、閉じた押下は下のウィンドウへ通さない（消費する）。
                    if self.level_at(msg.pt).is_none() {
                        self.cancel();
                    }
                    true
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    self.on_button_up(msg.pt);
                    true
                }
                WM_MOUSEWHEEL => {
                    let delta = ((msg.wParam.0 >> 16) & 0xFFFF) as u16 as i16;
                    self.on_wheel(msg.pt, delta);
                    true
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    // **送りのキーでなければ `WM_CHAR` へ翻訳する**（#1410）。`WM_CHAR` を作るのは
                    // `TranslateMessage` だけなので、ここを通さないと下の `WM_CHAR` アーム＝
                    // アクセラレータ（`layout::find_by_mnemonic`）へ**一生届かない**。実際 #1410 の
                    // 実機検証まで、自前ポップアップの文字キーは仕様に書いてあるのに 1 度も
                    // 効いていなかった（↑↓ + Enter は `on_key` で完結するので露見しなかった）。
                    //
                    // 翻訳するのを「`on_key` が使わなかったキー」だけに絞るのは、Enter / Space が
                    // 実行で階層を畳んだ後に `WM_CHAR` を**キューへ置き去る**のを避けるため
                    // （置き去った分はループを抜けた後に下のビューへ配送される）。
                    if !self.on_key(msg.wParam.0 as u16) {
                        let _ = TranslateMessage(msg);
                    }
                    true
                }
                WM_CHAR => {
                    self.on_char(msg.wParam.0 as u32);
                    true
                }
                // 対になるメッセージも配らない（配ると下のビューへ半端な入力が漏れる）。
                WM_KEYUP | WM_SYSKEYUP | WM_SYSCHAR | WM_DEADCHAR => true,
                WM_TIMER if msg.hwnd == self.root_hwnd() => {
                    self.on_timer(msg.wParam.0);
                    true
                }
                // 遅延サブメニュー（#1359）の中身が揃った。宛先はルートに限る（供給側へ渡した
                // `notify`）。番号だけで受けると、他所から同じ番号が来たときに誤作動する。
                window::WM_POPUP_LAZY_READY if msg.hwnd == self.root_hwnd() => {
                    self.on_lazy_ready(msg.wParam.0);
                    true
                }
                // 支援技術からの既定アクション（`accessible::do_default_action`）。宛先の
                // HWND がこのメニューの階層のときだけ受ける。
                window::WM_POPUP_INVOKE => {
                    if let Some(level) = self.levels.iter().position(|level| level.hwnd == msg.hwnd)
                    {
                        self.activate(level, msg.wParam.0);
                    }
                    true
                }
                _ => false,
            }
        }
    }

    // ------------------------------------------------------------
    // マウス
    // ------------------------------------------------------------

    /// `pt`（スクリーン座標）がどの階層の上にあるか。手前の階層を優先する。
    fn level_at(&self, pt: POINT) -> Option<usize> {
        for (index, level) in self.levels.iter().enumerate().rev() {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(level.hwnd, &mut rect) }.is_ok()
                && unsafe { PtInRect(&rect, pt) }.as_bool()
            {
                return Some(index);
            }
        }
        None
    }

    /// `level` のクライアント座標に直したうえでヒットテストする。
    fn hit(&self, level: usize, pt: POINT) -> Hit {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return Hit::None;
        };
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.is_err() {
            return Hit::None;
        }
        layout::hit_test(
            &state.layout,
            state.metrics,
            pt.y - rect.top,
            state.scroll.get(),
        )
    }

    unsafe fn on_mouse_move(&mut self, pt: POINT) {
        let Some(level) = self.level_at(pt) else {
            // ポップアップの外。選択は保ったまま（標準メニューも外へ出ただけでは消さない）。
            self.stop_scrolling();
            return;
        };
        match self.hit(level, pt) {
            Hit::Item(index) => {
                self.stop_scrolling();
                let selectable = self
                    .items_at(level)
                    .and_then(|items| items.get(index))
                    .is_some_and(|item| item.selectable());
                self.select(level, selectable.then_some(index));

                // この項目の下に開いている子は畳む（別の項目へ移ったとき）。
                let child_is_mine = self
                    .levels
                    .get(level + 1)
                    .is_some_and(|child| child.path.last() == Some(&index));
                if !child_is_mine {
                    self.close_below(level);
                }
                unsafe {
                    let _ = KillTimer(Some(self.root_hwnd()), TIMER_SUBMENU);
                    if selectable
                        && !child_is_mine
                        && self
                            .items_at(level)
                            .and_then(|items| items.get(index))
                            .is_some_and(|item| item.has_submenu())
                    {
                        SetTimer(
                            Some(self.root_hwnd()),
                            TIMER_SUBMENU,
                            SUBMENU_DELAY_MS,
                            None,
                        );
                    }
                }
            }
            Hit::ScrollUp | Hit::ScrollDown => {
                let step = if matches!(self.hit(level, pt), Hit::ScrollUp) {
                    -1
                } else {
                    1
                };
                let amount = unsafe { window::state_of(self.levels[level].hwnd) }
                    .map_or(0, |s| s.metrics.item_height)
                    * step;
                if self.scrolling != Some((level, amount)) {
                    self.scrolling = Some((level, amount));
                    unsafe {
                        SetTimer(
                            Some(self.root_hwnd()),
                            TIMER_SCROLL,
                            SCROLL_INTERVAL_MS,
                            None,
                        );
                    }
                }
                self.select(level, None);
            }
            Hit::None => {
                self.stop_scrolling();
                self.select(level, None);
            }
        }
    }

    /// ボタンを離した。項目の上なら実行し、それ以外（ポップアップの外を含む）は何もしない
    /// （[`release_target`]）。
    unsafe fn on_button_up(&mut self, pt: POINT) {
        let over = self.level_at(pt).map(|level| (level, self.hit(level, pt)));
        if let Some((level, index)) = release_target(over) {
            unsafe { self.activate(level, index) };
        }
    }

    unsafe fn on_wheel(&mut self, pt: POINT, delta: i16) {
        let Some(level) = self.level_at(pt).or_else(|| Some(self.top())) else {
            return;
        };
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        if !state.layout.scrollable {
            return;
        }
        // 1 ノッチ（120）で 3 段送る。
        let step = -(delta as i32) / 120 * state.metrics.item_height * 3;
        self.scroll_by(level, step);
    }

    // ------------------------------------------------------------
    // キーボード
    // ------------------------------------------------------------

    /// 送りのキーを処理する。**このメニューの操作として使ったら `true`**。
    ///
    /// 戻り値は「アクセラレータへ回してよいか」の判断に使う（[`handle`](Self::handle)）。
    /// 使わなかったキーだけが `TranslateMessage` を通って `WM_CHAR` になる。
    /// **実際に動いたかではなく、この帯のキーかどうかで返す**——サブメニューを持たない項目での
    /// `→` は何も起こさないが、文字として読み直してよいキーではない。
    unsafe fn on_key(&mut self, vk: u16) -> bool {
        let level = self.top();
        match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk) {
            VK_ESCAPE => {
                if level == 0 {
                    self.cancel();
                } else {
                    self.close_below(level - 1);
                }
                true
            }
            VK_UP | VK_DOWN => {
                let forward = vk == VK_DOWN.0;
                let flags = self.selectable_flags(level);
                let current = self.selected(level);
                if let Some(next) = layout::step_selection(&flags, current, forward) {
                    self.select_by_keyboard(level, next);
                }
                true
            }
            VK_HOME | VK_END => {
                let flags = self.selectable_flags(level);
                if let Some(next) = layout::edge_selection(&flags, vk == VK_HOME.0) {
                    self.select_by_keyboard(level, next);
                }
                true
            }
            VK_LEFT => {
                if level > 0 {
                    self.close_below(level - 1);
                }
                true
            }
            VK_RIGHT => {
                if let Some(index) = self.selected(level)
                    && self
                        .items_at(level)
                        .and_then(|items| items.get(index))
                        .is_some_and(|item| item.has_submenu())
                {
                    unsafe { self.activate(level, index) };
                }
                true
            }
            VK_RETURN | VK_SPACE => {
                if let Some(index) = self.selected(level) {
                    unsafe { self.activate(level, index) };
                }
                true
            }
            _ => false,
        }
    }

    unsafe fn on_char(&mut self, code: u32) {
        let Some(ch) = char::from_u32(code) else {
            return;
        };
        if ch.is_control() {
            return;
        }
        let level = self.top();
        let Some(items) = self.items_at(level) else {
            return;
        };
        let labels: Vec<String> = items.iter().map(|item| item.label.clone()).collect();
        let flags = self.selectable_flags(level);
        let Some(index) = layout::find_by_mnemonic(&labels, &flags, ch, self.selected(level))
        else {
            return;
        };
        // 候補が 1 つだけなら標準メニューと同じくその場で実行する。複数あるときは
        // 選択を送るだけにして、続けて同じ文字を押せば次の候補へ回る。
        let unique = layout::find_by_mnemonic(&labels, &flags, ch, Some(index)) == Some(index);
        if unique {
            unsafe { self.activate(level, index) };
        } else {
            self.select_by_keyboard(level, index);
        }
    }

    // ------------------------------------------------------------
    // タイマー
    // ------------------------------------------------------------

    unsafe fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_SUBMENU => {
                unsafe {
                    let _ = KillTimer(Some(self.root_hwnd()), TIMER_SUBMENU);
                }
                let level = self.top();
                if let Some(index) = self.selected(level)
                    && self
                        .items_at(level)
                        .and_then(|items| items.get(index))
                        .is_some_and(|item| {
                            matches!(
                                item.kind,
                                PopupItemKind::Submenu(_) | PopupItemKind::LazySubmenu { .. }
                            )
                        })
                {
                    unsafe { self.open_submenu(level, index, false) };
                }
            }
            TIMER_SCROLL => {
                if let Some((level, amount)) = self.scrolling {
                    self.scroll_by(level, amount);
                } else {
                    unsafe {
                        let _ = KillTimer(Some(self.root_hwnd()), TIMER_SCROLL);
                    }
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------
    // 状態遷移
    // ------------------------------------------------------------

    /// `level` の項目一覧。階層の経路が壊れていれば `None`。
    fn items_at(&self, level: usize) -> Option<&[PopupItem]> {
        items_of(self.root, &self.materialized, &self.levels[level].path)
    }

    /// `level` の各項目が選べるかの並び。
    fn selectable_flags(&self, level: usize) -> Vec<bool> {
        self.items_at(level)
            .map(|items| items.iter().map(|item| item.selectable()).collect())
            .unwrap_or_default()
    }

    /// `level` の現在の選択。
    fn selected(&self, level: usize) -> Option<usize> {
        unsafe { window::state_of(self.levels[level].hwnd) }.and_then(|s| s.selected.get())
    }

    /// `level` の選択を差し替えて再描画する。
    fn select(&self, level: usize, index: Option<usize>) {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        if state.selected.get() == index {
            return;
        }
        state.selected.set(index);
        unsafe {
            window::refresh(self.levels[level].hwnd);
        }
        super::accessible::notify_changes(self.levels[level].hwnd);
    }

    /// キーボードで選択を移す。開いている子は畳み、必要ならスクロールして見える位置へ送る。
    fn select_by_keyboard(&mut self, level: usize, index: usize) {
        self.close_below(level);
        if let Some(state) = unsafe { window::state_of(self.levels[level].hwnd) } {
            let next =
                layout::scroll_to_reveal(&state.layout, state.metrics, index, state.scroll.get());
            state.scroll.set(next);
        }
        self.select(level, Some(index));
    }

    /// `level` を `amount` ぶんスクロールする。
    fn scroll_by(&self, level: usize, amount: i32) {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        let next = (state.scroll.get() + amount).clamp(0, state.layout.max_scroll);
        if next == state.scroll.get() {
            return;
        }
        state.scroll.set(next);
        unsafe { window::refresh(self.levels[level].hwnd) };
    }

    fn stop_scrolling(&mut self) {
        if self.scrolling.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.root_hwnd()), TIMER_SCROLL);
            }
        }
    }

    /// `level` より深い階層を閉じる。
    fn close_below(&mut self, level: usize) {
        while self.levels.len() > level + 1 {
            let child = self
                .levels
                .pop()
                .expect("level+1 以上あることは条件が保証する");
            unsafe { window::destroy(child.hwnd) };
        }
    }

    /// 項目を実行する。コマンドなら結果を確定し、サブメニューなら開く。
    ///
    /// # Safety
    /// モーダルループの中から呼ぶこと。
    unsafe fn activate(&mut self, level: usize, index: usize) {
        let Some(item) = self.items_at(level).and_then(|items| items.get(index)) else {
            return;
        };
        if !item.selectable() {
            return;
        }
        match &item.kind {
            PopupItemKind::Command { id } => {
                self.result = *id;
                self.finished = true;
            }
            PopupItemKind::Submenu(_) | PopupItemKind::LazySubmenu { .. } => unsafe {
                self.open_submenu(level, index, true)
            },
            PopupItemKind::OsSubmenu(hmenu) => unsafe {
                self.open_os_submenu(level, index, *hmenu)
            },
            PopupItemKind::Separator => {}
        }
    }

    /// `level` の `index` のサブメニューを開く。`focus_first` ならキーボード操作として
    /// 先頭項目を選んだ状態で開く。
    ///
    /// # Safety
    /// モーダルループの中から呼ぶこと。
    unsafe fn open_submenu(&mut self, level: usize, index: usize, focus_first: bool) {
        // 既に開いているなら選択だけ整える。
        if self
            .levels
            .get(level + 1)
            .is_some_and(|child| child.path.last() == Some(&index))
        {
            if focus_first {
                self.focus_first(level + 1);
            }
            return;
        }
        self.close_below(level);

        // 遅延サブメニュー（#1359）なら、開くたびに供給側のいまの中身を引き直す（取得中なら
        // 仮の姿のまま開き、揃ったら `on_lazy_ready` が描き直す）。下の階層は上で閉じたので、
        // 写しを差し替えても開いている窓と食い違わない。
        let lazy_key = self
            .items_at(level)
            .and_then(|items| items.get(index))
            .and_then(|item| match item.kind {
                PopupItemKind::LazySubmenu { key } => Some(key),
                _ => None,
            });
        if let Some(key) = lazy_key {
            let Some(source) = self.lazy else {
                return;
            };
            source.request(key, self.root_hwnd());
            self.materialized.insert(key, source.snapshot(key));
        }

        let mut path = self.levels[level].path.clone();
        path.push(index);
        let Some(items) = items_of(self.root, &self.materialized, &path) else {
            return;
        };
        if items.is_empty() {
            return;
        }
        let Some(anchor) = self.item_screen_top(level, index) else {
            return;
        };
        let work = work_area(POINT {
            x: anchor.0,
            y: anchor.1,
        });
        let Some((hwnd, width, height)) = (unsafe {
            window::create(
                self.owner,
                render_items(items),
                self.style,
                work.bottom - work.top,
            )
        }) else {
            return;
        };
        let mut parent_rect = RECT::default();
        let _ = unsafe { GetWindowRect(self.levels[level].hwnd, &mut parent_rect) };
        let pad_y = unsafe { window::state_of(hwnd) }.map_or(0, |s| s.metrics.pad_y);
        let (x, y) = layout::place_submenu(parent_rect, anchor.1, (width, height), pad_y, work);
        unsafe { window::show_at(hwnd, x, y, width, height) };

        self.levels.push(Level { hwnd, path });
        if focus_first {
            self.focus_first(self.levels.len() - 1);
        }
    }

    /// シェルが `HMENU` へ埋めたサブメニュー（#797）を標準メニューとして開く。
    ///
    /// オーナードロー項目と遅延生成のサブメニューはメニューモーダルループが配る
    /// `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` に依存していて、自前ウィンドウでは
    /// 供給できない。Windows 11 の「その他のオプションを表示」と同じ落とし方をする。
    ///
    /// # これを開いたらメニュー全体が終わる
    ///
    /// `TrackPopupMenu` の戻り 0 は「Esc で親へ戻りたい」だけでなく、**外側クリック・オーナーの
    /// 非アクティブ化・オーナーの破棄**でも返る。呼び出し側からは区別が付かないので、0 を
    /// 「親へ戻る」と決め打つと、外側クリックで閉じたのに自前の親メニューが残って捕捉を
    /// 取り直す（しかもオーナーが破棄されていれば死んだ HWND へ `SetCapture` する）。
    /// **どの経路でもセッションごと閉じる**ほうが常に正しく、Windows 11 が「その他のオプション」で
    /// モダンメニューを畳んでしまうのとも一致する。捕捉は標準メニュー側が持って返さないので、
    /// ここで取り直さない（[`pump`](Self::pump) の後始末は自分が持つときだけ解放する）。
    ///
    /// # Safety
    /// モーダルループの中から、生きている `HMENU` を渡して呼ぶこと。
    unsafe fn open_os_submenu(&mut self, level: usize, index: usize, hmenu: HMENU) {
        let Some((x, y)) = self.item_screen_right(level, index) else {
            return;
        };
        unsafe {
            // 標準メニューは自分で捕捉を取る。先に手放しておく。
            if GetCapture() == self.root_hwnd() {
                let _ = ReleaseCapture();
            }
            let cmd = TrackPopupMenu(
                hmenu,
                TRACK_POPUP_MENU_FLAGS(
                    (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON)
                        .0,
                ),
                x,
                y,
                Some(0),
                self.owner,
                None,
            );
            self.result = cmd.0.max(0) as usize;
            self.finished = true;
        }
    }

    /// `level` の先頭の選べる項目を選ぶ。
    fn focus_first(&mut self, level: usize) {
        let flags = self.selectable_flags(level);
        if let Some(index) = layout::edge_selection(&flags, true) {
            self.select(level, Some(index));
        }
    }

    /// `level` の `index` の項目の左上（スクリーン座標）。帯の外にあるときは `None`。
    fn item_screen_top(&self, level: usize, index: usize) -> Option<(i32, i32)> {
        let state = unsafe { window::state_of(self.levels[level].hwnd) }?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.ok()?;
        let top = *state.layout.tops.get(index)?;
        Some((
            rect.left,
            rect.top + state.layout.viewport_top(state.metrics) - state.scroll.get() + top,
        ))
    }

    /// `level` の `index` の項目の右上（スクリーン座標）。標準メニューを開く位置に使う。
    fn item_screen_right(&self, level: usize, index: usize) -> Option<(i32, i32)> {
        let (_, y) = self.item_screen_top(level, index)?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.ok()?;
        Some((rect.right, y))
    }

    /// 遅延サブメニュー `key` の中身が揃った（#1359）。その階層が開いていれば、同じ場所へ
    /// 開き直して新しい中身を見せる。開いていなければ何もしない（次に開くときに引く）。
    ///
    /// 開き直すのは窓の大きさ（項目数・幅）が変わるため。選択していた位置は保つ——
    /// 「読み込み中」の間にキーボードで「このフォルダーへ」を選んでいた人の選択を飛ばさない。
    ///
    /// # Safety
    /// モーダルループの中から呼ぶこと。
    unsafe fn on_lazy_ready(&mut self, key: usize) {
        let Some(level) = (1..self.levels.len()).find(|&level| {
            let Some(&index) = self.levels[level].path.last() else {
                return false;
            };
            self.items_at(level - 1)
                .and_then(|items| items.get(index))
                .is_some_and(
                    |item| matches!(item.kind, PopupItemKind::LazySubmenu { key: k } if k == key),
                )
        }) else {
            return;
        };
        let index = *self.levels[level]
            .path
            .last()
            .expect("見つけた階層は 1 段以上の経路を持つ");
        let selected = self.selected(level);
        self.close_below(level - 1);
        unsafe { self.open_submenu(level - 1, index, false) };
        if let Some(selected) = selected
            && self.levels.len() > level
            && self.selectable_flags(level).get(selected) == Some(&true)
        {
            self.select(level, Some(selected));
        }
    }

    /// 何も選ばずに閉じる。
    fn cancel(&mut self) {
        self.result = 0;
        self.finished = true;
    }
}

/// ボタンを離した点 `over`（どの階層の上か・その階層でのヒット）から、実行する
/// `(階層, 項目)` を決める。**項目の上でなければ `None`＝何もしない。閉じもしない。**
///
/// ポップアップの外での離しで閉じないのは `TrackPopupMenu` と同じ（#2556。Wine `track_menu` は
/// メニュー外の離しを `TPM_POPUPMENU` なら追跡継続とし、実機でも開いたままを確認）。閉じるのは
/// 外側の**押下**だけ。押下で開く呼び出し元（ドライブバーのドロップダウン）では、開いた押下の
/// 離しがポップアップの外（バーの上）で起きる——ここで閉じると開いた直後に消える。
fn release_target(over: Option<(usize, Hit)>) -> Option<(usize, usize)> {
    match over {
        Some((level, Hit::Item(index))) => Some((level, index)),
        _ => None,
    }
}

/// モデルの階層を `path` に沿って辿る。遅延サブメニュー（#1359）は `materialized` に
/// 引いてある中身を辿る（まだ引いていなければ `None`）。
fn items_of<'a>(
    root: &'a [PopupItem],
    materialized: &'a HashMap<usize, Vec<PopupItem>>,
    path: &[usize],
) -> Option<&'a [PopupItem]> {
    let mut current = root;
    for &index in path {
        match current.get(index).map(|item| &item.kind) {
            Some(PopupItemKind::Submenu(sub)) => current = sub,
            Some(PopupItemKind::LazySubmenu { key }) => current = materialized.get(key)?,
            _ => return None,
        }
    }
    Some(current)
}

/// モデルから描画用の項目を写す。
fn render_items(items: &[PopupItem]) -> Vec<RenderItem> {
    items
        .iter()
        .map(|item| RenderItem {
            label: item.label.clone(),
            glyph: item.glyph,
            enabled: item.enabled,
            checked: item.checked,
            separator: item.is_separator(),
            has_submenu: item.has_submenu(),
        })
        .collect()
}

/// `anchor` のあるモニターの作業領域（スクリーン座標）。取得できないときは仮想画面全体扱い。
fn work_area(anchor: POINT) -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: i32::MIN / 2,
                top: i32::MIN / 2,
                right: i32::MAX / 2,
                bottom: i32::MAX / 2,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, kind: PopupItemKind) -> PopupItem {
        PopupItem {
            label: label.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind,
        }
    }

    fn labels(items: Option<&[PopupItem]>) -> Option<Vec<&str>> {
        items.map(|items| items.iter().map(|item| item.label.as_str()).collect())
    }

    /// 遅延サブメニュー（#1359）の下の階層を、引いてある中身から辿れること。
    ///
    /// ここが辿れないと、遅延項目の下の階層は**開いた直後から**経路解決に失敗し、選択・実行・
    /// さらに下の階層を開くことがすべて黙って何もしなくなる。まだ引いていない key は辿れない
    /// （`None`）——開く前に `open_submenu` が引くことが前提。
    #[test]
    fn items_of_follows_materialized_lazy_children() {
        let root = vec![
            item("plain", PopupItemKind::Command { id: 1 }),
            item("lazy", PopupItemKind::LazySubmenu { key: 7 }),
            item(
                "eager",
                PopupItemKind::Submenu(vec![item("inner", PopupItemKind::Command { id: 2 })]),
            ),
        ];
        let mut materialized = HashMap::new();

        assert_eq!(
            labels(items_of(&root, &materialized, &[1])),
            None,
            "引く前の遅延項目は辿れない"
        );

        materialized.insert(
            7,
            vec![
                item("here", PopupItemKind::Command { id: 3 }),
                item("child", PopupItemKind::LazySubmenu { key: 8 }),
            ],
        );
        materialized.insert(
            8,
            vec![item("grandchild", PopupItemKind::Command { id: 4 })],
        );

        assert_eq!(
            labels(items_of(&root, &materialized, &[1])),
            Some(vec!["here", "child"])
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[1, 1])),
            Some(vec!["grandchild"]),
            "遅延項目の下の遅延項目も辿れる"
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[2])),
            Some(vec!["inner"]),
            "従来のサブメニューは変わらず辿れる"
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[0])),
            None,
            "コマンド項目の下は無い"
        );
    }

    /// ルートの高さの上限と位置の両方へ除外矩形を通す（#2558）。
    ///
    /// 片方だけでも `None` に戻ると、layout のテストもドライブバーのテストも緑のまま重なりが
    /// 戻る——`place_root` 側なら反転したポップアップが島に重なり、`root_max_height` 側なら
    /// 高いメニューがクランプで島を覆う。配線は HWND 無しでは通せないので書き方の側で見る。
    #[test]
    fn run_passes_the_exclude_rect_to_both_height_and_position() {
        let src = crate::source_of!("session.rs");
        let body = src
            .split("pub(crate) unsafe fn run(")
            .nth(1)
            .expect("`run` が見つからない。走査が壊れている");
        let end = body
            .find("\n}\n")
            .expect("`run` の終わりが見つからない。走査が壊れている");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("layout::root_max_height(work, exclude)")
                && code.contains("layout::place_root(anchor, (width, height), work, exclude)"),
            "`run` が除外矩形を高さの上限と位置の両方へ渡していない（#2558）:\n{code}"
        );
    }

    /// ポップアップの外での離しは閉じない（#2556）。
    ///
    /// ドライブバーは押下でドロップダウンを開くので、開いた押下の離しはポップアップの外（バーの
    /// 上）で起きる。ここで `cancel` へ倒すと開いた直後に消える——実機の main で、離した 12ms 後に
    /// 消えるのを測った。
    ///
    /// `release_target(None)` の表明は型からほぼ自明で、退行を止めるのは後半の走査。判定
    /// （`release_target`）だけでなく、離しの処理が**閉じる経路を持たないこと**を縛る。
    /// モーダルループは HWND 無しでは回せないので、#1410 と同じく書き方の側で見る（コメントは
    /// 落とす）。
    #[test]
    fn release_outside_the_popup_does_nothing() {
        assert_eq!(release_target(None), None);

        let src = crate::source_of!("session.rs");
        let body = src
            .split("unsafe fn on_button_up(")
            .nth(1)
            .expect("`on_button_up` が見つからない。走査が壊れている");
        let end = body
            .find("\n    }\n")
            .expect("`on_button_up` の終わりが見つからない。走査が壊れている");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("release_target("),
            "`on_button_up` が `release_target` を通していない（#2556）:\n{code}"
        );
        assert!(
            !code.contains("cancel(") && !code.contains("finished"),
            "`on_button_up` に閉じる経路がある。押下で開くドロップダウンが離した直後に閉じる（#2556）:\n{code}"
        );
        // 綴りの禁止だけだと、閉じる処理を別名のヘルパーへ包めば素通りする。呼んでよいのは
        // 位置の判定と、項目の実行（`activate`。項目の上でしか呼ばれない）だけに限る。
        const ALLOWED: [&str; 3] = ["level_at", "hit", "activate"];
        for call in code.split("self.").skip(1) {
            let name: String = call
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            assert!(
                ALLOWED.contains(&name.as_str()),
                "`on_button_up` が `self.{name}` を呼んでいる。離しで閉じる経路になりうる（#2556）。\
                 呼んでよいのは {ALLOWED:?} だけ:\n{code}"
            );
        }
    }

    /// 項目の上での離しはその項目を実行し（押したまま移って離すドラッグ選択もこれ）、項目で
    /// ない場所（パディング・スクロール矢印）での離しは何もしない。
    #[test]
    fn release_activates_only_over_an_item() {
        assert_eq!(release_target(Some((1, Hit::Item(3)))), Some((1, 3)));
        assert_eq!(release_target(Some((0, Hit::None))), None);
        assert_eq!(release_target(Some((0, Hit::ScrollUp))), None);
        assert_eq!(release_target(Some((0, Hit::ScrollDown))), None);
    }

    /// `on_key` が使わなかったキーが `TranslateMessage` を通ること（#1410）。
    ///
    /// **`WM_CHAR` を作るのは `TranslateMessage` だけ**なので、ここが抜けると下の `WM_CHAR`
    /// アーム——アクセラレータ（[`on_char`] → [`layout::find_by_mnemonic`]）——は実行時に
    /// 一度も呼ばれない。#1410 の実機検証で見つかるまで、[popup_menu.md] の入力表に載って
    /// いるのに文字キーは 1 度も効いていなかった（↑↓ + Enter は `on_key` の中で完結するので
    /// 露見しなかったし、`find_by_mnemonic` には単体テストが 3 本あった）。
    ///
    /// モーダルループは HWND 無しでは回せないので、**書き方の側で縛る**
    /// （`tests/popup_state_borrow_test.rs` / `tests/dialog_tabstop_test.rs` と同じ形）。
    /// コメントは落として見る——文言だけで通ると、実装を消しても緑のままになる。
    ///
    /// [`on_char`]: Session::on_char
    /// [popup_menu.md]: ../../../../docs/dev/specs/ui/popup_menu.md
    #[test]
    fn keys_that_navigation_did_not_consume_are_translated_to_wm_char() {
        let src = crate::source_of!("session.rs");

        let arm = src
            .split("WM_KEYDOWN | WM_SYSKEYDOWN =>")
            .nth(1)
            .expect("`WM_KEYDOWN` のアームが見つからない。走査が壊れている");
        let end = arm
            .find("WM_CHAR =>")
            .expect("`WM_CHAR` のアームが後ろに無い。走査が壊れている");
        let code: String = arm[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();

        assert!(
            code.contains("if !self.on_key("),
            "`WM_KEYDOWN` のアームが `on_key` の戻り値を見ていない（#1410）:
{code}"
        );
        assert!(
            code.contains("TranslateMessage("),
            "`WM_KEYDOWN` のアームが `TranslateMessage` を呼んでいない。`WM_CHAR` が作られず、             ポップアップのアクセラレータ（文字キー）が一切効かなくなる（#1410）:
{code}"
        );
    }
}
