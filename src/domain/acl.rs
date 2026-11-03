//! How access rights (ACLs) are handled after a transfer (copy / move) (#1583).
//!
//! NextFiler's default is the Windows default as is, and it does not touch the security descriptor
//! (measured in #1476 and pinned in `local_filesystem/acl_tests.rs`). That default **goes wrong in
//! both directions** — a copy loses the inheritance block, so a private folder becomes public, and
//! a move within the same volume carries the explicit ACEs and the block over unchanged, so the
//! permissions of the shared side do not apply. This module holds only **the setting values and the
//! types of the instructions to the FS** that let the user choose to cancel those two. The FS
//! implementation ([`WritableFileSystem::adjust_transfer_acl`]) is what actually writes the DACL; a
//! FS without access rights does nothing.
//!
//! [`WritableFileSystem::adjust_transfer_acl`]:
//!     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl

use std::path::PathBuf;

/// The spelling of `[file_operations] copy_acl`. Applies only the destination's inheritance = the
/// Windows default (current behavior).
pub const COPY_ACL_INHERIT: &str = "inherit";
/// The spelling of `[file_operations] copy_acl`. Brings over the source's explicit ACEs and the
/// block.
pub const COPY_ACL_PRESERVE: &str = "preserve";
/// The spelling of `[file_operations] move_acl`. Keeps the explicit ACEs and the block that were
/// carried over = the Windows default (current behavior).
pub const MOVE_ACL_KEEP: &str = "keep";
/// The spelling of `[file_operations] move_acl`. Lifts the block, drops the explicit ACEs and
/// aligns with the inheritance of the move destination.
pub const MOVE_ACL_REINHERIT: &str = "reinherit";
/// The spelling of `[file_operations] move_acl`. Keeps the source's explicit ACEs and the block
/// also on a move to another local drive (#2970).
pub const MOVE_ACL_PRESERVE: &str = "preserve";

/// The adjustment applied to the destination's access rights after a transfer (#1583).
///
/// The forward ones ([`PreserveFromSource`](Self::PreserveFromSource) /
/// [`ReinheritAtDest`](Self::ReinheritAtDest) /
/// [`PreserveAcrossVolumes`](Self::PreserveAcrossVolumes)) are decided by the copy / move
/// settings, and `PreserveAcrossVolumes` is resolved by the job into [`Carry`](Self::Carry)
/// **before the transfer** (a move to another drive leaves no source behind to read afterwards).
/// [`Restore`](Self::Restore) is used by **the Undo of a move only** — a move
/// re-parents the same object, so the adjusted permissions do not come back through the reverse
/// operation. The snapshot taken during the forward operation is put on the job of the
/// transfer-back and written back through the same single route (no separate route is created for
/// the adjustment).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum AclAction {
    /// Do nothing = leave the OS default as is. The value when the setting has its default value
    /// and when the FS has no access rights.
    #[default]
    SystemDefault,
    /// Bring the source's explicit (non-inherited) ACEs and the inheritance block over to the copy.
    PreserveFromSource,
    /// Lift the inheritance block, drop the explicit (non-inherited) ACEs and align with the
    /// inheritance of the move destination.
    ReinheritAtDest,
    /// Write back the access rights that were recorded (the Undo of a move).
    Restore(Vec<AclSnapshot>),
    /// The intent behind `move_acl = "preserve"` (#2970): keep the source's DACL on a move to
    /// another local drive. The job resolves it into [`Carry`](Self::Carry) before the transfer;
    /// if it reaches the FS unresolved, nothing is written (there is no captured material).
    PreserveAcrossVolumes,
    /// The DACLs of the move sources, captured **before** the transfer (`path` = the source), plus
    /// the sources that could not be read ([`AclCarry::unreadable`]). Each
    /// is matched with [`TransferDest::src`](crate::domain::file_system::TransferDest::src) by
    /// exact equality and written to the matching destination. The adjustment record (for Undo) is
    /// **the captured snapshot itself**: Undo's `Restore` writes the original DACL back to the
    /// source location, so the pre-adjustment state of the destination would be the wrong thing to
    /// record.
    Carry(AclCarry),
}

/// What a move captured **before** the transfer for [`AclAction::Carry`] (#2970).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AclCarry {
    /// The DACLs of the move sources that were captured (`path` = the source).
    pub snapshots: Vec<AclSnapshot>,
    /// Sources that sat on another volume but whose DACL could not be read. They are **not**
    /// reported at capture time: they travel to the adjustment and are folded, together with the
    /// destinations that could not be written, into the one `AclNotAdjusted` (named by the
    /// destination). The names are assembled in one place only (#1706), and a failed capture must
    /// not hide an item that could not be written.
    pub unreadable: Vec<std::path::PathBuf>,
}

impl AclAction {
    /// Whether this does nothing. **An empty [`Restore`](Self::Restore) also falls here** — when
    /// undoing a move that had no adjusted item at all, there is no point in calling the FS with
    /// empty material to write back.
    pub fn is_noop(&self) -> bool {
        match self {
            Self::SystemDefault => true,
            Self::Restore(snapshots) => snapshots.is_empty(),
            Self::Carry(carry) => carry.snapshots.is_empty() && carry.unreadable.is_empty(),
            Self::PreserveFromSource | Self::ReinheritAtDest | Self::PreserveAcrossVolumes => false,
        }
    }
}

/// A snapshot of the access rights before the adjustment (#1583).
///
/// [`acl`](Self::acl) is **an opaque value that only the FS interprets**; on the local FS it holds
/// the raw bytes of "a DACL that gathers only the non-inherited ACEs". Inherited ACEs are left out
/// so that the part that comes down from the parent at the write-back target is not held twice —
/// if they were included, the inherited ACEs would turn into explicit ACEs at the restored location
/// and permission changes of the parent would no longer reach it.
///
/// It is a sequence of `u32` rather than `u8` because the Win32 `ACL` must be placed on a DWORD
/// boundary (an allocation of `Vec<u8>` promises only byte alignment). The whole ACL and each ACE
/// have a size that is a multiple of 4, so no remainder arises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AclSnapshot {
    /// The path to write back to. In a forward transfer it is the **source** (= the place where the
    /// item lands when the move is undone).
    pub path: PathBuf,
    /// A DACL of the non-inherited ACEs only. Even when it is empty (`AceCount == 0`) it is kept
    /// rather than omitted, because it carries the information that "there was no explicit ACE at
    /// all".
    pub acl: Vec<u32>,
    /// Whether inheritance was blocked when the snapshot was taken (`SE_DACL_PROTECTED`).
    pub protected: bool,
}

/// The choices for the access rights of a copy / duplicate destination (`[file_operations]
/// copy_acl`).
///
/// The spelling, the display and the adjustment are **all derived from this one type**. The combo
/// in the settings dialog branches on this type rather than on the order, and the saved value is
/// written by [`as_config_str`](Self::as_config_str) — if the order and the spelling were held
/// separately, inserting one choice would save a different setting (the same shape as #1344 /
/// #1374).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CopyAclChoice {
    /// Only inherit from the copy destination folder = the Windows default (current behavior).
    #[default]
    Inherit,
    /// Bring over the source's explicit ACEs and the inheritance block.
    Preserve,
}

impl CopyAclChoice {
    /// The spelling written to the config file.
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Inherit => COPY_ACL_INHERIT,
            Self::Preserve => COPY_ACL_PRESERVE,
        }
    }

    /// Parses the value of the config file. An unset value and **an unknown spelling fall back to
    /// the default** (the same convention as #1421). The config file can be written by hand, so a
    /// typo must not fall to the side of "rewriting permissions without the user knowing".
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value {
            Some(COPY_ACL_PRESERVE) => Self::Preserve,
            _ => Self::Inherit,
        }
    }

    /// The adjustment applied after the transfer.
    pub fn action(self) -> AclAction {
        match self {
            Self::Inherit => AclAction::SystemDefault,
            Self::Preserve => AclAction::PreserveFromSource,
        }
    }
}

/// The choices for the access rights of a move destination (`[file_operations] move_acl`). The
/// convention is the same as [`CopyAclChoice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MoveAclChoice {
    /// Keep the explicit ACEs and the block that were carried over as they are = the Windows default
    /// (current behavior).
    #[default]
    Keep,
    /// Lift the block, drop the explicit ACEs and align with the inheritance of the move
    /// destination.
    Reinherit,
    /// Keep the source's explicit ACEs and the block also on a move to another local drive
    /// (captured before the transfer, written after it; #2970).
    Preserve,
}

impl MoveAclChoice {
    /// The spelling written to the config file.
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Keep => MOVE_ACL_KEEP,
            Self::Reinherit => MOVE_ACL_REINHERIT,
            Self::Preserve => MOVE_ACL_PRESERVE,
        }
    }

    /// Parses the value of the config file. The convention is the same as
    /// [`CopyAclChoice::from_config_str`].
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value {
            Some(MOVE_ACL_REINHERIT) => Self::Reinherit,
            Some(MOVE_ACL_PRESERVE) => Self::Preserve,
            _ => Self::Keep,
        }
    }

    /// The adjustment applied after the transfer.
    pub fn action(self) -> AclAction {
        match self {
            Self::Keep => AclAction::SystemDefault,
            Self::Reinherit => AclAction::ReinheritAtDest,
            Self::Preserve => AclAction::PreserveAcrossVolumes,
        }
    }
}

/// Parses the value of `[file_operations] copy_acl` into an [`AclAction`].
pub fn copy_acl_action(value: Option<&str>) -> AclAction {
    CopyAclChoice::from_config_str(value).action()
}

/// Parses the value of `[file_operations] move_acl` into an [`AclAction`].
pub fn move_acl_action(value: Option<&str>) -> AclAction {
    MoveAclChoice::from_config_str(value).action()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_acl_reads_only_the_documented_spelling() {
        assert_eq!(
            copy_acl_action(Some(COPY_ACL_PRESERVE)),
            AclAction::PreserveFromSource
        );
        assert_eq!(
            copy_acl_action(Some(COPY_ACL_INHERIT)),
            AclAction::SystemDefault
        );
        // An unset value, an unknown spelling and a difference in case all fall back to the default
        // (current behavior).
        assert_eq!(copy_acl_action(None), AclAction::SystemDefault);
        assert_eq!(copy_acl_action(Some("Preserve")), AclAction::SystemDefault);
        assert_eq!(copy_acl_action(Some("reinherit")), AclAction::SystemDefault);
    }

    #[test]
    fn move_acl_reads_only_the_documented_spelling() {
        assert_eq!(
            move_acl_action(Some(MOVE_ACL_REINHERIT)),
            AclAction::ReinheritAtDest
        );
        assert_eq!(
            move_acl_action(Some(MOVE_ACL_KEEP)),
            AclAction::SystemDefault
        );
        assert_eq!(move_acl_action(None), AclAction::SystemDefault);
        assert_eq!(move_acl_action(Some("Reinherit")), AclAction::SystemDefault);
        assert_eq!(
            move_acl_action(Some(MOVE_ACL_PRESERVE)),
            AclAction::PreserveAcrossVolumes
        );
        assert_eq!(move_acl_action(Some("Preserve")), AclAction::SystemDefault);
    }

    #[test]
    fn an_empty_restore_is_a_noop() {
        assert!(AclAction::SystemDefault.is_noop());
        assert!(AclAction::Restore(Vec::new()).is_noop());
        assert!(
            !AclAction::Restore(vec![AclSnapshot {
                path: PathBuf::from("C:\\a"),
                acl: Vec::new(),
                protected: true,
            }])
            .is_noop()
        );
        assert!(AclAction::Carry(AclCarry::default()).is_noop());
        assert!(
            !AclAction::Carry(AclCarry {
                snapshots: vec![AclSnapshot {
                    path: PathBuf::from("C:\\a"),
                    acl: Vec::new(),
                    protected: true,
                }],
                unreadable: Vec::new(),
            })
            .is_noop()
        );
        // Only an unreadable source still has to reach the adjustment, to be reported.
        assert!(
            !AclAction::Carry(AclCarry {
                snapshots: Vec::new(),
                unreadable: vec![PathBuf::from("C:\\a")],
            })
            .is_noop()
        );
        assert!(!AclAction::PreserveAcrossVolumes.is_noop());
        assert!(!AclAction::PreserveFromSource.is_noop());
        assert!(!AclAction::ReinheritAtDest.is_noop());
    }

    /// The type of the choices and the spelling of the setting round-trip one to one. **If the
    /// spelling is held separately from the type, inserting a choice saves a different setting**
    /// (the same shape as #1344).
    #[test]
    fn choices_round_trip_through_the_config_spelling() {
        for choice in [CopyAclChoice::Inherit, CopyAclChoice::Preserve] {
            assert_eq!(
                CopyAclChoice::from_config_str(Some(choice.as_config_str())),
                choice
            );
        }
        for choice in [
            MoveAclChoice::Keep,
            MoveAclChoice::Reinherit,
            MoveAclChoice::Preserve,
        ] {
            assert_eq!(
                MoveAclChoice::from_config_str(Some(choice.as_config_str())),
                choice
            );
        }
        // The default is on the side of the current behavior (do nothing).
        assert_eq!(CopyAclChoice::default(), CopyAclChoice::Inherit);
        assert_eq!(MoveAclChoice::default(), MoveAclChoice::Keep);
        assert!(CopyAclChoice::default().action().is_noop());
        assert!(MoveAclChoice::default().action().is_noop());
    }
}
