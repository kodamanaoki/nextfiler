//! The operation confirmation policy (#1484). The form, resolved from settings, of **where to stop
//! and ask**.
//!
//! It puts three independent matters on one type.
//!
//! 1. **Confirmation before an operation** ([`ConfirmationPolicy::before`]) — for each of copy /
//!    move / delete / permanent delete, whether to show a confirmation before executing.
//! 2. **The default action when nothing is marked** ([`UnmarkedAction`]) — when an operation is
//!    triggered without any check mark, whether to take the cursor row as the target as it is, to
//!    only mark it, or to do nothing.
//! 3. **Confirmation of the destination** ([`ConfirmationPolicy::asks_transfer_destination`],
//!    #1403) — whether, even for a two-pane copy / move, to insert a destination input dialog with
//!    the opposite pane as the initial value. Unlike 1, it is not "Yes / No" but lets the
//!    destination itself be rewritten.
//!
//! **Every default is the current behavior.** These are settings paired with #1448 (unattended
//! mode = fewer confirmations), so if a default drifts from the current behavior, "the operations
//! of a user who has not touched the settings silently change" happens in both directions. Only the
//! two deletes default to `true` because the delete confirmation was **always shown from the
//! start** — setting it to `false` here would make the deletes of a user who has not touched the
//! settings unconfirmed.
//!
//! Resolving from [`AppConfig`](crate::domain::config::AppConfig) happens in one place,
//! [`ConfirmationPolicy::from_config`], and the mapping can be measured without assembling a
//! `WindowState` (the same convention as `TransferPolicy::from_config` of #1448 — that a setting
//! has not arrived cannot be seen by a test that looks at where it arrived).

use crate::domain::config::AppConfig;

/// The kind of operation that shows a confirmation (#1484).
///
/// **Placing the enumeration here is the single source.** If the order of the settings panel, the
/// fields of config and the calls of the gatekeeper were written out separately, adding one kind
/// would leave one of the three places behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmableOp {
    /// Copy (`C` / drop / paste).
    Copy,
    /// Move (`M` / drop / cut-and-paste).
    Move,
    /// Delete that sends to the Recycle Bin.
    Delete,
    /// Permanent deletion that does not go through the Recycle Bin (#862).
    PermanentDelete,
}

impl ConfirmableOp {
    /// All kinds (the order of the settings panel). It is the **order of operations**, not ordered
    /// from least to most destructive.
    pub const ALL: &'static [ConfirmableOp] =
        &[Self::Copy, Self::Move, Self::Delete, Self::PermanentDelete];

    /// The **current behavior** of this kind. `true` means "a confirmation is already shown now".
    ///
    /// The default values are placed here so that the `None` (unset) of config and the initial
    /// check of the settings panel are decided **from the same value**. If it were written in only
    /// one of them, changing the default would leave the other behind.
    pub fn default_enabled(self) -> bool {
        match self {
            Self::Copy | Self::Move => false,
            Self::Delete | Self::PermanentDelete => true,
        }
    }
}

/// The default action when an operation is triggered with no mark at all (#1484).
///
/// It corresponds to the three choices of AFxW. The default is [`Operate`](Self::Operate) = the
/// current behavior, which takes the cursor row as the target as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnmarkedAction {
    /// Take the cursor row as the target of the operation as it is (**the default, the current
    /// behavior**).
    #[default]
    Operate,
    /// Only mark the cursor row and do not start the operation. Pressing again flows it as already
    /// marked.
    Mark,
    /// Do nothing.
    Nothing,
}

impl UnmarkedAction {
    /// Resolves from the spelling in the settings. **An unset or unknown spelling is the default =
    /// the current behavior**
    /// (the same convention as
    /// [`UnattendedPolicy::from_config_str`](crate::domain::job_ui::UnattendedPolicy::from_config_str)).
    /// A typo falls to the side where it does not turn into "the operation key does not work".
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("mark") => Self::Mark,
            Some("nothing") => Self::Nothing,
            _ => Self::Operate,
        }
    }

    /// The spelling to save. Paired with [`from_config_str`](Self::from_config_str).
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Operate => "operate",
            Self::Mark => "mark",
            Self::Nothing => "nothing",
        }
    }
}

/// The operation confirmation policy resolved from settings (#1484).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmationPolicy {
    before_copy: bool,
    before_move: bool,
    before_delete: bool,
    before_permanent_delete: bool,
    /// The default action when an operation is triggered with nothing marked.
    pub unmarked: UnmarkedAction,
    /// Whether to insert the destination input dialog even for a two-pane copy / move (#1403).
    ask_transfer_destination: bool,
}

impl Default for ConfirmationPolicy {
    /// The current behavior (confirm only deletes).
    fn default() -> Self {
        Self {
            before_copy: ConfirmableOp::Copy.default_enabled(),
            before_move: ConfirmableOp::Move.default_enabled(),
            before_delete: ConfirmableOp::Delete.default_enabled(),
            before_permanent_delete: ConfirmableOp::PermanentDelete.default_enabled(),
            unmarked: UnmarkedAction::default(),
            ask_transfer_destination: false,
        }
    }
}

impl ConfirmationPolicy {
    /// Resolves from settings. **A config file with no such section at all gets every default = the
    /// current behavior.**
    pub fn from_config(config: &AppConfig) -> Self {
        let section = config.confirmations.as_ref();
        let flag = |pick: fn(&crate::domain::config::ConfirmationsConfig) -> Option<bool>,
                    op: ConfirmableOp| {
            section
                .and_then(pick)
                .unwrap_or_else(|| op.default_enabled())
        };
        Self {
            before_copy: flag(|c| c.before_copy, ConfirmableOp::Copy),
            before_move: flag(|c| c.before_move, ConfirmableOp::Move),
            before_delete: flag(|c| c.before_delete, ConfirmableOp::Delete),
            before_permanent_delete: flag(
                |c| c.before_permanent_delete,
                ConfirmableOp::PermanentDelete,
            ),
            unmarked: UnmarkedAction::from_config_str(
                section.and_then(|c| c.unmarked_action.as_deref()),
            ),
            // Off by default = the current behavior (with two panes, submit straight to the opposite
            // pane).
            ask_transfer_destination: section
                .and_then(|c| c.ask_transfer_destination)
                .unwrap_or(false),
        }
    }

    /// Whether to insert the destination input dialog even for a two-pane copy / move (#1403).
    ///
    /// It is looked up in one place, the entry point of a transfer
    /// (`FileOperationController::handle_transfer_paths`). Not at the merge point
    /// (`submit_transfer`) — this concerns the time before the destination is decided, and it is
    /// meaningless for routes where the destination is decided by the operation itself, such as
    /// drag and drop or paste. It is independent of [`before_transfer`](Self::before_transfer), and
    /// if both are on, after the destination is entered "Copy N items to 'destination'" is also
    /// shown (the same way of stacking as the current behavior with one pane).
    pub fn asks_transfer_destination(&self) -> bool {
        self.ask_transfer_destination
    }

    /// Whether to show a confirmation before executing `op`.
    pub fn before(&self, op: ConfirmableOp) -> bool {
        match op {
            ConfirmableOp::Copy => self.before_copy,
            ConfirmableOp::Move => self.before_move,
            ConfirmableOp::Delete => self.before_delete,
            ConfirmableOp::PermanentDelete => self.before_permanent_delete,
        }
    }

    /// Picks the kind from the direction of the transfer and looks up [`before`](Self::before).
    ///
    /// This spares the caller from writing `if is_move { .. } else { .. }` — if the same branch
    /// were written twice, in the merge point of the transfer (`submit_transfer`) and in the
    /// assembly of the confirmation wording, only one of them would be left behind.
    pub fn before_transfer(&self, is_move: bool) -> bool {
        self.before(if is_move {
            ConfirmableOp::Move
        } else {
            ConfirmableOp::Copy
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// With no settings it is the current behavior — only deletes are confirmed, and with nothing
    /// marked the cursor row is the target.
    ///
    /// **This pins the defaults themselves.** If this breaks, the deletes of a user who has not
    /// touched the settings become unconfirmed (or copies stop every time).
    #[test]
    fn an_absent_section_is_the_current_behaviour() {
        let policy = ConfirmationPolicy::from_config(&AppConfig::default());
        assert!(!policy.before(ConfirmableOp::Copy));
        assert!(!policy.before(ConfirmableOp::Move));
        assert!(policy.before(ConfirmableOp::Delete));
        assert!(policy.before(ConfirmableOp::PermanentDelete));
        assert_eq!(policy.unmarked, UnmarkedAction::Operate);
        assert!(!policy.asks_transfer_destination());
        assert_eq!(policy, ConfirmationPolicy::default());
    }

    /// Each kind takes effect **independently**. If two kinds read one field, a setting "confirm
    /// only copies" would stop moves as well.
    #[test]
    fn each_operation_reads_its_own_field() {
        for op in ConfirmableOp::ALL {
            let flipped = !op.default_enabled();
            let section = ConfirmationsConfig {
                before_copy: (*op == ConfirmableOp::Copy).then_some(flipped),
                before_move: (*op == ConfirmableOp::Move).then_some(flipped),
                before_delete: (*op == ConfirmableOp::Delete).then_some(flipped),
                before_permanent_delete: (*op == ConfirmableOp::PermanentDelete).then_some(flipped),
                unmarked_action: None,
                ask_transfer_destination: None,
            };
            let config = AppConfig {
                confirmations: Some(section),
                ..Default::default()
            };
            let policy = ConfirmationPolicy::from_config(&config);
            for other in ConfirmableOp::ALL {
                let expected = if other == op {
                    flipped
                } else {
                    other.default_enabled()
                };
                assert_eq!(
                    policy.before(*other),
                    expected,
                    "{other:?} when {op:?} is changed"
                );
            }
        }
    }

    /// The mapping of `is_move`. The merge point of the transfer picks the kind with this one
    /// alone.
    #[test]
    fn transfer_direction_picks_its_own_toggle() {
        let config = AppConfig {
            confirmations: Some(ConfirmationsConfig {
                before_copy: Some(true),
                before_move: Some(false),
                before_delete: None,
                before_permanent_delete: None,
                unmarked_action: None,
                ask_transfer_destination: None,
            }),
            ..Default::default()
        };
        let policy = ConfirmationPolicy::from_config(&config);
        assert!(policy.before_transfer(false), "copy");
        assert!(!policy.before_transfer(true), "move");
    }

    /// The destination confirmation (#1403) is **off unless asked for**, and is read independently
    /// of `before_*`.
    ///
    /// If it were true when unset, the `C` of a user who has not touched the settings would stop at
    /// a dialog every time. If it read the same field as `before_copy`, merely turning on "confirm
    /// before copying" would also bring up the destination input.
    #[test]
    fn the_destination_prompt_is_off_unless_asked() {
        let with = |value: Option<bool>| {
            ConfirmationPolicy::from_config(&AppConfig {
                confirmations: Some(ConfirmationsConfig {
                    before_copy: Some(true),
                    before_move: Some(true),
                    ask_transfer_destination: value,
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        assert!(!with(None).asks_transfer_destination(), "unset");
        assert!(
            !with(Some(false)).asks_transfer_destination(),
            "explicitly off"
        );
        assert!(
            with(Some(true)).asks_transfer_destination(),
            "explicitly on"
        );
        assert!(
            with(None).before_transfer(false),
            "control: before_copy is on"
        );
    }

    /// The round trip of the spelling. The saved value is read back as is.
    #[test]
    fn the_unmarked_action_spelling_round_trips() {
        for action in [
            UnmarkedAction::Operate,
            UnmarkedAction::Mark,
            UnmarkedAction::Nothing,
        ] {
            assert_eq!(
                UnmarkedAction::from_config_str(Some(action.as_config_str())),
                action
            );
        }
    }

    /// An unset value, an unknown spelling and whitespace fall to the default (the current
    /// behavior). **A typo does not kill the operation key.**
    #[test]
    fn unknown_unmarked_spellings_fall_back_to_the_current_behaviour() {
        for value in [None, Some(""), Some("bogus"), Some("Mark"), Some("no")] {
            assert_eq!(
                UnmarkedAction::from_config_str(value),
                UnmarkedAction::Operate,
                "{value:?}"
            );
        }
        // Leading and trailing whitespace is tolerated (it is looked up after a `trim`, like the
        // other settings).
        assert_eq!(
            UnmarkedAction::from_config_str(Some("  mark  ")),
            UnmarkedAction::Mark
        );
    }
}
