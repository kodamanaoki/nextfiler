//! Adjusting the access rights (DACL) after a transfer (#1583).
//!
//! The local file system implementation of [`WritableFileSystem::adjust_transfer_acl`]. The
//! transfer itself is still handed over wholesale to `IFileOperation`
//! ([`transfer`](super::transfer)), and this module **rewrites only the DACL of the destination
//! after it has finished**. It is not called by default — it runs only when the user chooses it
//! with the settings (`[file_operations] copy_acl` / `move_acl`).
//!
//! ## The range it touches
//!
//! Only the top-level items that were transferred; it does not descend below them.
//! `SetNamedSecurityInfoW` **propagates inheritable ACEs to child objects** when it sets a DACL,
//! so descendants whose rights are decided by inheritance alone follow automatically (that the
//! propagation actually happens was measured and pinned in `acl_tests.rs` — even if a document
//! says so, if what supports it is a coincidence, it disappears the moment the shape changes).
//! The accidents we want to close are both decided by the top level's "block" and "explicit ACE":
//!
//! - Copy: the inheritance block is lost, and a private folder becomes readable through the
//!   destination's inheritance
//! - Move: the explicit ACEs and the block are carried over as they are, and the rights of the
//!   move destination do not come along
//!
//! A move to **another local volume** is a copy + delete for the shell, so the source's explicit
//! ACEs and block are lost and no after-the-fact adjustment can recover them. `move_acl =
//! "preserve"` therefore captures the source's DACL **before** the transfer
//! ([`capture_transfer_acl`]) and writes it to the destination afterwards (`AclAction::Carry`).
//!
//! ## Why only explicit ACEs are carried around
//!
//! Both reading and writing are limited to **ACEs that are not inherited** (an ACE with
//! `INHERITED_ACE` = 0x10 set is dropped). If they were written mixed, an ACE that had come down
//! from the parent would turn into an explicit ACE of that item, and changes to the parent's
//! rights would no longer reach it afterwards — **but the OS guards that too**. Even when this
//! narrowing was removed in a mutation check, the source's inherited ACEs did not appear at the
//! destination (because `SetNamedSecurityInfoW` discards ACEs with the inherited flag and
//! re-derives inheritance from the parent).
//!
//! So where this narrowing actually has an effect is **the decision of "is there anything to
//! adjust"** ([`Dacl::empty`]). Without it, even an item that has only inherited ACEs would be
//! counted as "has explicit ACEs" and be written, and for a move the targets of the write-back
//! would swell to every transferred item.
//!
//! ## How paths are passed
//!
//! `GetNamedSecurityInfoW` / `SetNamedSecurityInfoW` / `GetVolumePathNameW` are **file APIs**, so
//! the path is converted to the `\\?\` form with [`win32_path::file_api_wide`] and passed (#1327).
//! With a plain `to_wide`, a destination beyond `MAX_PATH` always fails, and the error **"the
//! transfer succeeded but only the access rights could not be adjusted"** appears only in deep
//! hierarchies. The route is the opposite of the shell API (`IFileOperation`), to which `\\?\`
//! must not be passed.

use crate::domain::acl::{AclAction, AclCarry, AclSnapshot};
use crate::domain::error::AppError;
use crate::domain::file_system::TransferDest;
use crate::domain::virtual_path::normalize_path_buf;
use crate::infrastructure::local_filesystem::query::file_identity;
use crate::infrastructure::local_filesystem::transfer::{Keep, PairKey, pair_by_spelling};
use crate::infrastructure::win32_path;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, ACL_REVISION, AddAce, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, InitializeAcl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
// windows-rs puts `FILE_PERSISTENT_ACLS` (a flag of `GetVolumeInformationW`) in
// `Win32_System_SystemServices` (not in `Win32_Storage_FileSystem`).
use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
use windows::core::PCWSTR;

/// The `INHERITED_ACE` of `ACE_HEADER::AceFlags`. The constant of windows-rs does not match the
/// type of `AceFlags` (`u8`), so it is held as a local constant, as `acl_tests.rs` does.
const INHERITED_ACE_FLAG: u8 = 0x10;

/// The position that means "append at the end" for `AddAce`. `MAXDWORD`.
const ACE_APPEND: u32 = u32::MAX;

/// A snapshot of the DACL of one item (working data inside this module).
struct Dacl {
    /// A DACL (a DWORD sequence) repacked with only the ACEs that are not inherited.
    acl: Vec<u32>,
    /// Whether inheritance was blocked.
    protected: bool,
    /// Whether there is no explicit ACE at all and inheritance is not blocked either. Used for
    /// **the decision "adjusting would change nothing"** (if we can do without touching it, we do
    /// not touch it).
    empty: bool,
}

/// DACL adjustment after a transfer (the body of [`WritableFileSystem::adjust_transfer_acl`]).
///
/// [`WritableFileSystem::adjust_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl
pub(crate) fn adjust_transfer_acl(
    dests: &[TransferDest],
    action: &AclAction,
) -> (Vec<AclSnapshot>, Result<(), AppError>) {
    if action.is_noop() {
        return (Vec::new(), Ok(()));
    }

    let mut snapshots = Vec::new();
    let mut failed: Vec<PathBuf> = Vec::new();

    // Only for `Restore`, pair each destination with its snapshot once (#2042 / #3387).
    let restores = match action {
        AclAction::Restore(snapshots) => restore_targets(dests, snapshots),
        _ => vec![None; dests.len()],
    };

    // Only for `Carry`, index the captured snapshots (and the unreadable sources) by the
    // **normalized path** (#2970). `TransferDest::src` is the source spelling that `transfer.rs`
    // passed through `normalize_path_buf`, so both sides go through the same normalization.
    // `PairKey` is not used: after a move the source no longer exists, so `GetLongPathNameW`
    // would fail and the key's shape could differ from the one at capture time.
    let carry_index = match action {
        AclAction::Carry(carry) => Some(CarryIndex {
            snapshots: carry
                .snapshots
                .iter()
                .map(|s| (normalize_path_buf(&s.path), s))
                .collect(),
            unreadable: carry
                .unreadable
                .iter()
                .map(|p| normalize_path_buf(p))
                .collect(),
        }),
        _ => None,
    };

    for (dest, restore) in dests.iter().zip(restores) {
        // An overwritten item is out of scope. It would rewrite the rights that the existing
        // object originally had, without the user's instruction (the destination can be called
        // "what this transfer created" only when it is not an overwrite).
        if dest.overwrote {
            continue;
        }
        // Unless both are on local volumes that keep access rights, silently leave it out of scope
        // (outside the promised range). It is not made an error here because a transfer that
        // merely "carried to a place that does not handle access rights" would otherwise look like
        // a failure.
        if !is_adjustable_pair(&dest.src, &dest.dest) {
            continue;
        }
        match apply_one(dest, action, restore, carry_index.as_ref()) {
            Ok(Some(snapshot)) => snapshots.push(snapshot),
            Ok(None) => {}
            Err(()) => failed.push(dest.dest.clone()),
        }
    }

    let result = if failed.is_empty() {
        Ok(())
    } else {
        Err(AppError::AclNotAdjusted(super::display_names(&failed)))
    };
    (snapshots, result)
}

/// The snapshot to write back to each of `dests`, in the same order.
///
/// When the spellings differ, the two paths must lead to **the same file**: an item without a
/// snapshot (it had no access rights of its own) must not take the one of its case variant in a
/// case-sensitive folder (#3387). The items are already back in place here, so it can be asked. If
/// it cannot be told, nothing is written.
fn restore_targets<'a>(
    dests: &[TransferDest],
    snapshots: &'a [AclSnapshot],
) -> Vec<Option<&'a AclSnapshot>> {
    if snapshots.is_empty() {
        return vec![None; dests.len()];
    }
    let dest_keys: Vec<PairKey> = dests.iter().map(|d| PairKey::of(&d.dest)).collect();
    let snapshot_keys: Vec<PairKey> = snapshots.iter().map(|s| PairKey::of(&s.path)).collect();
    pair_by_spelling(&dest_keys, snapshot_keys.iter().cloned(), Keep::First)
        .into_iter()
        .enumerate()
        .map(|(i, found)| {
            let at = found?;
            let same = dest_keys[i].same_spelling(&snapshot_keys[at])
                || file_identity(&dests[i].dest)
                    .is_some_and(|id| Some(id) == file_identity(&snapshots[at].path));
            same.then_some(&snapshots[at])
        })
        .collect()
}

/// The lookup `Carry` uses in [`apply_one`]: both keyed by the normalized source path.
struct CarryIndex<'a> {
    /// The captured DACLs.
    snapshots: HashMap<PathBuf, &'a AclSnapshot>,
    /// Sources that could not be read at capture time (reported as failed, never written).
    unreadable: HashSet<PathBuf>,
}

/// Captures the DACLs of the move sources before the transfer (the body of
/// [`WritableFileSystem::capture_transfer_acl`], #2970).
///
/// For a native move (`copies == false`) only a source that moves to **another local volume** is
/// captured: within one volume the OS re-parents the same object together with its DACL, so there
/// is nothing to carry. With `copies == true` (the verified move) the same-volume check is skipped:
/// one source on another volume sends the whole group down the copy-then-delete route, so a
/// same-volume item is copied too and loses its DACL like the rest. A source with
/// neither explicit ACEs nor a block is skipped too (the destination's inheritance is already the
/// desired state). A source that cannot be read is **not** an error here: it goes into
/// [`AclCarry::unreadable`] and `adjust_transfer_acl` reports it together with the destinations it
/// could not write, as the one `AclNotAdjusted`.
///
/// [`WritableFileSystem::capture_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::capture_transfer_acl
pub(crate) fn capture_transfer_acl(srcs: &[PathBuf], dest: &Path, copies: bool) -> AclCarry {
    let mut carry = AclCarry::default();
    // The destination is the same for every source: look it up once.
    let dest_volume = volume_of(dest);
    let dest_guid = volume_guid_of(dest);

    for src in srcs {
        if !pair_is_adjustable(volume_of(src).as_ref(), dest_volume.as_ref()) {
            continue;
        }
        // Same volume (or unresolved): the OS carries the DACL over by itself, unless the transfer
        // copies the item anyway.
        if !copies {
            match (volume_guid_of(src), dest_guid.as_ref()) {
                (Some(from), Some(to)) if &from != to => {}
                _ => continue,
            }
        }
        match read_dacl(src) {
            Err(()) => carry.unreadable.push(src.clone()),
            Ok(d) if d.empty => {}
            Ok(d) => carry.snapshots.push(AclSnapshot {
                path: src.clone(),
                acl: d.acl,
                protected: d.protected,
            }),
        }
    }
    carry
}

/// Adjusts one item. If it rewrote, it returns the snapshot from before the adjustment; **when
/// adjusting would change nothing, it does not write and returns `None`**.
///
/// `restore` is the snapshot that [`restore_targets`] found for this item when `action` is
/// `Restore`. It is `None` for anything other than `Restore`.
fn apply_one(
    dest: &TransferDest,
    action: &AclAction,
    restore: Option<&AclSnapshot>,
    carry_index: Option<&CarryIndex<'_>>,
) -> Result<Option<AclSnapshot>, ()> {
    match action {
        AclAction::SystemDefault => Ok(None),
        // An unresolved intent: nothing was captured, so nothing is written.
        AclAction::PreserveAcrossVolumes => Ok(None),
        AclAction::Carry(_) => {
            // Only the sources that were captured are written (match on the normalized source
            // path); anything else is silently skipped. A source that could not be read is a
            // failure: it is returned as `Err` so that the caller names it (by its destination)
            // in the one `AclNotAdjusted`.
            let src = normalize_path_buf(&dest.src);
            if carry_index.is_some_and(|i| i.unreadable.contains(&src)) {
                return Err(());
            }
            let Some(found) = carry_index.and_then(|i| i.snapshots.get(&src)) else {
                return Ok(None);
            };
            write_dacl(
                &dest.dest,
                &Dacl {
                    acl: found.acl.clone(),
                    protected: found.protected,
                    empty: false,
                },
            )?;
            // The record is the captured snapshot itself (path = the source): Undo's `Restore`
            // writes the original DACL back to the source location, so the destination's state
            // from before the adjustment would be the wrong thing to record.
            Ok(Some((*found).clone()))
        }
        AclAction::PreserveFromSource => {
            // The source of the rights is the copy source. If the copy source has neither explicit
            // ACEs nor a block, the "destination's inheritance only" that the copy created is
            // already the desired state, so it is not touched.
            let desired = read_dacl(&dest.src)?;
            if desired.empty {
                return Ok(None);
            }
            let before = read_dacl(&dest.dest)?;
            write_dacl(&dest.dest, &desired)?;
            Ok(Some(snapshot(dest, before)))
        }
        AclAction::ReinheritAtDest => {
            // What is dropped is what the destination (= the same object that was carried over by
            // the move) holds.
            let before = read_dacl(&dest.dest)?;
            if before.empty {
                return Ok(None);
            }
            write_dacl(
                &dest.dest,
                &Dacl {
                    acl: empty_acl(),
                    protected: false,
                    empty: true,
                },
            )?;
            Ok(Some(snapshot(dest, before)))
        }
        AclAction::Restore(_) => {
            // The write-back target is "the path where the return transfer landed". It is matched
            // against the source path recorded at the forward operation, and the write-back goes
            // **only to items that this return transfer actually moved**. This is a guard so that
            // someone else's path is not picked up, and an item that does not match is silently
            // skipped ([`restore_targets`]).
            let Some(found) = restore else {
                return Ok(None);
            };
            write_dacl(
                &dest.dest,
                &Dacl {
                    acl: found.acl.clone(),
                    protected: found.protected,
                    empty: false,
                },
            )?;
            // The write-back is not recorded. Redo is rebuilt by the forward route (the adjustment
            // that follows the settings).
            Ok(None)
        }
    }
}

/// Holds the state from before the adjustment paired with **the path to write back to** (= the
/// source).
///
/// It holds the source rather than the destination because what uses this is the Undo of a move —
/// when the return transfer has finished, the item is at the source.
fn snapshot(dest: &TransferDest, before: Dacl) -> AclSnapshot {
    AclSnapshot {
        path: dest.src.clone(),
        acl: before.acl,
        protected: before.protected,
    }
}

/// Gives the folder `dest` the access rights that `src` does not inherit (#3388). For a folder that
/// is created in place of one a move within a volume would have renamed, which keeps them.
///
/// It stays out of the same places as [`adjust_transfer_acl`] ([`is_adjustable_pair`]).
pub(crate) fn carry_access_rights(src: &Path, dest: &Path) -> Result<(), ()> {
    if !is_adjustable_pair(src, dest) {
        return Ok(());
    }
    let rights = read_dacl(src)?;
    if rights.empty {
        return Ok(());
    }
    write_dacl(dest, &rights)
}

/// Collects only the ACEs that are not inherited from the DACL of `path`.
fn read_dacl(path: &Path) -> Result<Dacl, ()> {
    let wide = win32_path::file_api_wide(path);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `wide` is NUL-terminated and alive during the call. `psd` is allocated only on
    //         success, and is always freed with `LocalFree` before leaving this function. `dacl`
    //         points inside `psd`, so it is not freed separately.
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        if status != ERROR_SUCCESS {
            // The wording shown to the user can say only "which ones could not be adjusted" (the
            // cause is not narrowed to one; the same convention as `ItemsNotTransferred`). **The
            // only form in which the cause can be traced is the log**, so the Win32 code is not
            // dropped here.
            log::warn!(
                "GetNamedSecurityInfoW failed: path={} code={}",
                path.display(),
                status.0
            );
            return Err(());
        }

        let mut control = 0u16;
        let mut revision = 0u32;
        let protected = GetSecurityDescriptorControl(psd, &mut control, &mut revision).is_ok()
            && control & SE_DACL_PROTECTED.0 != 0;

        // **Do not touch an item whose DACL is NULL** (even if it is blocked).
        //
        // A NULL DACL is the special state "everyone has full access", and **its meaning is the
        // exact opposite of a DACL with 0 ACEs (= nobody can enter)**. What this module can hold
        // is only a sequence of ACEs, so it can neither copy it faithfully nor write it back —
        // falling to "write a DACL of 0 entries with the block" just because `protected` is set
        // would **make an item that was wide open unopenable by anyone**. If it is not touched, it
        // simply stays under the OS's default handling (the current behavior).
        let Some(dacl) = dacl.as_ref() else {
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            return Ok(Dacl {
                acl: empty_acl(),
                protected,
                empty: true,
            });
        };

        let mut explicit: Vec<&ACE_HEADER> = Vec::new();
        for index in 0..dacl.AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, index, &mut ace).is_err() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceFlags & INHERITED_ACE_FLAG != 0 {
                continue;
            }
            explicit.push(header);
        }

        let acl = build_acl(&explicit);
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        let acl = acl?;
        let empty = !protected && explicit.is_empty();
        Ok(Dacl {
            acl,
            protected,
            empty,
        })
    }
}

/// Repacks a sequence of ACEs into one DACL (a DWORD sequence).
///
/// # Safety
///
/// Each element of `aces` must point at a valid ACE that is alive during the call.
unsafe fn build_acl(aces: &[&ACE_HEADER]) -> Result<Vec<u32>, ()> {
    let body: usize = aces.iter().map(|a| a.AceSize as usize).sum();
    let size = std::mem::size_of::<ACL>() + body;
    // Both `ACL` and each ACE have a size that is a multiple of 4, so no remainder arises, but
    // round up to be ready for future values.
    let mut buf = vec![0u32; size.div_ceil(4)];
    let acl = buf.as_mut_ptr() as *mut ACL;

    // SAFETY: `buf` holds at least `size` contiguous bytes and is placed on a DWORD boundary
    //         (`Vec<u32>`).
    unsafe {
        if InitializeAcl(acl, size as u32, ACL_REVISION).is_err() {
            return Err(());
        }
        for ace in aces {
            let ptr = *ace as *const ACE_HEADER as *const std::ffi::c_void;
            if AddAce(acl, ACL_REVISION, ACE_APPEND, ptr, ace.AceSize as u32).is_err() {
                return Err(());
            }
        }
    }
    Ok(buf)
}

/// A DACL that holds no ACE at all.
fn empty_acl() -> Vec<u32> {
    // SAFETY: It is an empty sequence, so no reference is ever read.
    unsafe { build_acl(&[]) }.unwrap_or_default()
}

/// Sets the DACL of `path` to the contents of `desired`.
///
/// Whether it is blocked is **always stated explicitly, one way or the other**, with
/// `PROTECTED` / `UNPROTECTED_DACL_SECURITY_INFORMATION`. If omitted, the current block state is
/// left as is, and "re-inherit" succeeds without doing anything on a folder that is blocked.
fn write_dacl(path: &Path, desired: &Dacl) -> Result<(), ()> {
    if desired.acl.is_empty() {
        return Err(());
    }
    let wide = win32_path::file_api_wide(path);
    let protection = if desired.protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    // SAFETY: `wide` is NUL-terminated. `desired.acl` is a valid ACL built by [`build_acl`] and
    //         is alive during the call. The owner, group and SACL are not touched, so `None`.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            None,
            None,
            Some(desired.acl.as_ptr() as *const ACL),
            None,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        // Leave the code in the log for the same reason as on the reading side.
        log::warn!(
            "SetNamedSecurityInfoW failed: path={} code={}",
            path.display(),
            status.0
        );
        Err(())
    }
}

/// Whether the `(source, destination)` pair is subject to adjustment (#1583, review P2 of
/// PR #1823).
///
/// **Limited to two items on local volumes that both keep access rights** — the same volume or two
/// different ones (#2968). Both the description of the setting and
/// [`commands.md`](../../../../docs/dev/specs/operations/commands.md) promise "only between local
/// folders", so the decision is aligned with that. If only whether the destination returns
/// `FILE_PERSISTENT_ACLS` were checked, **an SMB share backed by NTFS** would slip through — the
/// DACL of a share that the user believes is "ignored" would be rewritten. Requiring a volume GUID
/// on both sides keeps it out.
///
/// Across two local volumes the shell copies (also for a move), so the destination gets only its
/// own inheritance (measured in #1589). `"preserve"` restores the source's DACL there just as on
/// one volume (the source still exists after a copy). `"reinherit"` finds nothing to drop and
/// writes nothing. A cross-volume **move** keeps the source's DACL only with `move_acl =
/// "preserve"` (#2970): the DACL is captured **before** the transfer ([`capture_transfer_acl`]),
/// because after the shell's own move the source is already gone; `copy_acl` does not apply to a
/// move.
///
/// Both decisions (local, keeps access rights) are derived from one query of [`volume_of`] per
/// side (deriving them twice from the same material would forget one of them). If either volume
/// cannot be resolved, it **falls to the side of not adjusting**.
pub(crate) fn is_adjustable_pair(src: &Path, dest: &Path) -> bool {
    pair_is_adjustable(volume_of(src).as_ref(), volume_of(dest).as_ref())
}

/// The decision of [`is_adjustable_pair`] itself. It is separated from the lookup so that
/// accepting two different volumes can be measured **without a second local volume** (CI has none;
/// a developer can attach one for #1589's tests, but they are skipped otherwise).
///
/// The source must keep access rights too: from a FAT / exFAT volume there is no DACL to carry,
/// and its absence must not be written over the destination's inheritance.
pub(crate) fn pair_is_adjustable(from: Option<&Volume>, to: Option<&Volume>) -> bool {
    match (from, to) {
        (Some(from), Some(to)) => from.persists_acls && to.persists_acls,
        _ => false,
    }
}

/// The local volume that a path sits on. It exists only for a volume with a GUID name
/// (`\\?\Volume{GUID}\`), which is **available only for local volumes** — so having one at all is
/// the decision "not on the network" (for both UNC and a network drive,
/// `GetVolumeNameForVolumeMountPointW` fails). Which volume it is does not matter to the pair rule
/// since #2968; the identity is [`volume_guid_of`].
pub(crate) struct Volume {
    /// Whether it persists access rights (`FILE_PERSISTENT_ACLS`). A local exFAT / FAT volume has a
    /// GUID but does not persist them, so this is looked at separately from being local.
    pub(crate) persists_acls: bool,
}

/// Looks up the GUID name (a UTF-16 sequence of the form `\\?\Volume{GUID}\`) of the volume that
/// `path` sits on. `None` if it cannot be resolved (= a volume without a GUID, such as one on the
/// network or a network drive).
///
/// It is **available only for local volumes**, so being able to get it also serves as the
/// decision "not on the network" (for both UNC and a network drive,
/// `GetVolumeNameForVolumeMountPointW` fails). It is also used for comparing identity — several
/// drive letters and mount points can be attached to the same volume, so the spelling of the root
/// cannot be compared (the parallelization key resolution of #1475 shares this too).
pub(crate) fn volume_guid_of(path: &Path) -> Option<Vec<u16>> {
    guid_of_root(&volume_root_of(path)?)
}

/// The identity key of the volume that `path` sits on (#2621). For a local volume it is the GUID
/// name; for a volume without a GUID (a network share or a network drive) it is the spelling of
/// the root case-folded to lowercase. `None` if even the root cannot be resolved.
///
/// The spelling of the root is compared only when there is no GUID — pointing at the same share
/// by a drive letter and by UNC looks like two different things, but that error falls to the side
/// of "treated as a different volume although it is the same place" (only slower).
pub(crate) fn volume_identity_of(path: &Path) -> Option<Vec<u16>> {
    let root = volume_root_of(path)?;
    if let Some(guid) = guid_of_root(&root) {
        return Some(guid);
    }
    let end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
    Some(
        String::from_utf16_lossy(&root[..end])
            .to_lowercase()
            .encode_utf16()
            .collect(),
    )
}

/// The root (NUL-terminated) of the volume that `path` sits on.
fn volume_root_of(path: &Path) -> Option<Vec<u16>> {
    let wide = win32_path::file_api_wide(path);
    // The path of a volume does not exceed `MAX_PATH + 1` (the documented upper limit of
    // `GetVolumePathNameW`). Even if the input is long with `\\?\`, what is returned is a short
    // form such as `\\?\C:\`.
    let mut root = vec![0u16; 261];
    // SAFETY: `wide` is NUL-terminated. `root` is the mutable buffer to write into.
    unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut root) }.ok()?;
    Some(root)
}

/// Looks up the GUID name (without NUL termination) from the root of a volume.
fn guid_of_root(root: &[u16]) -> Option<Vec<u16>> {
    let mut guid = vec![0u16; 50];
    // SAFETY: `root` is a path that `GetVolumePathNameW` wrote NUL-terminated. The GUID name fits
    //         in the 49 characters + NUL of `\\?\Volume{………}\` (the documented form).
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut guid) }.ok()?;
    if let Some(end) = guid.iter().position(|&c| c == 0) {
        guid.truncate(end);
    }
    Some(guid)
}

/// Looks up the volume that `path` sits on. `None` if it cannot be resolved (= fall to the side
/// of not adjusting).
pub(crate) fn volume_of(path: &Path) -> Option<Volume> {
    let root = volume_root_of(path)?;
    // Only whether it resolves is used: without a GUID the path is on the network.
    guid_of_root(&root)?;

    let mut flags = 0u32;
    // SAFETY: `root` is the same NUL-terminated path as above. The other outputs are not needed,
    //         so `None`.
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            None,
            None,
            None,
            Some(&mut flags),
            None,
        )
    }
    .is_ok();

    Some(Volume {
        persists_acls: ok && (flags & FILE_PERSISTENT_ACLS) != 0,
    })
}
