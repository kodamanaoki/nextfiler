//! プレビュー本文の検索バー（#1362）。
//!
//! ペイン下端（詳細ストリップの上）へ出るインラインの帯。入力欄は 1 枚の EDIT で、帯の地と
//! 件数表示は親（[`super::PreviewHost`]）が `WM_PAINT` で描く。帯そのものをウィンドウにしない
//! のは、クラス登録とウィンドウプロシージャがもう 1 組増えるわりに、得られるのが「矩形の中に
//! 文字を描く」だけだからである。
//!
//! # 状態と窓を割る
//!
//! 「どこに一致したか・いま何番目か」は [`FindState`] が持ち、**語も本文も引数で受ける**。
//! こうすると窓を作らずに巡回と件数の表を固定できる（一致の探索そのものは [`super::search`] の
//! 純関数）。[`FindBar`] はその上に「入力欄の EDIT から語を読んで渡す」だけを重ねた薄い層で、
//! 判断は 1 つも持たない。
//!
//! 受け取る本文が `&str` ではなく [`BodyIndex`] なのは #2002 から。本文が MiB 級になりうる
//! ようになり、打鍵のたびに本文を開き直すと打鍵そのものが引っかかるため、**開いた表を
//! 呼び出し側（[`super::HostState`]）が持ち回る**形にしてある。

use super::search::{self, BodyIndex, TextMatch};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETSEL, SetWindowTheme};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, HMENU, MoveWindow,
    SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_SETFONT, WS_CHILD,
};
use windows::core::{PCWSTR, w};

/// 帯の右端に出す状態表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindStatus {
    /// 語が空（まだ何も打っていない）。何も出さない。
    Idle,
    /// 語はあるが一致が無い。
    NoMatches,
    /// `index` 件目 / 全 `total` 件（`index` は 1 始まり）。
    Count { index: usize, total: usize },
}

impl FindStatus {
    /// 帯へ描く文字列。`Idle` は空。
    ///
    /// 件数は `3 / 17` という数字と区切りだけの形にする。ここは語順も助数詞も持たないので
    /// ロケールごとの差が出ず、`fl!` を 1 つ増やさずに済む。
    pub fn text(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::NoMatches => crate::fl!("preview-find-no-matches"),
            Self::Count { index, total } => format!("{index} / {total}"),
        }
    }
}

/// 検索の状態（窓を持たない）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FindState {
    /// 直近の照合結果（本文先頭からの UTF-16 オフセット）。
    matches: Vec<TextMatch>,
    /// いま見ている候補（[`Self::matches`] の添字）。一致が無いときは `None`。
    current: Option<usize>,
}

impl FindState {
    /// 語が変わったときの再照合。`caret` 以降で最初の候補を選ぶ（インクリメンタル検索）。
    ///
    /// 語を 1 文字足すたびに先頭へ戻るのではなく、いま見ている位置から前へ進む形にする。
    pub fn recompute(&mut self, body: &BodyIndex, query: &str, caret: u32) {
        self.matches = body.find(query);
        self.current = search::next_index(&self.matches, caret);
    }

    /// 次の候補へ進める。
    ///
    /// `caret` には現在の選択の**終端**を渡す（開始から探すと同じ候補を引き続けて進まない）。
    pub fn go_next(&mut self, caret: u32) -> Option<TextMatch> {
        self.current = search::next_index(&self.matches, caret);
        self.current_match()
    }

    /// 前の候補へ戻る。`caret` には現在の選択の**開始**を渡す。
    pub fn go_prev(&mut self, caret: u32) -> Option<TextMatch> {
        self.current = search::prev_index(&self.matches, caret);
        self.current_match()
    }

    /// いま見ている候補の範囲。
    pub fn current_match(&self) -> Option<TextMatch> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    /// 照合結果を捨てる。
    pub fn clear(&mut self) {
        self.matches.clear();
        self.current = None;
    }

    /// 帯の右端へ描く状態。`query_empty` は入力欄が空かどうか。
    ///
    /// **語が空のときは `NoMatches` ではなく `Idle`。** 開いた直後にいきなり警告色の
    /// 「見つかりません」が出ると、まだ何も探していないのに失敗したように見える。
    pub fn status(&self, query_empty: bool) -> FindStatus {
        if query_empty {
            return FindStatus::Idle;
        }
        match self.current {
            Some(i) => FindStatus::Count {
                index: i + 1,
                total: self.matches.len(),
            },
            None => FindStatus::NoMatches,
        }
    }
}

/// 本文内検索の帯。
pub struct FindBar {
    input: HWND,
    open: bool,
    state: FindState,
}

impl FindBar {
    /// 親の子として非表示で生成する。失敗したら `None`（検索そのものが使えなくなるだけ）。
    pub fn create(parent: HWND, id: i32) -> Option<Self> {
        let style = WS_CHILD.0 | ES_AUTOHSCROLL as u32;
        let input = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
        }
        .ok()?;
        let bar = Self {
            input,
            open: false,
            state: FindState::default(),
        };
        bar.apply_cue_banner();
        Some(bar)
    }

    pub fn input_hwnd(&self) -> HWND {
        self.input
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// 入力欄のプレースホルダーを現在のロケールで載せ直す（#1667 と同じ扱い）。
    pub fn apply_cue_banner(&self) {
        let wide: Vec<u16> = crate::fl!("preview-find-placeholder")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SendMessageW(
                self.input,
                EM_SETCUEBANNER,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }

    pub fn apply_theme(&self, dark: bool) {
        crate::presentation::dark_mode::allow_dark_mode_for_window(self.input, dark);
        unsafe {
            let _ = SetWindowTheme(
                self.input,
                if dark {
                    w!("DarkMode_Explorer")
                } else {
                    PCWSTR::null()
                },
                PCWSTR::null(),
            );
        }
    }

    pub fn set_font(&self, font: Option<HFONT>) {
        unsafe {
            SendMessageW(
                self.input,
                WM_SETFONT,
                Some(WPARAM(font.map(|f| f.0 as usize).unwrap_or(0))),
                Some(LPARAM(1)),
            );
        }
    }

    pub fn set_bounds(&self, rc: &RECT) {
        unsafe {
            let _ = MoveWindow(
                self.input,
                rc.left,
                rc.top,
                (rc.right - rc.left).max(0),
                (rc.bottom - rc.top).max(0),
                true,
            );
        }
    }

    /// 帯を開き、語を全選択して打ち直せる状態にする（前の語をもう一度探したいときは、そのまま
    /// `Enter` で次候補へ進める）。
    ///
    /// **フォーカスも照合もここでは行わない。** 開いた時点では入力欄がまだ配置されておらず
    /// （帯の高さが決まるのは [`Self::is_open`] が真になった後の割り付け）、順に
    /// 「開く → 配置する → [`Self::focus_input`] → [`Self::recompute`]」と進む必要がある。
    pub fn open(&mut self) {
        self.open = true;
        unsafe {
            let _ = ShowWindow(self.input, SW_SHOW);
            SendMessageW(self.input, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    /// 入力欄へフォーカスを移す。配置が済んでから呼ぶ（[`Self::open`] 参照）。
    pub fn focus_input(&self) {
        unsafe {
            let _ = SetFocus(Some(self.input));
        }
    }

    /// 帯を閉じ、照合結果と語を捨てる。
    ///
    /// **語を消すのは隠すより先。** `SetWindowTextW` は親へ `EN_CHANGE` を送るので、閉じた後に
    /// 消すと「閉じているのに再照合が走る」順序になる（[`super`] の `WM_COMMAND` は投函して
    /// 再入を切っているが、順序そのものをここで固定しておく）。
    pub fn close(&mut self) {
        unsafe {
            let _ = SetWindowTextW(self.input, w!(""));
        }
        self.open = false;
        self.state.clear();
        unsafe {
            let _ = ShowWindow(self.input, SW_HIDE);
        }
    }

    /// 入力欄の語。
    pub fn query(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.input);
            if len <= 0 {
                return String::new();
            }
            // 終端の NUL ぶんを足した器を渡し、実際に書かれた長さで切る。
            let mut buf = vec![0u16; len as usize + 1];
            let written = GetWindowTextW(self.input, &mut buf);
            String::from_utf16_lossy(&buf[..written.max(0) as usize])
        }
    }

    /// 入力欄の語で照合し直す。
    pub fn recompute(&mut self, body: &BodyIndex, caret: u32) {
        let query = self.query();
        self.state.recompute(body, &query, caret);
    }

    /// 次の候補へ。まだ照合していなければ先に照合する。
    pub fn go_next(&mut self, body: &BodyIndex, caret: u32) -> Option<TextMatch> {
        if self.state.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.state.go_next(caret)
    }

    /// 前の候補へ。
    pub fn go_prev(&mut self, body: &BodyIndex, caret: u32) -> Option<TextMatch> {
        if self.state.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.state.go_prev(caret)
    }

    /// いま見ている候補の範囲。
    pub fn current_match(&self) -> Option<TextMatch> {
        self.state.current_match()
    }

    /// 帯の右端へ描く状態。
    pub fn status(&self) -> FindStatus {
        self.state.status(self.query().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "foo bar foo baz foo";

    fn seeded(query: &str, caret: u32) -> FindState {
        let mut s = FindState::default();
        s.recompute(&BodyIndex::build(BODY), query, caret);
        s
    }

    #[test]
    fn recompute_selects_the_first_match_at_or_after_the_caret() {
        assert_eq!(seeded("foo", 0).current_match().map(|m| m.start), Some(0));
        assert_eq!(seeded("foo", 1).current_match().map(|m| m.start), Some(8));
    }

    /// 件数は **1 始まり**で出す。`i + 1` を落とすと「0 / 3」から始まる。
    #[test]
    fn the_counter_is_one_based_and_carries_the_total() {
        assert_eq!(
            seeded("foo", 0).status(false),
            FindStatus::Count { index: 1, total: 3 }
        );
        let mut s = seeded("foo", 0);
        s.go_next(3);
        assert_eq!(s.status(false), FindStatus::Count { index: 2, total: 3 });
    }

    /// 語が空なら無表示、語はあるが当たらなければ「見つかりません」。
    ///
    /// ここを取り違えると、開いた直後（語が空）にいきなり警告色が出る。
    #[test]
    fn an_empty_query_is_idle_and_a_missing_one_reports_no_matches() {
        assert_eq!(FindState::default().status(true), FindStatus::Idle);
        assert_eq!(seeded("zzz", 0).status(false), FindStatus::NoMatches);
        // 語が空のときは、直前の照合結果が残っていても無表示。
        assert_eq!(seeded("foo", 0).status(true), FindStatus::Idle);
    }

    #[test]
    fn next_and_prev_walk_the_matches_and_wrap() {
        let mut s = seeded("foo", 0);
        // 3 件（0 / 8 / 16）。終端から次を探すと 2 件目へ。
        assert_eq!(s.go_next(3).map(|m| m.start), Some(8));
        assert_eq!(s.go_next(11).map(|m| m.start), Some(16));
        assert_eq!(s.go_next(19).map(|m| m.start), Some(0), "末尾から先頭へ");
        assert_eq!(s.go_prev(0).map(|m| m.start), Some(16), "先頭から末尾へ");
        assert_eq!(s.go_prev(16).map(|m| m.start), Some(8));
    }

    /// 一致が無ければ巡回しても `None` のまま（`current` が古い添字に残らない）。
    #[test]
    fn walking_without_matches_yields_nothing() {
        let mut s = seeded("zzz", 0);
        assert_eq!(s.current_match(), None);
        assert_eq!(s.go_next(0), None);
        assert_eq!(s.go_prev(0), None);
    }

    /// 照合を捨てたら候補も件数も消える（内容が差し替わったときに前のファイルの件数が残らない）。
    #[test]
    fn clearing_drops_both_the_matches_and_the_cursor() {
        let mut s = seeded("foo", 0);
        assert!(s.current_match().is_some());
        s.clear();
        assert_eq!(s.current_match(), None);
        assert_eq!(s.status(false), FindStatus::NoMatches);
    }

    /// 語を伸ばしている間は、いま見ている位置から前へ進む（先頭へ戻らない）。
    #[test]
    fn extending_the_query_keeps_looking_forward_from_the_caret() {
        let mut s = FindState::default();
        // **表は 1 つを使い回す**（#2002）。打鍵のたびに組み直さないのが実行時の形。
        let index = BodyIndex::build(BODY);
        s.recompute(&index, "b", 0);
        assert_eq!(s.current_match().map(|m| m.start), Some(4), "bar");
        // 4 文字目から探し直すと、同じ位置の候補に留まる。
        s.recompute(&index, "ba", 4);
        assert_eq!(s.current_match().map(|m| m.start), Some(4));
        // さらに絞ると次の候補（baz）へ。
        s.recompute(&index, "baz", 5);
        assert_eq!(s.current_match().map(|m| m.start), Some(12));
    }
}
