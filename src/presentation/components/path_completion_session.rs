//! A completion state machine for EDIT-based input fields (the go-to and destination dialogs,
//! #2317).
//!
//! The one for the Omnibar's COMBOBOX (`omnibar_path_completion.rs`) touches the Win32 COMBOBOX
//! directly, but a dialog's EDIT has to be combined with a popup of its own, and the state
//! transitions are easier to verify when kept apart from Win32. This is a pure state machine that
//! holds no `Win32` at all and only returns, per operation, a list [`CompletionEffect`] of "the
//! effects the caller applies". The ordering, matching and parent resolution rules use
//! [`path_completion`] as they are (the rules are not duplicated).
//!
//! [`path_completion`]: crate::presentation::components::path_completion

use super::path_completion::{
    CANDIDATE_LIMIT, accept_text, candidate_text, is_alias_parent_form, parent_location, rank,
    split_input,
};

/// An effect the caller (the Win32 side) applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionEffect {
    /// Rewrites the input field's string programmatically (the caller tells it apart from
    /// keystrokes and ignores the change notification).
    SetText(String),
    /// Lists the candidates (reopening). `items` are display strings already passed through
    /// [`candidate_text`].
    Show {
        items: Vec<String>,
        selected: Option<usize>,
    },
    /// Changes only the selected row of the candidate list (it stays open).
    Select(usize),
    /// Closes the candidates.
    Hide,
    /// Requests the enumeration of the child folders of the parent's spelling `parent_text` (the
    /// caller / main window cancels the previous request, if any).
    Request(String),
    /// Cancels the enumeration being fetched.
    Cancel,
}

/// Whether the listing has been fetched.
#[derive(Debug)]
enum Listing {
    /// The enumeration was posted and its arrival is awaited.
    Pending,
    /// The child folder names that have arrived.
    Ready(Vec<String>),
}

impl Default for Listing {
    fn default() -> Self {
        Listing::Ready(Vec::new())
    }
}

/// The completion state machine itself.
///
/// When `parent_text` is `None` it stands for "an input that is not a completion target", and
/// `listing` / `shown` / `selected` / `open` are meaningless (left at their initial values).
#[derive(Debug, Default)]
pub struct PathCompletionSession {
    parent_text: Option<String>,
    listing: Listing,
    shown: Vec<String>,
    selected: Option<usize>,
    open: bool,
    /// Whether to also complete the parents of folder aliases (`/name\`, `~\`, #1461). True only
    /// for entry points that expand the alias on accept (the go-to dialog and the destination
    /// dialogs of copy / move / extract / link, #2706) — if an entry point that does not expand
    /// had only the completion expand, the `C:\p\src` shown as a candidate and the `\proj\src`
    /// opened on accept would be different places.
    location_aliases: bool,
}

impl PathCompletionSession {
    /// A session that also completes the parents of folder aliases (the doc of
    /// [`Self::location_aliases`]).
    pub fn with_location_aliases() -> Self {
        Self {
            location_aliases: true,
            ..Self::default()
        }
    }

    /// Whether to also complete the parents of folder aliases. Passed along to the main window
    /// when asking for an enumeration.
    pub fn location_aliases(&self) -> bool {
        self.location_aliases
    }

    /// Whether the candidates are **open and visible**.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// A user keystroke (the content of the input field changed).
    ///
    /// If the parent is unchanged, it only re-filters when the list has been fetched (`Ready`) and
    /// does nothing while it is being fetched (`Pending`; it filters with the then-current input
    /// on arrival). **Unlike the Omnibar, it stays `Pending` even if the parent that a request
    /// was issued for never arrives, for example because the main window failed to resolve it**
    /// — so that a request is not reissued on every keystroke in the same parent. If the parent
    /// changes, it clears the old state and then, if the parent may be completed
    /// ([`parent_location`]), requests a new enumeration.
    pub fn on_user_edit(&mut self, text: &str) -> Vec<CompletionEffect> {
        let Some((parent, partial)) = split_input(text) else {
            return self.fold();
        };
        if self.parent_text.as_deref() == Some(parent) {
            return match &self.listing {
                Listing::Ready(names) => {
                    let names = names.clone();
                    let parent = parent.to_string();
                    self.show(&parent, &names, partial)
                }
                Listing::Pending => Vec::new(),
            };
        }
        let mut effects = self.fold();
        // An alias parent (#1461) cannot be expanded here (this holds no bookmark list), so it is
        // requested by its form alone. If it cannot be expanded, the main window does not post the
        // enumeration and it stays `Pending` (the doc above).
        if parent_location(parent).is_some()
            || (self.location_aliases && is_alias_parent_form(parent))
        {
            self.parent_text = Some(parent.to_string());
            self.listing = Listing::Pending;
            effects.push(CompletionEffect::Request(parent.to_string()));
        }
        effects
    }

    /// When the enumeration of a parent arrives. It is accepted only when `Pending` and
    /// `parent_text` matches. An arrival that does not match (an old result that arrived after the
    /// parent was switched) is dropped.
    ///
    /// `focused` is whether the input field currently has focus. If it does not, the list is
    /// accepted but **the candidates are not opened** — if the user moved to another control with
    /// `Tab` or a click while fetching, the [`dismiss`](Self::dismiss) on focus loss did nothing
    /// because the candidates were not open yet, and opening them here would show only the
    /// candidates under an input field the user has left. If the user returns to the field and
    /// types, they are filtered and shown from the list already fetched.
    pub fn on_listing(
        &mut self,
        parent_text: &str,
        names: Vec<String>,
        current_text: &str,
        focused: bool,
    ) -> Vec<CompletionEffect> {
        if !(matches!(self.listing, Listing::Pending)
            && self.parent_text.as_deref() == Some(parent_text))
        {
            return Vec::new();
        }
        self.listing = Listing::Ready(names.clone());
        if !focused {
            return Vec::new();
        }
        match split_input(current_text) {
            Some((parent, partial)) if parent == parent_text => {
                self.show(parent_text, &names, partial)
            }
            _ => self.fold(),
        }
    }

    /// `↑` (`down=false`) / `↓` (`down=true`). `None` if not open (the caller falls back to the
    /// existing ↑↓ = history / bookmark cycling). It stops at the ends of the range. When it moves,
    /// it writes the selected row and reflects it into the input field too (only `Select` and
    /// `SetText`; no enumeration is requested).
    pub fn move_selection(&mut self, down: bool) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let len = self.shown.len();
        let next = match (self.selected, down) {
            (None, true) => 0,
            (None, false) => return Some(Vec::new()),
            (Some(i), true) if i + 1 < len => i + 1,
            (Some(i), false) if i > 0 => i - 1,
            (Some(_), _) => return Some(Vec::new()),
        };
        self.selected = Some(next);
        let parent = self.parent_text.clone().unwrap_or_default();
        let text = candidate_text(&parent, &self.shown[next]);
        Some(vec![
            CompletionEffect::Select(next),
            CompletionEffect::SetText(text),
        ])
    }

    /// Accepts a candidate (`Tab`). `None` if not open. If the [`candidate_text`] of the selected
    /// row matches `current_text` it takes that row, otherwise the first one (the same reason as
    /// the COMBOBOX: the automatic selection at the moment of opening can disagree with the actual
    /// input).
    pub fn accept(&mut self, current_text: &str) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let parent = self.parent_text.clone()?;
        let chosen = self
            .selected
            .and_then(|i| self.shown.get(i))
            .filter(|name| candidate_text(&parent, name) == current_text)
            .cloned()
            .or_else(|| self.shown.first().cloned())?;
        Some(self.accept_chosen(&parent, &chosen))
    }

    /// A click on a candidate (row `index`). If open and in range, takes that row by the same flow
    /// as [`accept`](Self::accept).
    pub fn accept_index(&mut self, index: usize) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        let parent = self.parent_text.clone()?;
        let chosen = self.shown.get(index)?.clone();
        Some(self.accept_chosen(&parent, &chosen))
    }

    /// The part common to `accept` / `accept_index`. Concatenates the effects of `on_user_edit`
    /// for the next level after `[Hide, SetText(next)]`.
    ///
    /// `open` is cleared before calling `on_user_edit` — the parent of the next level always
    /// differs from the current one, so `on_user_edit` clears the old state too, but if `open` were
    /// left set, `Hide` would be emitted twice.
    fn accept_chosen(&mut self, parent: &str, name: &str) -> Vec<CompletionEffect> {
        let next = accept_text(parent, name);
        self.open = false;
        self.selected = None;
        self.shown.clear();
        let mut effects = vec![
            CompletionEffect::Hide,
            CompletionEffect::SetText(next.clone()),
        ];
        effects.extend(self.on_user_edit(&next));
        effects
    }

    /// Closes the candidates (`Esc`, focus loss, moving the window). `Some([Hide])` if open (the
    /// list already fetched is kept = typing on filters again). `None` if not open.
    pub fn dismiss(&mut self) -> Option<Vec<CompletionEffect>> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.shown.clear();
        self.selected = None;
        Some(vec![CompletionEffect::Hide])
    }

    /// Dialog destruction. `Hide` if open, `Cancel` if fetching, and the state is emptied.
    pub fn reset(&mut self) -> Vec<CompletionEffect> {
        self.fold()
    }

    /// The display rule. With 0 matches it closes (only if it was open). Otherwise it lists them
    /// and returns `Show`.
    fn show(
        &mut self,
        parent_text: &str,
        names: &[String],
        partial: &str,
    ) -> Vec<CompletionEffect> {
        let ranked = rank(names, partial, CANDIDATE_LIMIT);
        if ranked.is_empty() {
            let was_open = self.open;
            self.open = false;
            self.shown.clear();
            self.selected = None;
            return if was_open {
                vec![CompletionEffect::Hide]
            } else {
                Vec::new()
            };
        }
        let items = ranked
            .iter()
            .map(|name| candidate_text(parent_text, name))
            .collect();
        self.shown = ranked;
        self.selected = None;
        self.open = true;
        vec![CompletionEffect::Show {
            items,
            selected: None,
        }]
    }

    /// Clears the old state and empties it (`Hide` if open, `Cancel` if fetching).
    fn fold(&mut self) -> Vec<CompletionEffect> {
        let effects = if self.open {
            vec![CompletionEffect::Hide]
        } else if self.parent_text.is_some() && matches!(self.listing, Listing::Pending) {
            vec![CompletionEffect::Cancel]
        } else {
            Vec::new()
        };
        self.parent_text = None;
        self.listing = Listing::default();
        self.shown.clear();
        self.selected = None;
        self.open = false;
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Typing in the same parent does not request the enumeration again.
    #[test]
    fn typing_in_the_same_parent_requests_once() {
        let mut s = PathCompletionSession::default();
        assert_eq!(
            s.on_user_edit(r"C:\W"),
            vec![CompletionEffect::Request(r"C:\".to_string())]
        );
        assert_eq!(s.on_user_edit(r"C:\Wi"), Vec::new());
    }

    /// When the parent changes, the old request is canceled and a new request is issued. An
    /// arrival for the old parent is dropped.
    #[test]
    fn listing_for_another_parent_is_dropped() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(
            s.on_user_edit(r"D:\x"),
            vec![
                CompletionEffect::Cancel,
                CompletionEffect::Request(r"D:\".to_string())
            ]
        );
        assert_eq!(
            s.on_listing(r"C:\", names(&["Windows"]), r"D:\x", true),
            Vec::new()
        );
    }

    /// Filters and shows by the partial of the input typed further while fetching.
    #[test]
    fn listing_is_filtered_by_the_text_at_arrival() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.on_user_edit(r"C:\Wi"), Vec::new());
        let effects = s.on_listing(r"C:\", names(&["Windows", "Users"]), r"C:\Wi", true);
        assert_eq!(
            effects,
            vec![CompletionEffect::Show {
                items: vec![r"C:\Windows".to_string()],
                selected: None,
            }]
        );
        assert!(s.is_open());
    }

    /// ↑ / ↓ only select and rewrite the input field, and request no enumeration. They stop at the
    /// ends of the range, and return `None` when closed.
    #[test]
    fn arrows_select_and_write_without_requesting() {
        let mut s = PathCompletionSession::default();
        assert_eq!(s.move_selection(true), None, "None when closed");

        s.on_user_edit(r"C:\P");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\P",
            true,
        );

        assert_eq!(s.move_selection(false), Some(Vec::new()), "↑ on None");
        assert_eq!(
            s.move_selection(true),
            Some(vec![
                CompletionEffect::Select(0),
                CompletionEffect::SetText(r"C:\Program Files".to_string())
            ])
        );
        assert_eq!(
            s.move_selection(true),
            Some(vec![
                CompletionEffect::Select(1),
                CompletionEffect::SetText(r"C:\ProgramData".to_string())
            ])
        );
        assert_eq!(s.move_selection(true), Some(Vec::new()), "stops at the end");
        assert_eq!(
            s.move_selection(false),
            Some(vec![
                CompletionEffect::Select(0),
                CompletionEffect::SetText(r"C:\Program Files".to_string())
            ])
        );
        assert_eq!(
            s.move_selection(false),
            Some(Vec::new()),
            "stops at the start"
        );
    }

    /// `Tab` takes the selected row if its string matches the input field, the first row if they
    /// disagree, and requests the enumeration of the next level.
    #[test]
    fn tab_takes_the_selected_row_only_when_the_text_matches_else_the_first() {
        // The selected row and the input field match → that row.
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        s.move_selection(true);
        s.move_selection(true); // selects ProgramData
        let effects = s.accept(r"C:\ProgramData").expect("is open");
        assert_eq!(
            effects,
            vec![
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\ProgramData\".to_string()),
                CompletionEffect::Request(r"C:\ProgramData\".to_string()),
            ]
        );

        // The selected row and the input field disagree → takes the first.
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        s.move_selection(true);
        s.move_selection(true); // selects ProgramData
        let effects = s.accept(r"C:\Pro").expect("is open");
        assert_eq!(
            effects,
            vec![
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\Program Files\".to_string()),
                CompletionEffect::Request(r"C:\Program Files\".to_string()),
            ]
        );
    }

    /// `Esc` closes only the candidates. The second time (already closed) it returns `None` (the
    /// caller passes the key through). Keystrokes after that use the list already fetched as it
    /// is, and do not reissue the request.
    #[test]
    fn esc_closes_only_the_candidates_then_passes_through() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        s.on_listing(r"C:\", names(&["Windows"]), r"C:\W", true);
        assert!(s.is_open());

        assert_eq!(s.dismiss(), Some(vec![CompletionEffect::Hide]));
        assert_eq!(s.dismiss(), None);

        let effects = s.on_user_edit(r"C:\W");
        assert_eq!(
            effects,
            vec![CompletionEffect::Show {
                items: vec![r"C:\Windows".to_string()],
                selected: None,
            }],
            "shows again with the list already fetched, without reissuing the request"
        );
    }

    /// An empty (or failed) enumeration shows nothing, and typing in the same parent does not
    /// request again.
    #[test]
    fn empty_or_failed_listing_shows_nothing_and_is_not_retried() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.on_listing(r"C:\", Vec::new(), r"C:\W", true), Vec::new());
        assert!(!s.is_open());
        assert_eq!(
            s.on_user_edit(r"C:\Wi"),
            Vec::new(),
            "does not request again"
        );
    }

    /// Nothing happens unless the parent may be completed (no enumeration is requested).
    #[test]
    fn uncompletable_parents_request_nothing() {
        for text in [
            "foo",
            r"rel\x",
            r"\\server\",
            "gdrive://root/x",
            "archive://C:/x.zip!/d",
        ] {
            let mut s = PathCompletionSession::default();
            assert_eq!(s.on_user_edit(text), Vec::new(), "{text}");
        }
    }

    /// An alias parent (#1461) is asked of the main window by its form only in the session of an
    /// entry point that expands aliases (the expansion is on the main window's side). `/$label`
    /// and a lone `/` are not asked. An entry point that does not expand (the default) does not
    /// ask.
    #[test]
    fn alias_parents_are_requested_by_form_only_where_aliases_expand() {
        for (text, parent) in [(r"/proj\s", r"/proj\"), ("~/do", "~/")] {
            let mut s = PathCompletionSession::with_location_aliases();
            assert_eq!(
                s.on_user_edit(text),
                vec![CompletionEffect::Request(parent.to_string())],
                "{text}"
            );
            let mut s = PathCompletionSession::default();
            assert_eq!(
                s.on_user_edit(text),
                Vec::new(),
                "destination dialog: {text}"
            );
        }
        for text in ["/pro", r"/$USB\x", r"//srv\x"] {
            let mut s = PathCompletionSession::with_location_aliases();
            assert_eq!(s.on_user_edit(text), Vec::new(), "{text}");
        }
    }

    /// After accepting, if keystrokes bring the text back to the same spelling as right after the
    /// accept, the list already fetched is shown again without reissuing the request.
    #[test]
    fn typing_back_to_the_accepted_text_follows() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(r"C:\", names(&["ProgramData"]), r"C:\Pro", true);
        let effects = s.accept(r"C:\ProgramData").expect("is open");
        assert!(effects.contains(&CompletionEffect::Request(r"C:\ProgramData\".to_string())));

        let show = s.on_listing(
            r"C:\ProgramData\",
            names(&["Microsoft", "Package Cache"]),
            r"C:\ProgramData\",
            true,
        );
        assert!(matches!(&show[0], CompletionEffect::Show { items, .. } if items.len() == 2));

        // With no match, the candidates close.
        assert_eq!(
            s.on_user_edit(r"C:\ProgramData\zz"),
            vec![CompletionEffect::Hide]
        );
        // Returning to the spelling at the time of the accept shows the 2 entries again.
        let show_again = s.on_user_edit(r"C:\ProgramData\");
        assert!(matches!(&show_again[0], CompletionEffect::Show { items, .. } if items.len() == 2));
    }

    /// A click on a candidate takes that row (whether the selection or the input field matches
    /// does not matter).
    #[test]
    fn click_accepts_that_row() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\Pro");
        s.on_listing(
            r"C:\",
            names(&["Program Files", "ProgramData"]),
            r"C:\Pro",
            true,
        );
        let effects = s.accept_index(1).expect("is open");
        assert_eq!(
            effects[..2],
            [
                CompletionEffect::Hide,
                CompletionEffect::SetText(r"C:\ProgramData\".to_string()),
            ]
        );
    }

    /// If focus left the input field while fetching, the list that arrived does not open the
    /// candidates. If the user returns and types, they are shown from the list already fetched
    /// (no new request).
    #[test]
    fn a_listing_arriving_after_focus_left_does_not_open() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(
            s.on_listing(r"C:\", names(&["Windows"]), r"C:\W", false),
            Vec::new()
        );
        assert!(!s.is_open());
        let effects = s.on_user_edit(r"C:\Wi");
        assert!(
            matches!(&effects[..], [CompletionEffect::Show { items, .. }] if items == &[r"C:\Windows".to_string()])
        );
    }

    /// Dialog destruction (`reset`) cancels the enumeration being fetched.
    #[test]
    fn reset_cancels_a_pending_listing() {
        let mut s = PathCompletionSession::default();
        s.on_user_edit(r"C:\W");
        assert_eq!(s.reset(), vec![CompletionEffect::Cancel]);
        assert_eq!(s.reset(), Vec::new(), "does nothing when already empty");
    }
}
