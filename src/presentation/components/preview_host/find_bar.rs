//! The find bar of the preview body (#1362).
//!
//! An inline bar that appears at the bottom edge of the pane (above the details strip). The input
//! field is a single EDIT, and the bar's background and the match count display are drawn by the
//! parent ([`super::PreviewHost`]) in `WM_PAINT`. The bar itself is not made a window because that
//! would add one more window class registration and window procedure, and all it would gain is
//! "drawing text inside a rectangle".
//!
//! # Splitting the state from the window
//!
//! "Where it matched and which one is current" is held by [`FindState`], which **takes both the
//! word and the body as arguments**. This lets the cycling and the count table be pinned down
//! without creating a window (the match search itself is a pure function in [`super::search`]).
//! [`FindBar`] is a thin layer on top that only "reads the word from the input EDIT and passes it
//! on", and holds no decisions at all.
//!
//! The body it receives is a [`BodyIndex`] rather than a `&str` since #2002. The body can now be
//! MiB-sized, and reopening the body on every keystroke would make the typing itself stutter, so
//! the design is that **the caller ([`super::HostState`]) carries the opened table around**.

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

/// The status display shown at the right end of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindStatus {
    /// The word is empty (nothing has been typed yet). Shows nothing.
    Idle,
    /// There is a word but no match.
    NoMatches,
    /// The `index`-th match of `total` (`index` is 1-based).
    Count { index: usize, total: usize },
}

impl FindStatus {
    /// The string drawn on the bar. Empty for `Idle`.
    ///
    /// The count takes the form of just numbers and a separator, like `3 / 17`. It has neither
    /// word order nor counters, so there is no difference between locales and no extra `fl!`
    /// is needed.
    pub fn text(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::NoMatches => crate::fl!("preview-find-no-matches"),
            Self::Count { index, total } => format!("{index} / {total}"),
        }
    }
}

/// The search state (holds no window).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FindState {
    /// The most recent match results (UTF-16 offsets from the start of the body).
    matches: Vec<TextMatch>,
    /// The candidate currently shown (an index into [`Self::matches`]). `None` when there is no
    /// match.
    current: Option<usize>,
}

impl FindState {
    /// Matches again when the word changed. Selects the first candidate at or after `caret`
    /// (incremental search).
    ///
    /// Instead of returning to the start each time a character is added to the word, it moves
    /// forward from the position currently shown.
    pub fn recompute(&mut self, body: &BodyIndex, query: &str, caret: u32) {
        self.matches = body.find(query);
        self.current = search::next_index(&self.matches, caret);
    }

    /// Advances to the next candidate.
    ///
    /// Pass the **end** of the current selection as `caret` (searching from the start would keep
    /// hitting the same candidate and never advance).
    pub fn go_next(&mut self, caret: u32) -> Option<TextMatch> {
        self.current = search::next_index(&self.matches, caret);
        self.current_match()
    }

    /// Goes back to the previous candidate. Pass the **start** of the current selection as
    /// `caret`.
    pub fn go_prev(&mut self, caret: u32) -> Option<TextMatch> {
        self.current = search::prev_index(&self.matches, caret);
        self.current_match()
    }

    /// The range of the candidate currently shown.
    pub fn current_match(&self) -> Option<TextMatch> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    /// Discards the match results.
    pub fn clear(&mut self) {
        self.matches.clear();
        self.current = None;
    }

    /// The status drawn at the right end of the bar. `query_empty` is whether the input field is
    /// empty.
    ///
    /// **When the word is empty it is `Idle`, not `NoMatches`.** If "No matches" appeared in the
    /// warning color right after opening, it would look as if a search had failed although
    /// nothing has been searched for yet.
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

/// The in-text find bar.
pub struct FindBar {
    input: HWND,
    open: bool,
    state: FindState,
}

impl FindBar {
    /// Creates it hidden as a child of the parent. `None` on failure (only the search itself
    /// becomes unavailable).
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

    /// Applies the input field's placeholder again in the current locale (handled the same way as
    /// #1667).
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

    /// Opens the bar and selects the whole word so that it can be retyped (to search for the
    /// previous word again, press `Enter` as is to go to the next candidate).
    ///
    /// **Neither focusing nor matching is done here.** At the moment it opens, the input field
    /// has not been placed yet (the bar's height is decided by the layout after
    /// [`Self::is_open`] becomes true), so the order must be "open → place →
    /// [`Self::focus_input`] → [`Self::recompute`]".
    pub fn open(&mut self) {
        self.open = true;
        unsafe {
            let _ = ShowWindow(self.input, SW_SHOW);
            SendMessageW(self.input, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    /// Moves the focus to the input field. Call it after the placement is done (see
    /// [`Self::open`]).
    pub fn focus_input(&self) {
        unsafe {
            let _ = SetFocus(Some(self.input));
        }
    }

    /// Closes the bar and discards the match results and the word.
    ///
    /// **The word is cleared before hiding.** `SetWindowTextW` sends `EN_CHANGE` to the parent,
    /// so clearing it after closing would give the order "re-matching runs although it is closed"
    /// (the `WM_COMMAND` of [`super`] posts to cut re-entry, but the order itself is pinned down
    /// here).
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

    /// The word in the input field.
    pub fn query(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.input);
            if len <= 0 {
                return String::new();
            }
            // Pass a container with room for the terminating NUL, and cut at the length actually
            // written.
            let mut buf = vec![0u16; len as usize + 1];
            let written = GetWindowTextW(self.input, &mut buf);
            String::from_utf16_lossy(&buf[..written.max(0) as usize])
        }
    }

    /// Matches again with the word in the input field.
    pub fn recompute(&mut self, body: &BodyIndex, caret: u32) {
        let query = self.query();
        self.state.recompute(body, &query, caret);
    }

    /// To the next candidate. If nothing has been matched yet, it matches first.
    pub fn go_next(&mut self, body: &BodyIndex, caret: u32) -> Option<TextMatch> {
        if self.state.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.state.go_next(caret)
    }

    /// To the previous candidate.
    pub fn go_prev(&mut self, body: &BodyIndex, caret: u32) -> Option<TextMatch> {
        if self.state.matches.is_empty() {
            self.recompute(body, caret);
        }
        self.state.go_prev(caret)
    }

    /// The range of the candidate currently shown.
    pub fn current_match(&self) -> Option<TextMatch> {
        self.state.current_match()
    }

    /// The status drawn at the right end of the bar.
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

    /// The count is shown **1-based**. Dropping the `i + 1` makes it start from "0 / 3".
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

    /// An empty word shows nothing; a word that matches nothing shows "No matches".
    ///
    /// Confusing the two makes the warning color appear right after opening (when the word is
    /// empty).
    #[test]
    fn an_empty_query_is_idle_and_a_missing_one_reports_no_matches() {
        assert_eq!(FindState::default().status(true), FindStatus::Idle);
        assert_eq!(seeded("zzz", 0).status(false), FindStatus::NoMatches);
        // When the word is empty, nothing is shown even if the previous match results remain.
        assert_eq!(seeded("foo", 0).status(true), FindStatus::Idle);
    }

    #[test]
    fn next_and_prev_walk_the_matches_and_wrap() {
        let mut s = seeded("foo", 0);
        // 3 matches (0 / 8 / 16). Searching for the next one from the end goes to the 2nd.
        assert_eq!(s.go_next(3).map(|m| m.start), Some(8));
        assert_eq!(s.go_next(11).map(|m| m.start), Some(16));
        assert_eq!(
            s.go_next(19).map(|m| m.start),
            Some(0),
            "from the end to the start"
        );
        assert_eq!(
            s.go_prev(0).map(|m| m.start),
            Some(16),
            "from the start to the end"
        );
        assert_eq!(s.go_prev(16).map(|m| m.start), Some(8));
    }

    /// With no matches it stays `None` even when cycling (`current` does not keep a stale index).
    #[test]
    fn walking_without_matches_yields_nothing() {
        let mut s = seeded("zzz", 0);
        assert_eq!(s.current_match(), None);
        assert_eq!(s.go_next(0), None);
        assert_eq!(s.go_prev(0), None);
    }

    /// Discarding the matches removes both the candidate and the count (when the content is
    /// replaced, the previous file's count does not remain).
    #[test]
    fn clearing_drops_both_the_matches_and_the_cursor() {
        let mut s = seeded("foo", 0);
        assert!(s.current_match().is_some());
        s.clear();
        assert_eq!(s.current_match(), None);
        assert_eq!(s.status(false), FindStatus::NoMatches);
    }

    /// While the word is being extended, it moves forward from the position currently shown (it
    /// does not return to the start).
    #[test]
    fn extending_the_query_keeps_looking_forward_from_the_caret() {
        let mut s = FindState::default();
        // **One table is reused** (#2002). Not rebuilding it on every keystroke is the runtime
        // shape.
        let index = BodyIndex::build(BODY);
        s.recompute(&index, "b", 0);
        assert_eq!(s.current_match().map(|m| m.start), Some(4), "bar");
        // Searching again from the 4th character stays on the candidate at the same position.
        s.recompute(&index, "ba", 4);
        assert_eq!(s.current_match().map(|m| m.start), Some(4));
        // Extending the word further moves to the next candidate (baz).
        s.recompute(&index, "baz", 5);
        assert_eq!(s.current_match().map(|m| m.start), Some(12));
    }
}
