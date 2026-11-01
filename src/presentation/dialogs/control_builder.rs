use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_CHILD, WS_EX_CONTROLPARENT, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::dialog_helper::scale_to_dpi;

/// Style of a LISTBOX used for selecting (distinct from the read-only list of `LBS_NOSEL`).
///
/// **Do not write the value by hand.** A LISTBOX without `LBS_NOTIFY` does not send
/// `LBN_SELCHANGE` to its parent when the selection changes, and `WM_COMMAND` only brings "focus
/// entered / left" (`LBN_SETFOCUS` / `LBN_KILLFOCUS`). At the time of #1946 all 7 places wrote
/// `WINDOW_STYLE(0x0100) // LBS_NOTIFY`, but `LBS_NOTIFY` is `0x0001` and `0x0100` is
/// `LBS_NOINTEGRALHEIGHT` — **not a single selection notification was being sent**. Even so,
/// "selecting a row puts it in the edit field" appeared to work, because a branch on the id alone
/// picked up the `LBN_SETFOCUS` sent when the focus enters the list, and **that was itself the
/// substance of #1946's symptom, "the field being edited reverts to the value of the selected
/// row"**. Branching on the id alone makes it impossible to notice that no notification arrives at
/// all.
///
/// `LBS_NOINTEGRALHEIGHT` is **kept**. If it is dropped, Win32 rounds the height to a multiple of
/// the row count, which drifts from the layout constants of each dialog that are built on
/// `LIST_H`.
pub const LIST_BOX_SELECTABLE: WINDOW_STYLE =
    WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32);

/// Class names (lowercase) of the controls that should take part in the Tab cycle.
///
/// The cycling of `IsDialogMessageW` (`DialogHelper::run_modal_loop`) only covers what
/// `GetNextDlgTabItem` picks up, i.e. the controls that have `WS_TABSTOP`. A class listed here gets
/// `WS_TABSTOP` automatically from [`ControlBuilder::build`], so **forgetting to add it cannot
/// happen**. What should stay out of the cycle is removed with a reason through
/// [`ControlBuilder::no_tab_stop`] (#1682).
const TAB_STOP_CLASSES: [&str; 8] = [
    "button",
    "edit",
    "combobox",
    "listbox",
    "syslistview32",   // WC_LISTVIEWW
    "systreeview32",   // WC_TREEVIEWW
    "msctls_updown32", // UPDOWN_CLASS
    "msctls_hotkey32", // HOTKEY_CLASSW (the global hotkey field of #1441)
];

/// Why an interactive control is taken out of the Tab cycle.
///
/// Taking it out is sometimes right, but **being removed silently** was the accident of #1665 /
/// #1682. The reason is chosen as a type so that intent can be told apart from a forgotten flag.
///
/// The second and later members of a radio group are declared with [`GroupMember::Radio`], not
/// here — leaving the Tab cycle is a consequence of "belonging to the previous group", so the
/// declaration is not split across two places (#1625).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoTabStop {
    /// A list that cannot be selected (`LBS_NOSEL` and the like). It is only there to be read, not
    /// something to operate.
    ReadOnlyList,
    /// A spinner that follows its buddy (`UDS_AUTOBUDDY`). It is enough that the input field is in
    /// the cycle.
    BuddySpinner,
    /// Read-only text that is only there to be read (a multi-line EDIT that lets the user read a
    /// long heading by scrolling). It is not something to operate, and a multi-line EDIT that has
    /// the focus can swallow Enter / Esc instead of passing them to the default button, so it stays
    /// out of the cycle (scrolling is by mouse, and the whole text can also be read through MSAA).
    ReadOnlyText,
}

/// Declaration that a control belongs to the group started by the previous control (= `WS_GROUP`
/// is not set).
///
/// The arrow-key cycling (`GetNextDlgGroupItem`) treats "from a control with `WS_GROUP` to the
/// next control with `WS_GROUP`" as one group. [`ControlBuilder::build`] sets `WS_GROUP` by default
/// (= one control per group, and the arrow keys do not move the focus), so a reason is chosen here
/// **only when the group should continue**.
///
/// The default is "closed" because the accidents of #1697 were all **forgetting to close** — with
/// no boundary the group extends across the container, and from the end of the settings panel the
/// Down arrow escaped to OK / Cancel / the category tree. It also matters that
/// `GetNextDlgGroupItem`, unlike the Tab counterpart `GetNextDlgTabItem`, does not look at
/// `WS_TABSTOP`, so labels and descriptions (STATIC) are members of the group too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupMember {
    /// The second and later members of a radio group. By Win32 convention only the first of the
    /// group has `WS_GROUP | WS_TABSTOP` and the arrow keys move within the group, so
    /// **`WS_TABSTOP` is dropped too** (if everyone had it, Tab would stop as many times as there
    /// are radios).
    Radio,
    /// The second and later buttons of a button row (Cancel next to OK, and so on). This keeps the
    /// Win32 convention that the arrow keys move to the neighboring button, and Tab stops at each
    /// one (`WS_TABSTOP` stays set).
    Button,
}

impl GroupMember {
    /// Whether a member of this group also takes part in the Tab cycle.
    fn keeps_tab_stop(self) -> bool {
        matches!(self, GroupMember::Button)
    }
}

/// A builder that creates Win32 controls and applies DPI scaling automatically.
///
/// Pass coordinates and sizes at 96 DPI to `rect()` (they are scaled automatically in `build()`).
/// Pass values that are already scaled to `rect_raw()`.
///
/// `WS_TABSTOP` is not passed through [`style`](Self::style). It is decided automatically from the
/// class ([`TAB_STOP_CLASSES`]), and [`no_tab_stop`](Self::no_tab_stop) is written only to remove
/// it. `WS_GROUP` is the same: it is set by default, and
/// [`group_member`](Self::group_member) is written only to continue a group.
pub struct ControlBuilder {
    parent: HWND,
    dpi: u32,
    ex_style: WINDOW_EX_STYLE,
    class_name: PCWSTR,
    text_wide: Vec<u16>,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: bool,
    id: Option<i32>,
    no_tab_stop: Option<NoTabStop>,
    group_member: Option<GroupMember>,
}

impl ControlBuilder {
    pub fn new(parent: HWND, dpi: u32) -> Self {
        Self {
            parent,
            dpi,
            ex_style: WINDOW_EX_STYLE::default(),
            class_name: windows::core::w!("STATIC"),
            text_wide: vec![0u16],
            style: WS_CHILD | WS_VISIBLE,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            scale: true,
            id: None,
            no_tab_stop: None,
            group_member: None,
        }
    }

    pub fn class(mut self, class: PCWSTR) -> Self {
        self.class_name = class;
        self
    }

    pub fn text(mut self, text: &str) -> Self {
        self.text_wide = text.encode_utf16().chain(std::iter::once(0)).collect();
        self
    }

    pub fn style(mut self, style: WINDOW_STYLE) -> Self {
        self.style = style;
        self
    }

    pub fn ex_style(mut self, ex_style: WINDOW_EX_STYLE) -> Self {
        self.ex_style = ex_style;
        self
    }

    /// Specifies coordinates and sizes at 96 DPI (DPI scaling is applied in `build()`).
    pub fn rect(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = true;
        self
    }

    /// Specifies coordinates and sizes that are already scaled (DPI scaling is not applied).
    pub fn rect_raw(mut self, x: i32, y: i32, w: i32, h: i32) -> Self {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        self.scale = false;
        self
    }

    pub fn id(mut self, id: i32) -> Self {
        self.id = Some(id);
        self
    }

    /// Takes this control out of the Tab cycle (by default `WS_TABSTOP` is set on the classes
    /// listed in [`TAB_STOP_CLASSES`]). Choosing a reason tells an intentional exit apart from a
    /// forgotten flag.
    pub fn no_tab_stop(mut self, reason: NoTabStop) -> Self {
        self.no_tab_stop = Some(reason);
        self
    }

    /// **Adds this control to the group started by the previous control** (by default one control
    /// is one group, and the arrow keys do not move the focus).
    ///
    /// Choosing a reason tells the intent to continue a group apart from forgetting to close it.
    /// [`GroupMember::Radio`] drops `WS_TABSTOP` too, so there is no need to also write
    /// [`no_tab_stop`](Self::no_tab_stop) on the second and later members of a radio group.
    pub fn group_member(mut self, reason: GroupMember) -> Self {
        self.group_member = Some(reason);
        self
    }

    /// Creates this as a container that hosts child controls (`WS_EX_CONTROLPARENT`).
    ///
    /// In a non-dialog window `IsDialogMessageW` cycles with `GetNextDlgTabItem`, but it does not
    /// descend into **the children of** a child that lacks this extended style. If the declaration
    /// is forgotten, the hosted controls are not candidates for the cycle even though they have
    /// `WS_TABSTOP` — **this is a problem of the reach route, not of a forgotten flag**, so it is
    /// declared once on the container side, separately from how to remove one
    /// ([`no_tab_stop`](Self::no_tab_stop)) (#1681).
    ///
    /// The container itself does not take part in the cycle (`WS_TABSTOP` is not set on a STATIC of
    /// the default class).
    pub fn hosts_controls(mut self) -> Self {
        self.ex_style |= WS_EX_CONTROLPARENT;
        self
    }

    /// Whether the class name is a target of the Tab cycle. Win32 class names are case-insensitive,
    /// so they are compared after normalizing the case.
    ///
    /// `PCWSTR` can also represent a class **atom** (an integer whose high word is 0). Reading it
    /// as a string would follow the address 0x0000xxxx, so that form is rejected first. The rule is
    /// that only class names are passed to `.class()` (`tests/dialog_tabstop_test.rs` pins this),
    /// and this is the last safety net.
    fn takes_tab_stop(class: PCWSTR) -> bool {
        if (class.0 as usize) >> 16 == 0 {
            return false;
        }
        let Ok(name) = (unsafe { class.to_string() }) else {
            return false;
        };
        TAB_STOP_CLASSES.contains(&name.to_ascii_lowercase().as_str())
    }

    pub fn build(self) -> anyhow::Result<HWND> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        // A group is closed by default. Only those that continue one declare `group_member`
        // (#1697).
        let mut style = self.style;
        if self.group_member.is_none() {
            style |= WS_GROUP;
        }
        let takes_tab_stop = self.no_tab_stop.is_none()
            && self.group_member.is_none_or(GroupMember::keeps_tab_stop)
            && Self::takes_tab_stop(self.class_name);
        if takes_tab_stop {
            style |= WS_TABSTOP;
        }

        let (x, y, w, h) = if self.scale {
            let s = |v| scale_to_dpi(v, self.dpi);
            (s(self.x), s(self.y), s(self.w), s(self.h))
        } else {
            (self.x, self.y, self.w, self.h)
        };

        let id_hmenu = self.id.map(|id| HMENU(id as isize as *mut _));

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            CreateWindowExW(
                self.ex_style,
                self.class_name,
                PCWSTR(self.text_wide.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                Some(self.parent),
                id_hmenu,
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Controls::{UPDOWN_CLASS, WC_LISTVIEWW, WC_TREEVIEWW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, GetWindowLongPtrW, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::w;

    /// The parent window for verification. As in the `dialog_helper` tests, a plain window that is
    /// not of a registered class is enough.
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification window")
    }

    fn style_of(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
    }

    fn has_tab_stop(hwnd: HWND) -> bool {
        style_of(hwnd) & WS_TABSTOP.0 != 0
    }

    fn build_on(host: HWND, class: PCWSTR) -> HWND {
        ControlBuilder::new(host, 96)
            .class(class)
            .rect(0, 0, 80, 24)
            .build()
            .expect("cannot create the control")
    }

    fn class_name(class: PCWSTR) -> String {
        unsafe { class.to_string() }.unwrap_or_default()
    }

    /// An interactive control takes part in the cycle even if the caller does not write
    /// `WS_TABSTOP`. The gaps of #1665 / #1682 were all "forgot to write it", so the default side
    /// is made the correct one so that they cannot happen.
    #[test]
    fn interactive_classes_get_a_tab_stop_without_being_asked() {
        let host = host();

        for class in [
            w!("BUTTON"),
            w!("EDIT"),
            w!("COMBOBOX"),
            w!("LISTBOX"),
            WC_LISTVIEWW,
            WC_TREEVIEWW,
            UPDOWN_CLASS,
        ] {
            let hwnd = build_on(host, class);
            assert!(
                has_tab_stop(hwnd),
                "{} did not get WS_TABSTOP (it falls out of the Tab cycle)",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// It is not set on display-only classes. If it were, Tab would stop at labels and progress
    /// bars.
    #[test]
    fn display_only_classes_stay_out_of_the_cycle() {
        let host = host();

        for class in [w!("STATIC"), w!("msctls_progress32")] {
            let hwnd = build_on(host, class);
            assert!(
                !has_tab_stop(hwnd),
                "{} wrongly got WS_TABSTOP",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Even if a class atom is passed, it is not read as a string (reading it would follow
    /// 0x0000xxxx).
    #[test]
    fn a_class_atom_is_not_read_as_a_string() {
        // No real window is created. Only the predicate is called directly.
        assert!(
            !ControlBuilder::takes_tab_stop(PCWSTR(0xC017 as *const u16)),
            "it is trying to read the atom value as a string"
        );
    }

    /// The default when `.class()` is not written is STATIC (a label). It must not enter the cycle
    /// by default.
    #[test]
    fn the_default_class_is_a_label_and_stays_out_of_the_cycle() {
        let host = host();
        let hwnd = ControlBuilder::new(host, 96)
            .text("ラベル")
            .rect(0, 0, 80, 24)
            .build()
            .expect("cannot create the label");

        assert!(!has_tab_stop(hwnd), "the default class has WS_TABSTOP");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// An intentional exit. The reason value itself does not change the behavior (it is a
    /// distinction for the reader), so this confirms that the control leaves the cycle whichever is
    /// chosen.
    #[test]
    fn no_tab_stop_removes_an_interactive_control_from_the_cycle() {
        let host = host();

        for reason in [
            NoTabStop::ReadOnlyList,
            NoTabStop::BuddySpinner,
            NoTabStop::ReadOnlyText,
        ] {
            let hwnd = ControlBuilder::new(host, 96)
                .class(w!("BUTTON"))
                .no_tab_stop(reason)
                .rect(0, 0, 80, 24)
                .build()
                .expect("cannot create the control");
            assert!(!has_tab_stop(hwnd), "{reason:?} did not remove it");
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Whether `GetNextDlgTabItem` reaches the child hosted in the container from the dialog body.
    ///
    /// What it measures is **reachability, not the style bit**. The child of #1681 had
    /// `WS_TABSTOP` yet did not enter the cycle, so a check that only looks at the bit passes it
    /// through.
    fn child_of_container_is_reachable(declare: bool) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgTabItem;

        let host = host();
        // The origin of the cycle. It is created before the container (Z order = cycle order).
        let start = build_on(host, w!("EDIT"));

        let mut container = ControlBuilder::new(host, 96).rect(0, 0, 300, 200);
        if declare {
            container = container.hosts_controls();
        }
        let container = container.build().expect("cannot create the container");
        let child = build_on(container, w!("BUTTON"));

        let next = unsafe { GetNextDlgTabItem(host, Some(start), false) }
            .expect("cannot get the next item in the cycle");

        unsafe {
            let _ = DestroyWindow(host);
        }
        next == child
    }

    /// Reproduces #1681. If the container does not declare itself, the hosted controls drop out of
    /// the cycle entirely.
    #[test]
    fn a_container_that_does_not_declare_itself_hides_its_children() {
        assert!(
            !child_of_container_is_reachable(false),
            "the grandchild is reached without the declaration (hosts_controls is unnecessary)"
        );
    }

    /// If `hosts_controls()` is written, the controls inside the container enter the cycle.
    #[test]
    fn a_container_that_declares_itself_exposes_its_children() {
        assert!(
            child_of_container_is_reachable(true),
            "the grandchild is not reached even with hosts_controls()"
        );
    }

    /// The automatic assignment does not erase the bits passed through `.style()`.
    #[test]
    fn the_style_passed_by_the_caller_survives() {
        use windows::Win32::UI::WindowsAndMessaging::BS_AUTORADIOBUTTON;

        let host = host();
        let hwnd = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32))
            .rect(0, 0, 80, 24)
            .build()
            .expect("cannot create the radio");

        let style = style_of(hwnd);
        assert_ne!(
            style & BS_AUTORADIOBUTTON as u32,
            0,
            "BS_AUTORADIOBUTTON was dropped"
        );
        assert_ne!(style & WS_TABSTOP.0, 0, "WS_TABSTOP was not set");
        assert_ne!(style & WS_GROUP.0, 0, "WS_GROUP was not set");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    fn has_group(hwnd: HWND) -> bool {
        style_of(hwnd) & WS_GROUP.0 != 0
    }

    /// If the caller writes nothing, the group is closed. The gaps of #1697 were all **forgetting
    /// to close**, so the default side is made the correct one so that they cannot happen
    /// (display-only classes are members of a group too, so they are treated the same).
    #[test]
    fn every_control_closes_its_group_without_being_asked() {
        let host = host();

        for class in [w!("BUTTON"), w!("EDIT"), w!("COMBOBOX"), w!("STATIC")] {
            let hwnd = build_on(host, class);
            assert!(
                has_group(hwnd),
                "{} did not get WS_GROUP (the previous group extends to here)",
                class_name(class)
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The declaration that continues a group. A radio also leaves Tab, and a button row stays in
    /// Tab — **both are decided from the same single declaration**, so there is no way to forget to
    /// write `no_tab_stop` on the second and later members of a radio group.
    #[test]
    fn a_group_member_continues_the_previous_group() {
        let host = host();

        for (reason, keeps_tab) in [(GroupMember::Radio, false), (GroupMember::Button, true)] {
            let hwnd = ControlBuilder::new(host, 96)
                .class(w!("BUTTON"))
                .group_member(reason)
                .rect(0, 0, 80, 24)
                .build()
                .expect("cannot create the control");
            assert!(!has_group(hwnd), "{reason:?} closed the group");
            assert_eq!(
                has_tab_stop(hwnd),
                keeps_tab,
                "{reason:?} takes part in the Tab cycle differently"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Measures where the arrow keys go with real `HWND`s. Looking at the style bits alone does not
    /// tell how far a group extends (in the measurement of #1697, setting `WS_GROUP` on the OK side
    /// only did not close the group).
    #[test]
    fn the_arrow_key_cycle_stays_inside_the_group() {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgGroupItem;

        let host = host();
        let next = |from: HWND| {
            unsafe { GetNextDlgGroupItem(host, Some(from), false) }
                .expect("cannot get the in-group target")
        };

        // A group of 3 radios, followed by an independent check box.
        let first = build_on(host, w!("BUTTON"));
        let second = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .group_member(GroupMember::Radio)
            .rect(0, 0, 80, 24)
            .build()
            .expect("cannot create the radio");
        let third = ControlBuilder::new(host, 96)
            .class(w!("BUTTON"))
            .group_member(GroupMember::Radio)
            .rect(0, 0, 80, 24)
            .build()
            .expect("cannot create the radio");
        let outside = build_on(host, w!("BUTTON"));

        assert_eq!(next(first), second, "does not advance within the group");
        assert_eq!(
            next(third),
            first,
            "does not wrap from the end of the group to its start"
        );
        assert_eq!(
            next(outside),
            outside,
            "leaves the control that closed the group"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
