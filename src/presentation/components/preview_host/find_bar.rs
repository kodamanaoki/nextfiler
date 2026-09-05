//! プレビュー本文の検索バー（#1362）。
//!
//! ペイン下端（詳細ストリップの上）へ出るインラインの帯。入力欄は 1 枚の EDIT で、帯の地と
//! 件数表示は親（[`super::PreviewHost`]）が `WM_PAINT` で描く。帯そのものをウィンドウにしない
//! のは、クラス登録とウィンドウプロシージャがもう 1 組増えるわりに、得られるのが「矩形の中に
//! 文字を描く」だけだからである。
//!
//! 一致の探索と候補の巡回は [`super::search`] の純関数が持ち、この型はその結果と「いま何番目を
//! 見ているか」を保つ。表示に要る文字列は本体側と同じく [`crate::fl!`] でここから引く
//! （このコンポーネントは支援技術向けの名前でも既に i18n を直接引いている）。

use super::search::{self, TextMatch};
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

/// 本文内検索の帯。
pub struct FindBar {
    input: HWND,
    open: bool,
    /// 直近の照合結果（本文先頭からの UTF-16 オフセット）。
    matches: Vec<TextMatch>,
    /// いま見ている候補（[`Self::matches`] の添字）。一致が無いときは `None`。
    current: Option<usize>,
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
            matches: Vec::new(),
            current: None,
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
    /// 照合の入口を 1 本（`recompute`）に保つのも、「開いた直後だけ候補がずれる」類の食い違いを
    /// 起こしようがなくするため。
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

    /// 帯を閉じて照合結果を捨てる。
    pub fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.current = None;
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

    /// 語を差し替える（テストや外部からの復元用ではなく、閉じるときに空へ戻す用）。
    pub fn clear_query(&self) {
        unsafe {
            let _ = SetWindowTextW(self.input, w!(""));
        }
    }

    /// 語が変わったときの再照合。`caret` 以降で最初の候補を選ぶ（インクリメンタル検索）。
    ///
    /// 語を 1 文字足すたびに先頭へ戻るのではなく、いま見ている位置から前へ進む形にする。
    pub fn recompute(&mut self, body: &str, caret: u32) {
        let query = self.query();
        self.matches = search::find_matches(body, &query);
        self.current = search::next_index(&self.matches, caret);
    }

    /// 次の候補へ進める。返った範囲を呼び出し側が本文で選択する。
    pub fn go_next(&mut self, body: &str, caret: u32) -> Option<TextMatch> {
        if self.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.current = search::next_index(&self.matches, caret);
        self.current_match()
    }

    /// 前の候補へ戻る。
    pub fn go_prev(&mut self, body: &str, caret: u32) -> Option<TextMatch> {
        if self.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.current = search::prev_index(&self.matches, caret);
        self.current_match()
    }

    /// いま見ている候補の範囲。
    pub fn current_match(&self) -> Option<TextMatch> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    /// 帯の右端へ描く状態。
    pub fn status(&self) -> FindStatus {
        if self.matches.is_empty() {
            // 語が空なら「見つかりません」ではなく無表示にする（開いた直後に赤字が出ない）。
            return if self.query().is_empty() {
                FindStatus::Idle
            } else {
                FindStatus::NoMatches
            };
        }
        match self.current {
            Some(i) => FindStatus::Count {
                index: i + 1,
                total: self.matches.len(),
            },
            None => FindStatus::Idle,
        }
    }
}
