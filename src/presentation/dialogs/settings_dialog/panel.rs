use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::domain::config::AppConfig;

/// The message by which a panel asks the dialog itself to "open this category (`wParam` = the index
/// into [`CATEGORIES`](super::category::CATEGORIES))" (#2809).
///
/// It is used so that the "All Settings" can jump from a read-only key to the dedicated panel. A
/// panel does not own the dialog's tree or the other panels, so the dialog itself receives the
/// request and switches the selection. Switching in the middle of `on_command` would fold up the
/// panel's own display, so the message is **posted, not sent** (`PostMessageW`).
pub const WM_SETTINGS_OPEN_CATEGORY: u32 = WM_APP + 1;

/// The common interface that represents one category of the settings dialog (a panel in the right
/// pane).
///
/// Each panel holds the HWNDs of its own controls internally and handles reading and writing
/// values, repositioning, applying the font and processing commands by itself. `settings_dialog.rs`
/// holds a `Vec<Box<dyn SettingsPanel>>` and only has to iterate over it through this trait for the
/// OK press, a DPI change and commands (it does not need to hold individual HWNDs flat, or to line
/// up procedural reads and writes for every panel).
pub trait SettingsPanel {
    /// The HWND of the container panel. Used to switch show/hide when the tree selection changes.
    fn container(&self) -> HWND;

    /// Writes the values of the controls to `config`. A parent or grouping panel that has no
    /// values does nothing.
    ///
    /// **It must have no side effects**: no DPAPI, no registry, no message boxes, and no rewriting
    /// of controls or drafts. It only reads the controls (and drafts) and writes into `config`,
    /// because the dialog also calls it on a scratch config to detect unapplied changes, so it may
    /// be called any number of times. Side effects belong in [`after_save`](Self::after_save).
    ///
    /// **A panel that touches the same config section as another panel does clone-modify-write.**
    /// Example: `let mut gd = config.google_drive.clone().unwrap_or_default(); gd.client_id = …;`.
    /// Replacing the whole section (`config.google_drive = Some(GoogleDriveConfig { … })`) would
    /// wipe out the results of the other panels that write other fields of the same section (the
    /// `client_id` of Google Drive and the `enabled` of cloud in general, the `mode` of the theme
    /// and the `font_family` of the font), and **which one wins would depend on the scan order =
    /// the order of [`CATEGORIES`](super::category::CATEGORIES)**. Thanks to this convention,
    /// reordering the categories does not change the saved result.
    fn write_to_config(&self, _config: &mut AppConfig) {}

    /// Before OK saves, confirms the input that is not yet confirmed (#2809). If there is input
    /// that cannot be accepted, shows the reason in the panel and returns `false`, and the dialog
    /// itself moves to that panel **without saving and without closing**.
    ///
    /// [`write_to_config`](Self::write_to_config) cannot return a failure, so rejecting there would
    /// leave the reason only in the log, and the input would vanish while it looks to the user as
    /// if it had been saved. The default does nothing.
    fn commit_pending(&self) -> bool {
        true
    }

    /// Called by the dialog right after the config was saved successfully (#3002).
    ///
    /// A panel that mirrors shared in-memory state (the bookmarks) edits a private draft and
    /// applies its edits to the shared state here, then makes the saved values its new baseline.
    /// It is not called on Cancel, nor when the save fails. The default does nothing.
    ///
    /// A panel also persists here the state that is not in the config (secrets, the registry) and
    /// makes the saved values its new baseline. It is called after every successful save (OK and
    /// Apply), so the dialog may stay open afterwards and the panel keeps being used.
    ///
    /// `saved` is the config just written to the file: what every panel's write produced on top
    /// of the freshly loaded config. A panel that writes only what differs from its baseline
    /// moves the baseline to what it saved here.
    fn after_save(&self, _saved: &AppConfig) {}

    /// Returns `true` when state outside the config (what [`write_to_config`](Self::write_to_config)
    /// cannot show) differs from the panel's baseline: the value when the panel was opened, or the
    /// one saved by the last [`after_save`](Self::after_save). The default is `false`.
    ///
    /// Like `write_to_config`, it must be side-effect free.
    fn has_unsaved_changes(&self) -> bool {
        false
    }

    /// Repositions the controls inside the panel when the DPI changes.
    fn reposition(&self, _dpi: u32) {}

    /// Applies the font recreated by a DPI change to the controls of this panel.
    fn apply_font(&self, _font: HFONT) {}

    /// Returns `true` if it handled the WM_COMMAND (`false` if not).
    /// Overridden only by panels that have buttons and the like (bookmarks and viewer).
    ///
    /// `code` is the notification code (the HIWORD of `wParam`). The `WM_COMMAND` inside a panel is
    /// forwarded to the dialog itself, together with `wparam`, by the subclass of
    /// [`forwards_commands`](Self::forwards_commands), so the original notification code reaches
    /// here. **An arm that picks up the id of a list, combo box or input field must always narrow
    /// by it** — otherwise the same arm also runs for notifications sent for a reason other than a
    /// selection change, such as `LBN_SETFOCUS` / `LBN_KILLFOCUS` (#1946).
    ///
    /// **What is narrowed is the body of the arm, not the arm itself.** If it returned `false` (not
    /// handled) when the notification code does not match, the id would flow on to the
    /// `on_command` of the following panels, and when ids overlap between panels it would wrongly
    /// wake another panel. If the id is its own, return `true` and gatekeep the side effect with
    /// `code`.
    fn on_command(&self, _window: HWND, _id: i32, _code: u32) -> bool {
        false
    }

    /// Returns `true` if it handled the `LVN_ITEMCHANGED` forwarded from a ListView inside the
    /// panel (#1409).
    ///
    /// Only this one notification is forwarded (the subclass of
    /// [`forwards_commands`](Self::forwards_commands) sends it to the dialog itself, and then
    /// also passes it to the container's default handling). Intercepting `WM_NOTIFY` wholesale
    /// would stop notifications whose return value matters (such as the header's `NM_CUSTOMDRAW`)
    /// from reaching the default handling. `id` is the id of the control that sent the
    /// notification.
    fn on_list_item_changed(&self, _window: HWND, _id: i32) -> bool {
        false
    }

    /// Whether the container of this panel needs to be subclassed so that the `WM_COMMAND` inside
    /// the panel is forwarded to the dialog itself.
    ///
    /// The `WM_COMMAND` of a child button stops at the container, and without the forwarding it
    /// does not reach [`on_command`](Self::on_command) (= pressing the button does nothing).
    /// **A panel that overrides [`on_command`](Self::on_command) must also return `true` here.**
    /// The two are placed in the same `impl` block because, if the forwarding targets were held in
    /// an index list on the `settings_dialog.rs` side, every added panel would require fixing two
    /// distant places, and forgetting one would silently break it in the form "there is a button
    /// but nothing happens when it is pressed".
    ///
    /// The default is `false` because forwarding notifications other than the button's, such as
    /// the `EN_CHANGE` of an `EDIT`, to the dialog itself could wrongly wake the `on_command` of
    /// another panel when ids overlap between panels.
    fn forwards_commands(&self) -> bool {
        false
    }
}

/// An empty panel for a parent or grouping category that has no controls.
///
/// A container that only receives the show/hide for a group on the tree (a node directly under the
/// root, such as "General", "View" and "Network").
pub struct EmptyPanel {
    container: HWND,
}

impl EmptyPanel {
    pub fn new(container: HWND) -> Self {
        Self { container }
    }
}

impl SettingsPanel for EmptyPanel {
    fn container(&self) -> HWND {
        self.container
    }
}

#[cfg(test)]
pub mod test_support {
    //! Scaffolding for measuring the keyboard reachability of a panel with **real HWNDs** (#1681).
    //!
    //! The container is created by the same [`DialogState::create_panel_container`] as in
    //! production. If the test side reassembled a `ControlBuilder`, only that part would be built
    //! correctly, and the test would stay green even if `hosts_controls()` were dropped from the
    //! implementation (the form hit in #1667, where a mock takes over the gatekeeper's job).

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::HFONT;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetDlgItem, GetNextDlgGroupItem, GetNextDlgTabItem,
        WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use crate::presentation::constants::id;
    use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
    use crate::presentation::dialogs::dialog_helper::DialogHelper;
    use crate::presentation::dialogs::settings_dialog::layout::ID_PANEL_BASE;

    /// A window for verification that builds the dialog itself, the starting point of the cycle,
    /// the container of a category panel and the button row.
    ///
    /// That the dialog itself is not a registered class is the same as the real one; what
    /// `IsDialogMessageW` looks at is not the class but the styles of the children, so this is
    /// enough.
    ///
    /// The button row (OK, Cancel, Apply) is built too because **the outside of the panel can be
    /// where an arrow key goes** (#1697). If only the inside of the container were built, even a
    /// group that extends past the container would go unnoticed, since there would be "nowhere to
    /// go". It calls the same `create_ok_cancel_buttons` and `create_apply_button` as the real
    /// dialog.
    pub struct PanelHost {
        host: HWND,
        start: HWND,
        container: HWND,
        ok: HWND,
        cancel: HWND,
        apply: HWND,
    }

    impl PanelHost {
        /// Equivalent to a category that is shown.
        pub fn visible() -> Self {
            Self::build(true)
        }

        /// Equivalent to a category that is not selected (the container is invisible).
        pub fn hidden() -> Self {
            Self::build(false)
        }

        fn build(visible: bool) -> Self {
            let host = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP | WS_CLIPCHILDREN,
                    0,
                    0,
                    600,
                    500,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("cannot create the verification window");

            // The starting point of the cycle. Created before the container (the Z order is the
            // cycle order). In the real dialog the category tree comes at this position.
            let start = ControlBuilder::new(host, 96)
                .class(w!("EDIT"))
                .rect(0, 0, 80, 24)
                .build()
                .expect("cannot create the starting control");

            let container = super::super::DialogState::create_panel_container(
                host,
                96,
                ID_PANEL_BASE,
                (100, 0, 480, 460),
                visible,
            )
            .expect("cannot create the panel container");

            // Build in the same order as the real dialog (tree -> panel container -> button row).
            // The Z order is the cycle order, so creating the button row first would change the
            // shape being measured from the real one.
            DialogHelper::create_ok_cancel_buttons(host, 0, 470, 120, 470, HFONT::default(), 96)
                .expect("cannot create OK / Cancel");
            let apply = super::super::DialogState::create_apply_button(
                host,
                240,
                470,
                HFONT::default(),
                96,
            )
            .expect("cannot create Apply");
            let button = |ctrl_id: i32| {
                unsafe { GetDlgItem(Some(host), ctrl_id) }.expect("button not found")
            };

            Self {
                host,
                start,
                container,
                ok: button(id::ID_OK),
                cancel: button(id::ID_CANCEL),
                apply,
            }
        }

        /// The parent handed to the panel factory function.
        pub fn container(&self) -> HWND {
            self.container
        }

        /// The starting point of the cycle (equivalent to the real category tree).
        pub fn start(&self) -> HWND {
            self.start
        }

        /// The button row. Used to measure whether the panel's group extends this far.
        pub fn ok(&self) -> HWND {
            self.ok
        }

        pub fn cancel(&self) -> HWND {
            self.cancel
        }

        /// Apply (#3003). Created disabled, as in the real dialog.
        pub fn apply(&self) -> HWND {
            self.apply
        }

        /// Looks up a control on the container by id.
        pub fn control(&self, id: i32) -> HWND {
            unsafe { GetDlgItem(Some(self.container), id) }
                .unwrap_or_else(|_| panic!("no control with id={id} in the container"))
        }

        /// Lists the controls on the container in the order they were created (= Z order = cycle
        /// order).
        pub fn controls(&self) -> Vec<HWND> {
            use windows::Win32::UI::WindowsAndMessaging::{GW_CHILD, GW_HWNDNEXT, GetWindow};

            let mut out = Vec::new();
            let mut cur = unsafe { GetWindow(self.container, GW_CHILD) };
            while let Ok(hwnd) = cur {
                out.push(hwnd);
                cur = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
            }
            out
        }

        /// Whether the window is inside the container (whether the arrow key's destination has not
        /// gone outside the panel).
        pub fn is_inside_panel(&self, hwnd: HWND) -> bool {
            use windows::Win32::UI::WindowsAndMessaging::GetParent;

            unsafe { GetParent(hwnd) }.is_ok_and(|parent| parent == self.container)
        }

        /// Adds one control to the container (for measuring only the reachability without building
        /// a panel).
        pub fn add_control(&self, class: PCWSTR, id: i32) -> HWND {
            ControlBuilder::new(self.container, 96)
                .class(class)
                .rect(0, 0, 80, 24)
                .id(id)
                .build()
                .expect("cannot create the control")
        }

        /// Adds one that belongs to the same group as the previous control (the second and later
        /// members of a radio group).
        pub fn add_group_member(&self, class: PCWSTR, id: i32) -> HWND {
            ControlBuilder::new(self.container, 96)
                .class(class)
                .group_member(GroupMember::Radio)
                .rect(0, 0, 80, 24)
                .id(id)
                .build()
                .expect("cannot create the control")
        }

        /// The same function that `IsDialogMessageW` uses to decide where Tab goes.
        pub fn next_tab_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgTabItem(self.host, Some(from), false) }.expect("no cycle target")
        }

        /// The same function that `IsDialogMessageW` uses to decide where the arrow keys (→ / ↓)
        /// go.
        pub fn next_group_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgGroupItem(self.host, Some(from), false) }
                .expect("cannot get the in-group target")
        }

        /// Likewise where ← / ↑ go. **Measure both directions** — a group boundary can break on
        /// one side only (a start that was not closed shows up only in the upward direction, where
        /// the scan wraps around the end of the child list; #1681).
        pub fn previous_group_item(&self, from: HWND) -> HWND {
            unsafe { GetNextDlgGroupItem(self.host, Some(from), true) }
                .expect("cannot get the in-group target")
        }
    }

    impl Drop for PanelHost {
        fn drop(&mut self) {
            // Destroys it together with its children. Placed in Drop so that the window does not
            // remain even when an assert fails.
            unsafe {
                let _ = DestroyWindow(self.host);
            }
        }
    }
}
