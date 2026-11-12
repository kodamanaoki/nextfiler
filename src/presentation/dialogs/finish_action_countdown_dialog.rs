//! The countdown for the finish action (#1460).
//!
//! Runs the reserved power operation (sleep / hibernate / shutdown) [`COUNTDOWN_SECONDS`] seconds
//! after the jobs of all windows have settled. [Run now] runs it without waiting, and [Cancel]
//! cancels the whole reservation. If nobody does anything, it runs when the remaining time reaches
//! 0 seconds.
//!
//! # Any destruction other than closing itself is a cancel
//!
//! This window is owned by the main window (an owned popup), so it is destroyed together with the
//! main window. Then only `on_destroy` is passed through, and neither a cancel nor a run happens.
//! If only the reservation remained, the countdown would appear unexpectedly later, when some other
//! copy finishes, without being shown in any combo box. So if the window is destroyed without the
//! mark that it closed itself (cancel / run / abort), the reservation is removed as a cancel.
//!
//! # It must be modeless
//!
//! The same reason as the job list (`job_list_dialog`). Even while it is open, submitting and
//! completing jobs goes on (the next step of the queue, a newly started copy), so it must keep
//! processing `AppMessage`, and opening it in a modal loop would re-enter across `&mut
//! WindowState`.
//!
//! # Reviewing every second
//!
//! The decision is made by [`finish_action::tick_decision`] (a pure function). All of its material
//! can be read without peeking into `WindowState` — the reservation and "whether all windows have
//! settled" come from the ledger, and whether a modal is open from the enabled state of the main
//! window.
//!
//! - The reservation was removed, or a job started running again → close the window and go back to
//!   waiting (the reservation is kept. The next time all windows settle, the ledger posts the
//!   review again).
//! - Any main window is disabled by a modal → stop the seconds. The power is not turned off while a
//!   screen that disables the main window and waits for the user's decision (an error, a transfer
//!   report, a sync preview) is showing. **A modal whose owner is not the main window does not
//!   disable the main window, so this decision does not apply to it.**
//! - 0 seconds → run.
//!
//! [`COUNTDOWN_SECONDS`]: crate::presentation::windows::finish_action::COUNTDOWN_SECONDS
//! [`finish_action::tick_decision`]: crate::presentation::windows::finish_action::tick_decision

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, DestroyWindow, GetDlgItem, IsChild, IsDialogMessageW, IsWindow, KillTimer,
    MSG, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

use crate::domain::finish_action::FinishAction;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::finish_action::{self, COUNTDOWN_SECONDS, Tick};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// The timer that fires every second (in the namespace of this window itself).
const TICK_TIMER_ID: usize = 1;
const TICK_INTERVAL_MS: u32 = 1000;

/// A private message asking the open window to "count again" ([`open`] sends it to the existing
/// window). It is sent only to the class of this window.
const WM_FINISH_RESTART: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

const ID_MESSAGE: i32 = 100;
const ID_BTN_EXECUTE_NOW: i32 = 101;
/// Cancel. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received under this id.
const ID_BTN_CANCEL: i32 = id::ID_CANCEL;

// Layout (based on 96 DPI).
const DIALOG_CLIENT_WIDTH: i32 = 440;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const MESSAGE_Y: i32 = 16;
/// The body is 4 lines tall: its two sentences each wrap once in de (#2988).
const MESSAGE_H: i32 = 80;
const BUTTON_AREA_TOP: i32 = MESSAGE_Y + MESSAGE_H + 14;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The widths of [Run now] and [Cancel] (96 DPI) (#2988), and Run now is 148 for fr (#3020); pinned by
/// `finish_action_countdown_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 2] = [148, 96];
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// Where the font is handed out, and where controls are re-placed when the DPI changes (they must
/// be the same set).
const ALL_CONTROL_IDS: [i32; 3] = [ID_MESSAGE, ID_BTN_EXECUTE_NOW, ID_BTN_CANCEL];

fn control_layout(dpi: u32) -> [(i32, i32, i32, i32, i32); ALL_CONTROL_IDS.len()] {
    let btn_xs =
        DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
    [
        (
            ID_MESSAGE,
            s(MARGIN_H, dpi),
            s(MESSAGE_Y, dpi),
            s(CONTENT_W, dpi),
            s(MESSAGE_H, dpi),
        ),
        (
            ID_BTN_EXECUTE_NOW,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            s(BUTTON_WIDTHS[0], dpi),
            s(BUTTON_H, dpi),
        ),
        (
            ID_BTN_CANCEL,
            btn_xs[1],
            s(BUTTON_Y, dpi),
            s(BUTTON_WIDTHS[1], dpi),
            s(BUTTON_H, dpi),
        ),
    ]
}

thread_local! {
    /// The `HWND` of the open countdown (0 if there is none). The window stores it in `WM_CREATE`
    /// and clears it in `WM_DESTROY` (held the same way as `job_list_dialog`).
    static ACTIVE: Cell<isize> = const { Cell::new(0) };
}

/// The `HWND` of the open countdown, if there is one.
pub fn active() -> Option<HWND> {
    let raw = ACTIVE.with(|a| a.get());
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut _);
    // SAFETY: A window this module created. Whether it is already destroyed is also checked with
    // the OS.
    unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
}

/// Pre-processing for the message loop (called from `ui_thread`). Makes `Tab` and `Esc` work.
/// It lets a message through only when its target is this window or its children (the same as
/// `job_list_dialog::pretranslate`).
pub fn pretranslate(message: &MSG) -> bool {
    let Some(window) = active() else {
        return false;
    };
    let target = message.hwnd;
    // SAFETY: Both are valid window handles.
    let mine = target == window || unsafe { IsChild(window, target) }.as_bool();
    // SAFETY: `window` is a window of our own whose liveness was checked.
    mine && unsafe { IsDialogMessageW(window, message) }.as_bool()
}

/// Destroys the window.
///
/// **Does not use `DialogHelper::restore_parent_and_close`.** That one is for a modal that had
/// disabled its parent, and it re-enables the parent when no holder remains in the ledger of
/// `modal_parent`. This window has not disabled the parent, and it **can be closed while another
/// modal (something not in the ledger, such as the system `MessageBox`) is disabling the main
/// window** — re-enabling it then would make the main window start working behind the screen that
/// is waiting for an answer.
fn close_window(window: HWND) {
    // SAFETY: A window of our own. `dialog_wnd_proc` cleans up `WM_DESTROY` outside the borrow.
    unsafe {
        let _ = DestroyWindow(window);
    }
}

/// The display name of the operation (the same word as in the combo box of the progress dialog).
pub fn action_label(action: FinishAction) -> String {
    match action {
        FinishAction::None => crate::fl!("finish-action-none"),
        FinishAction::Sleep => crate::fl!("finish-action-sleep"),
        FinishAction::Hibernate => crate::fl!("finish-action-hibernate"),
        FinishAction::Shutdown => crate::fl!("finish-action-shutdown"),
    }
}

/// The body. While stopped, the reason is added.
fn message_text(action: FinishAction, remaining: u32, paused: bool) -> String {
    let action = action_label(action);
    if paused {
        crate::fl!(
            "finish-action-countdown-paused",
            action = action,
            seconds = remaining
        )
    } else {
        crate::fl!(
            "finish-action-countdown",
            action = action,
            seconds = remaining
        )
    }
}

struct DialogState {
    action: FinishAction,
    remaining: u32,
    paused: bool,
    /// Where to post a failure notice (the main window).
    owner: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    /// Whether the window closed itself (cancel / run / abort). If `on_destroy` is reached with
    /// this not set, the window was destroyed together with its owner and is treated as a cancel
    /// (the module comment).
    closed_on_purpose: bool,
    /// The generation of the ledger when counting started ([`finish_action::generation`]). If it
    /// has changed by the time of the review, a job ran during that second (including a short job
    /// that started and finished).
    generation: u64,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let layout = control_layout(dpi);
        ControlBuilder::new(window, dpi)
            .text(&message_text(self.action, self.remaining, self.paused))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[0].1, layout[0].2, layout[0].3, layout[0].4)
            .id(ID_MESSAGE)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("finish-action-execute-now"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[1].1, layout[1].2, layout[1].3, layout[1].4)
            .id(ID_BTN_EXECUTE_NOW)
            .build()?;
        // The default button is the cancel side, so that `Enter` does not turn the power off by
        // mistake.
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        BS_DEFPUSHBUTTON as u32,
                    ),
            )
            .group_member(GroupMember::Button)
            .rect_raw(layout[2].1, layout[2].2, layout[2].3, layout[2].4)
            .id(ID_BTN_CANCEL)
            .build()?;
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    fn update_message(&self, window: HWND) {
        // SAFETY: A child control of our own.
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_MESSAGE) {
                let _ = SetWindowTextW(
                    ctrl,
                    &HSTRING::from(message_text(self.action, self.remaining, self.paused)),
                );
            }
        }
    }

    /// Closes by its own will. Sets the mark first so that `on_destroy` does not mistake it for a
    /// cancel.
    fn close(&mut self, window: HWND) {
        self.closed_on_purpose = true;
        close_window(window);
    }

    /// Removes the reservation and closes (a cancel).
    fn cancel(&mut self, window: HWND) {
        finish_action::set_reservation(FinishAction::None);
        log::info!("finish action: cancelled from countdown");
        self.close(window);
    }

    /// Removes the reservation, closes the window, and then runs.
    ///
    /// **Close first, then run** — a shutdown accepts the request and returns, but a sleep does not
    /// return until the machine resumes. If it ran first, the countdown would remain on the screen
    /// after resuming.
    fn execute(&mut self, window: HWND) {
        let action = self.action;
        let owner = self.owner;
        finish_action::set_reservation(FinishAction::None);
        self.close(window);
        if let Err(e) = crate::infrastructure::power::execute(action) {
            log::error!("finish action: {action:?} failed: {e}");
            post_app_message(
                owner,
                AppMessage::FinishActionNotice {
                    message: crate::fl!(
                        "finish-action-failed",
                        action = action_label(action),
                        detail = e.message()
                    ),
                },
            );
        }
    }

    /// The decision starting from `remaining` seconds left ([`finish_action::tick_decision`]). The
    /// material is gathered in this one place — so that the review every second and [Run now]
    /// decide by the same conditions.
    fn decide(&self, remaining: u32) -> Tick {
        finish_action::tick_decision(
            remaining,
            finish_action::reservation() == self.action,
            finish_action::all_idle() && finish_action::generation() == self.generation,
            finish_action::any_main_window_disabled(),
        )
    }

    /// [Run now]. **Runs only after passing the same conditions as the review** (PR#2665 review
    /// P1).
    ///
    /// The abort caused by jobs resuming is delayed until the review every second, so running
    /// unconditionally could turn the power off even in the middle of writing a copy started in
    /// another window, or right after the reservation was canceled. If the conditions have
    /// collapsed, it does not run — if a job ran or the reservation changed, it closes and goes
    /// back to waiting (the same as the abort of the review), and if a modal waiting for a decision
    /// is open, it does nothing.
    fn execute_now(&mut self, window: HWND) {
        match self.decide(1) {
            Tick::Execute => self.execute(window),
            Tick::Abort => {
                log::info!("finish action: run-now refused (jobs resumed or reservation changed)");
                self.close(window);
            }
            Tick::Pause | Tick::Continue(_) => {
                log::info!("finish action: run-now refused while a modal is open");
            }
        }
    }

    fn on_tick(&mut self, window: HWND) {
        let decision = self.decide(self.remaining);
        match decision {
            Tick::Abort => {
                log::info!(
                    "finish action: countdown aborted (jobs resumed or reservation changed)"
                );
                self.close(window);
            }
            Tick::Pause => {
                if !self.paused {
                    self.paused = true;
                    self.update_message(window);
                }
            }
            Tick::Continue(left) => {
                self.remaining = left;
                self.paused = false;
                self.update_message(window);
            }
            Tick::Execute => self.execute(window),
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        ACTIVE.with(|a| a.set(window.0 as isize));
        // SAFETY: Sets a timer on itself. It is always killed in `WM_DESTROY`.
        unsafe {
            let _ = SetTimer(Some(window), TICK_TIMER_ID, TICK_INTERVAL_MS, None);
        }
        log::info!(
            "finish action: countdown started ({:?}, {}s)",
            self.action,
            self.remaining
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_BTN_EXECUTE_NOW => self.execute_now(window),
            // `Esc` (`IDCANCEL`) is also a cancel. `Enter` (`IDOK`) falls to the default button,
            // i.e. a cancel.
            ID_BTN_CANCEL | id::ID_OK => self.cancel(window),
            _ => {}
        }
        LRESULT(0)
    }

    /// The close button (×) is also a cancel. If it closed silently and left only the reservation,
    /// it would run unexpectedly the next time all windows settle.
    fn on_close(&mut self, window: HWND) -> LRESULT {
        self.cancel(window);
        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            self.h_font = new_font;
            if let Some(old) = self.owned_font.replace(new_font) {
                // SAFETY: A font we created and only we held.
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        // SAFETY: Moves the window to the rectangle the OS suggests and re-places the children at
        // the new scale. To repaint the band, the whole window is invalidated at the end (the doc
        // of `job_list_dialog::on_dpi_changed`).
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (ctrl_id, x, y, w, h) in control_layout(new_dpi) {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        // SAFETY: Kills the timer set in `on_create`.
        unsafe {
            let _ = KillTimer(Some(window), TICK_TIMER_ID);
        }
        if let Some(font) = self.owned_font.take() {
            // SAFETY: A font of our own that `on_dpi_changed` created.
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        ACTIVE.with(|a| a.set(0));
        if !self.closed_on_purpose {
            log::info!("finish action: countdown destroyed with its owner; reservation cancelled");
            finish_action::set_reservation(FinishAction::None);
            // From the user's point of view "closing the window" and "dropping the power operation"
            // are different actions, so this is reported in a window that remains (the owner
            // window is destroyed right after this).
            finish_action::notify_other_window(
                self.owner,
                crate::fl!(
                    "finish-action-cancelled-window-closed",
                    action = action_label(self.action)
                ),
            );
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_TIMER if wparam.0 == TICK_TIMER_ID => {
                self.on_tick(window);
                Some(LRESULT(0))
            }
            // A job ran and finished while the window was open ([`open`]). Count again from the
            // moment all windows settled — to keep "60 seconds after all jobs finish".
            WM_FINISH_RESTART => {
                // The operation is also replaced with the latest one (PR#2665 review P2). This is
                // reached when the reservation is changed while the window is open and then the
                // jobs finish. If the old operation were kept, it would close at the next review
                // because it disagrees with the reservation, and since all windows have already
                // settled, the review would never be posted again.
                if let Some(action) = FinishAction::from_index(wparam.0) {
                    self.action = action;
                }
                self.remaining = COUNTDOWN_SECONDS;
                self.generation = finish_action::generation();
                self.paused = false;
                self.update_message(window);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// Opens the countdown (**modeless**, topmost).
///
/// If it is already open, no new window is created; the open one is made to **count again with the
/// latest operation** and is brought to the front. A review reaches an open window only when a job
/// ran and finished while it was open (the ledger posts only on the transition to settled), and
/// then it is by specification to count 60 seconds again from the moment it settled.
pub fn open(owner: HWND, action: FinishAction, h_font: HFONT) {
    if let Some(existing) = active() {
        // SAFETY: A window of our own whose liveness was checked.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                existing,
                WM_FINISH_RESTART,
                Some(WPARAM(action.index())),
                None,
            );
            let _ = SetForegroundWindow(existing);
        }
        return;
    }

    // SAFETY: `owner` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(owner) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        action,
        remaining: COUNTDOWN_SECONDS,
        paused: false,
        owner,
        h_font,
        owned_font: None,
        dpi,
        closed_on_purpose: false,
        generation: finish_action::generation(),
    }));
    // A watcher that tells where ownership went when creation fails (the same as
    // `job_list_dialog::open`).
    let ownership = Rc::downgrade(&state);
    let state_ptr = Rc::into_raw(state);

    if let Err(e) = DialogHelper::register_and_create_window(WindowCreateParams {
        parent: owner,
        class_name: w!("NextFilerFinishActionWindow"),
        title: &crate::fl!("finish-action-countdown-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        // Placed topmost so that it is not hidden under the windows of other applications (so that
        // when a user who walked away leaving the machine unattended comes back, the window that
        // can cancel is not hidden). **Minimizing the main window hides it too, as an owned
        // window** (`WS_EX_TOPMOST` only changes the Z order). The countdown goes on meanwhile.
        ex_style: WINDOW_EX_STYLE::default() | WS_EX_TOPMOST,
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    }) {
        log::error!("Failed to create the finish action countdown: {e}");
        if ownership.strong_count() > 0 {
            // SAFETY: A strong reference remains, i.e. nobody has reclaimed it. Returns it only
            // once.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every caption fits the control that shows it, in every catalog (#2988): the two buttons and
    /// the body with the longest action of de.
    #[test]
    fn finish_action_countdown_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_label_with_samples_fits_in_every_catalog,
        };

        assert_button_fits_in_every_catalog("finish-action-execute-now", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-cancel", BUTTON_WIDTHS[1]);
        for key in ["finish-action-countdown", "finish-action-countdown-paused"] {
            assert_label_with_samples_fits_in_every_catalog(
                key,
                &[("action", "Energiesparmodus")],
                DIALOG_CLIENT_WIDTH - MARGIN_H * 2,
                MESSAGE_H,
            );
        }
    }

    #[test]
    fn every_control_is_both_fonted_and_relaid_out() {
        for dpi in [96u32, 144] {
            let mut laid: Vec<i32> = control_layout(dpi).iter().map(|e| e.0).collect();
            laid.sort_unstable();
            let mut all = ALL_CONTROL_IDS.to_vec();
            all.sort_unstable();
            assert_eq!(laid, all);
        }
    }

    #[test]
    fn message_names_the_action_and_seconds() {
        crate::tests::i18n::init_i18n();
        let text = message_text(FinishAction::Shutdown, 42, false);
        assert!(text.contains("42"), "{text}");
        assert!(
            text.contains(&action_label(FinishAction::Shutdown)),
            "{text}"
        );
        let paused = message_text(FinishAction::Shutdown, 42, true);
        assert_ne!(text, paused, "the reason is added while stopped");
    }

    /// Reserves a shutdown and opens the countdown. It is given no owner window
    /// (`register_and_create_window` creates a window even without a parent; the same as the
    /// progress dialog test).
    fn open_with_shutdown() -> HWND {
        finish_action::reset_for_test();
        finish_action::set_reservation(FinishAction::Shutdown);
        open(HWND::default(), FinishAction::Shutdown, HFONT::default());
        active().expect("the countdown is not open")
    }

    fn send(window: HWND, message: u32, wparam: usize) {
        // SAFETY: Sends synchronously to a live window of our own.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                window,
                message,
                Some(WPARAM(wparam)),
                Some(LPARAM(0)),
            );
        }
    }

    /// **Every entry point of a cancel ([Cancel] = `Esc`, `Enter`, ×) removes the reservation and
    /// closes.**
    ///
    /// If any of them only closed and left the reservation, the power would go off unexpectedly the
    /// next time all windows settle. If `Enter` leaned toward the run side, the user in front of
    /// the machine would turn the power off by mistake.
    #[test]
    fn every_way_to_dismiss_the_countdown_cancels_the_reservation() {
        use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_COMMAND};

        for (how, message, wparam) in [
            ("[Cancel] / Esc", WM_COMMAND, ID_BTN_CANCEL as usize),
            ("Enter", WM_COMMAND, id::ID_OK as usize),
            ("×", WM_CLOSE, 0),
        ] {
            let window = open_with_shutdown();
            send(window, message, wparam);
            assert!(active().is_none(), "{how}: the window is not closed");
            assert_eq!(
                finish_action::reservation(),
                FinishAction::None,
                "{how}: the reservation remains"
            );
        }
        finish_action::reset_for_test();
    }

    /// **If it is destroyed together with its owner window, the reservation is removed as a
    /// cancel.**
    ///
    /// Closing the main window destroys this window too, and then only `on_destroy` is passed
    /// through. If the reservation remained, the countdown would appear later when some other copy
    /// finishes, without showing in any combo box.
    #[test]
    fn destroying_the_countdown_from_outside_cancels_the_reservation() {
        let window = open_with_shutdown();
        // It is opened without a parent, so if visible it would appear at the top left of the
        // screen during CI (#2682. That the topmost flag is dropped is pinned by the test on the
        // `dialog_helper` side).
        // SAFETY: Only queries a live window of our own.
        let visible =
            unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }.as_bool();
        assert!(
            !visible,
            "the countdown opened by the test is showing on the screen"
        );
        // SAFETY: Destroys our own window from outside (as with the destruction of an owner window,
        // only `on_destroy` runs).
        unsafe {
            let _ = DestroyWindow(window);
        }
        assert!(active().is_none());
        assert_eq!(finish_action::reservation(), FinishAction::None);
        finish_action::reset_for_test();
    }

    /// **When jobs start running again, the window closes but the reservation remains.**
    ///
    /// If the reservation were removed too, the reservation of a user who started the next copy
    /// during the countdown would silently disappear, and the power would not go off at night.
    #[test]
    fn a_tick_while_jobs_are_running_closes_the_window_but_keeps_the_reservation() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1463 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert!(
            active().is_none(),
            "the window remains although jobs are running"
        );
        assert_eq!(
            finish_action::reservation(),
            FinishAction::Shutdown,
            "the abort removed the reservation"
        );
        finish_action::reset_for_test();
    }

    /// **A short job that started and finished between two reviews is also counted as "ran".**
    ///
    /// At the time of the review it looks settled, so looking only at the state would proceed to
    /// run with 1 second left, and "60 seconds after all jobs finish" would be broken.
    #[test]
    fn a_job_that_started_and_finished_between_ticks_aborts_the_countdown() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1465 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);
        state.ui.processing_tasks_count = 0;
        finish_action::sync_window(&state);
        assert!(
            finish_action::all_idle(),
            "premise: it looks settled at the time of the review"
        );

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert!(active().is_none(), "missed the job that ran in between");
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        finish_action::reset_for_test();
    }

    /// **When a request to open arrives at an open window, it counts again from 60 seconds.**
    #[test]
    fn reopening_restarts_the_countdown() {
        crate::tests::i18n::init_i18n();
        let window = open_with_shutdown();
        send(window, WM_TIMER, TICK_TIMER_ID);
        send(window, WM_TIMER, TICK_TIMER_ID);
        let text_of = |w: HWND| {
            // SAFETY: A child of a live window of our own.
            let ctrl = unsafe { GetDlgItem(Some(w), ID_MESSAGE) }.expect("no body");
            let mut buf = [0u16; 512];
            let n =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(ctrl, &mut buf) };
            String::from_utf16_lossy(&buf[..n as usize])
        };
        assert!(text_of(window).contains("58"), "{}", text_of(window));

        open(HWND::default(), FinishAction::Shutdown, HFONT::default());
        assert_eq!(active(), Some(window), "created a second window");
        assert!(text_of(window).contains("60"), "{}", text_of(window));
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }

    /// **[Run now] also passes the same conditions as the review** (PR#2665 review P1).
    ///
    /// If it is pressed while jobs are running again, it does not run; it closes and goes back to
    /// waiting (the reservation is kept). Running would return the reservation to "do nothing", so
    /// the reservation still being there shows that it did not run.
    #[test]
    fn run_now_is_refused_while_jobs_are_running() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1468 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);

        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_EXECUTE_NOW as usize,
        );
        assert!(
            active().is_none(),
            "the window remains although jobs are running"
        );
        assert_eq!(
            finish_action::reservation(),
            FinishAction::Shutdown,
            "it proceeded to run although jobs are running"
        );
        finish_action::reset_for_test();
    }

    /// **A window reused after the reservation was changed counts again with the new operation**
    /// (PR#2665 review P2).
    ///
    /// If the old operation were kept, it would close at the next review because it disagrees with
    /// the reservation, and since all windows have already settled, the review would never come
    /// again — the reservation would remain and never fire.
    #[test]
    fn reopening_with_a_changed_reservation_switches_the_action() {
        let window = open_with_shutdown();
        finish_action::set_reservation(FinishAction::Sleep);
        open(HWND::default(), FinishAction::Sleep, HFONT::default());
        assert_eq!(active(), Some(window), "created a second window");

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert_eq!(
            active(),
            Some(window),
            "closed because the old operation disagreed with the reservation"
        );
        assert_eq!(finish_action::reservation(), FinishAction::Sleep);
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }

    /// **While still settled, it only advances by one second, and the window and the reservation
    /// stay as they are.** (The control for the tests above. It catches a regression where
    /// `on_tick` mixes up the material and always closes.)
    #[test]
    fn a_tick_while_idle_counts_down_without_closing() {
        let window = open_with_shutdown();
        send(window, WM_TIMER, TICK_TIMER_ID);
        assert_eq!(active(), Some(window));
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }
}
