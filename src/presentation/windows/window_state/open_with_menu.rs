//! The selection menu for when several "apps to open with" are assigned to the same name (#1919).
//!
//! `[[open_rules]]` (`X` / Enter / double-click / right-click "Open") and `[[viewer.rules]]` (`V`)
//! can hold several prefixes in one row ([`LaunchRuleConfig::commands`]). When a matched row holds
//! two or more, this module lets the user choose which one to open with, in a popup on the spot.
//!
//! # The candidates are fixed "at the moment of activation" and carried
//!
//! [`OpenWithRequest`] holds the sequence of candidates and the target path **by value**. The
//! point is that the side that opens the popup does not re-read the settings; if only an id were
//! thrown with `WM_COMMAND` and the receiving side looked it up again, then when the settings
//! changed in the gap while it was open, **an external process different from the chosen one would
//! be launched** (a form stepped on twice, in #1440 / #1358). The index in the band
//! ([`menu::OPEN_WITH_CMD_FIRST`]) is meaningful only within this `OpenWithRequest`'s sequence.
//!
//! # Why a post (`PostMessageW`) is interposed
//!
//! The merge points that decide what to open with (`FileExecuteController::open_directly` /
//! `handle_view_file`) are called while holding `&mut WindowState`. A popup is a modal loop, and
//! while it runs another `AppMessage` re-enters by building `&mut WindowState` from the same
//! window, so it cannot be opened while holding the borrow (#1725). So it is posted as
//! [`AppMessage::ShowOpenWithMenu`], and [`open`] is called from the arm that is not given
//! `state_ptr`. The division of the borrow into sections belongs to [`popup_host`].
//!
//! [`LaunchRuleConfig::commands`]: crate::domain::config::LaunchRuleConfig::commands

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;

use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::file_execute_controller::FileExecuteController;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};

/// The command that showed this selection menu (#1919).
///
/// The launch itself is the same, but **the wording when refusing differs** — `V` says "viewer",
/// and `X` / Enter says "the app to open with". To keep the convention of a separate wording per
/// reason (#1384 / #1490) here too, which one it came from is carried along with the candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenWithOrigin {
    /// `X` / Enter / double-click / right-click "Open" (`[[open_rules]]`).
    Open,
    /// `V` (`[[viewer.rules]]`).
    View,
}

/// Everything needed to show the selection menu (#1919).
///
/// It references `WindowState` not at all, so its meaning does not change even across a post
/// (`PostMessageW`).
pub struct OpenWithRequest {
    /// The target to open. An OS path that can be handed to an external process (already checked
    /// by the caller).
    pub path: PathBuf,
    /// The sequence of candidate prefixes. **As registered, unchanged**, and this becomes the
    /// menu's order.
    pub candidates: Vec<String>,
    /// Which command it came from.
    pub origin: OpenWithOrigin,
}

/// What to do next for what was chosen in the menu (#1919).
///
/// The decision is separated from side effects so that it can be verified as a table without
/// starting a process (the same policy as `OpenRuleAction` / `ViewerAction` of
/// `FileExecuteController`).
#[derive(Debug, PartialEq, Eq)]
enum OpenWithChoice {
    /// Launch with this prefix.
    Launch(String),
    /// The assembled command line exceeds the limit of `CreateProcessW`.
    ///
    /// **It is not dropped at the time the candidates are lined up.** The length is decided only
    /// in combination with the target path, so removing it from the list would make it vanish in a
    /// way whose cause cannot be read — "the app I registered does not appear in the menu". Saying
    /// the reason after choosing lets the user go and fix it.
    TooLong,
    /// Nothing was chosen (`Esc` / a click outside the menu), or an id outside the band.
    Nothing,
}

/// The maximum number of characters of a prefix put on a label (#1919).
///
/// A prefix is free-form "executable path + arguments", so lining it up as it is would spread the
/// menu beyond the screen width. **The middle is elided** because the information needed to tell
/// them apart sits at both ends — the head is the executable's path, and the tail is an argument
/// like `-readonly`; when the same app with different arguments is lined up, **only the tail
/// differs**. With tail elision, such combinations could no longer be told apart.
const MAX_LABEL_CHARS: usize = 64;

/// Opens the selection menu and launches with the chosen prefix (#1919).
///
/// When `build` returns `None` (the menu cannot be made), nothing is launched. It would be
/// unresponsive, so only a record is left — falling here happens only when the menu handle cannot
/// be created, which does not occur in actual operation.
///
/// # Safety
///
/// Call it from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a valid
/// `WindowState` (or null).
pub unsafe fn open(window: HWND, request: OpenWithRequest) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let Some(builder) = build_menu(state, &request) else {
                    log::warn!("could not build the selection menu of apps to open with");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(request))
            },
            |state, cmd, request| {
                match choice(&request, cmd) {
                    OpenWithChoice::Launch(command) => {
                        if let Err(error) =
                            crate::infrastructure::external_app_launch::open_in_external_app(
                                &command,
                                std::slice::from_ref(&request.path),
                            )
                        {
                            FileExecuteController::notify_error(window, &error);
                        }
                    }
                    OpenWithChoice::TooLong => {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(too_long_message(request.origin)));
                        }
                    }
                    OpenWithChoice::Nothing => {}
                }
                // It is fine to finish here because no branch re-enters `wnd_proc` — the launch is
                // one `CreateProcessW`, and a refusal is a toast (our own overlay). Only the
                // failure notification falls to a modal when `ErrorPresenter` has no toast
                // manager, but that is absent only right after startup and when headless, and this
                // popup cannot be opened from there. The same handling as the tree's right-click
                // launching a user command.
                || {}
            },
        );
    }
}

/// The decision for the chosen id (#1919). It starts no process.
///
/// **The index is meaningful only within `request.candidates`.** An id outside the band (0 =
/// nothing selected, the disabled item with the omitted count) falls to `Nothing` here and does not
/// turn into an unrelated command.
fn choice(request: &OpenWithRequest, cmd: usize) -> OpenWithChoice {
    let Some(index) = menu::open_with_cmd_index(cmd) else {
        return OpenWithChoice::Nothing;
    };
    let Some(command) = request.candidates.get(index) else {
        return OpenWithChoice::Nothing;
    };
    if !crate::infrastructure::external_app_launch::fits_command_line(
        command,
        std::slice::from_ref(&request.path),
    ) {
        return OpenWithChoice::TooLong;
    }
    OpenWithChoice::Launch(command.clone())
}

/// The wording that reports the length overrun. It changes per command that showed it (#1919).
fn too_long_message(origin: OpenWithOrigin) -> String {
    match origin {
        OpenWithOrigin::Open => crate::fl!("toast-open-rule-command-too-long"),
        OpenWithOrigin::View => crate::fl!("toast-viewer-command-too-long"),
    }
}

/// Adds the candidates to the popup.
fn build_menu(state: &WindowState, request: &OpenWithRequest) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    let (items, dropped) = menu_items(&request.candidates);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // The id of a disabled item is 0, the same as "nothing was chosen".
            .add_disabled_item(0, &crate::fl!("open-with-truncated", count = dropped));
    }
    Some(builder)
}

/// Builds from the candidates a sequence of (command id, label) and **the number dropped because
/// they did not fit in the band**.
///
/// The id is a running number from the head of the band, and [`choice`] looks up the same
/// sequence. The dropped number is returned because cutting silently would be misread as "all are
/// shown" (the same convention as the user-command launcher).
fn menu_items(candidates: &[String]) -> (Vec<(usize, String)>, usize) {
    let shown = candidates.len().min(menu::OPEN_WITH_CMD_CAPACITY);
    let items = candidates[..shown]
        .iter()
        .enumerate()
        .map(|(index, command)| {
            (
                menu::OPEN_WITH_CMD_FIRST + index,
                numbered_label(index, &display_label(command)),
            )
        })
        .collect();
    (items, candidates.len() - shown)
}

/// Compresses a prefix to a length that fits on a label ([`MAX_LABEL_CHARS`]).
///
/// What is counted is **characters** (`char`), not bytes. Cutting by bytes would split a path that
/// contains Japanese in the middle and panic.
fn display_label(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return command.to_string();
    }
    let head = (MAX_LABEL_CHARS - 1) / 2;
    let tail = MAX_LABEL_CHARS - 1 - head;
    let mut label: String = chars[..head].iter().collect();
    label.push('…');
    label.extend(chars[chars.len() - tail..].iter());
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(candidates: &[&str]) -> OpenWithRequest {
        OpenWithRequest {
            path: PathBuf::from(r"C:\dir\a.md"),
            candidates: candidates.iter().map(|c| (*c).to_string()).collect(),
            origin: OpenWithOrigin::Open,
        }
    }

    /// The id is a running number from the head of the band, and the first 9 labels are numbered
    /// (#1919).
    #[test]
    fn candidates_are_numbered_from_the_start_of_the_band() {
        let (items, dropped) = menu_items(&[
            "a.exe".to_string(),
            "b.exe".to_string(),
            "c.exe".to_string(),
        ]);

        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (menu::OPEN_WITH_CMD_FIRST, "&1 a.exe".to_string()),
                (menu::OPEN_WITH_CMD_FIRST + 1, "&2 b.exe".to_string()),
                (menu::OPEN_WITH_CMD_FIRST + 2, "&3 c.exe".to_string()),
            ]
        );
    }

    /// What does not fit in the band is dropped, and **the dropped number is returned** (no silent
    /// cutting).
    #[test]
    fn candidates_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<String> = (0..menu::OPEN_WITH_CMD_CAPACITY + 3)
            .map(|i| format!("app{i}.exe"))
            .collect();

        let (items, dropped) = menu_items(&many);

        assert_eq!(items.len(), menu::OPEN_WITH_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(
            items.last().map(|(id, _)| *id),
            Some(menu::OPEN_WITH_CMD_LAST),
            "even the last item fits within the band"
        );
    }

    /// The prefix at the chosen index becomes the launch target as it is (#1919).
    #[test]
    fn the_selected_index_picks_the_command_at_that_position() {
        let request = request(&["a.exe", "b.exe", "c.exe"]);

        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::Launch("b.exe".to_string())
        );
    }

    /// Nothing selected (0), outside the band, and an index past the candidates cause nothing
    /// (#1919).
    ///
    /// The point is **not to read `0` as index 0**. `TrackPopupMenu` returns "nothing was chosen"
    /// as 0, so misreading it would launch the first app on `Esc`.
    #[test]
    fn nothing_launches_for_a_non_candidate_command_id() {
        let request = request(&["a.exe"]);

        assert_eq!(choice(&request, 0), OpenWithChoice::Nothing);
        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::Nothing,
            "a position inside the band with no candidate does not launch"
        );
        assert_eq!(
            choice(&request, menu::USER_CMD_FIRST),
            OpenWithChoice::Nothing
        );
    }

    /// An overlong combination is refused after choosing (it is not removed from the candidate
    /// list, #1919).
    #[test]
    fn an_overlong_command_line_is_refused_after_the_choice() {
        let request = OpenWithRequest {
            path: PathBuf::from(r"C:\dir\a.md"),
            candidates: vec!["short.exe".to_string(), "x".repeat(40_000)],
            origin: OpenWithOrigin::Open,
        };

        let (items, _) = menu_items(&request.candidates);
        assert_eq!(
            items.len(),
            2,
            "an overlong candidate is also listed in the menu"
        );
        assert_eq!(
            choice(&request, menu::OPEN_WITH_CMD_FIRST + 1),
            OpenWithChoice::TooLong
        );
    }

    /// A long prefix is elided in the **middle**. Both ends remain, so differing arguments can be
    /// told apart (#1919).
    #[test]
    fn a_long_prefix_is_elided_in_the_middle() {
        let command = format!(r#""C:\{}\viewer.exe" -readonly"#, "d".repeat(80));

        let label = display_label(&command);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.contains('…'), "{label}");
        assert!(label.starts_with(r#""C:\dd"#), "{label}");
        assert!(label.ends_with("-readonly"), "{label}");
    }

    /// The wording of the refusal **changes with the command that showed it** (#1919).
    ///
    /// This single point is the only reason [`OpenWithOrigin`] exists, so even if the
    /// correspondence were swapped the other tests would stay green — it could only be noticed by
    /// how it looks: pressing `X` and being told "The command line is too long to launch the
    /// viewer".
    #[test]
    fn the_refusal_names_the_command_the_menu_came_from() {
        use crate::presentation::dialogs::layout_constants::ftl_message;

        crate::tests::i18n::init_i18n();
        for locale in &crate::presentation::dialogs::layout_constants::catalog_locales() {
            let open = ftl_message(locale, "toast-open-rule-command-too-long");
            let view = ftl_message(locale, "toast-viewer-command-too-long");
            assert_ne!(open, view, "{locale}: the two wordings must differ");
        }

        assert_eq!(
            too_long_message(OpenWithOrigin::Open),
            crate::fl!("toast-open-rule-command-too-long")
        );
        assert_eq!(
            too_long_message(OpenWithOrigin::View),
            crate::fl!("toast-viewer-command-too-long")
        );
    }

    /// Up to exactly the limit is not elided (the boundary).
    #[test]
    fn a_prefix_within_the_budget_is_kept_as_written() {
        let command = "a".repeat(MAX_LABEL_CHARS);

        assert_eq!(display_label(&command), command);
    }

    /// Even a multibyte prefix is cut at **character boundaries** (cutting by bytes panics).
    #[test]
    fn a_multibyte_prefix_is_elided_at_character_boundaries() {
        let command = format!("{}.exe", "あ".repeat(100));

        let label = display_label(&command);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with(".exe"), "{label}");
    }
}
