//! Abstraction of the operations a job delegates to the UI (conflict resolution and the like).
//!
//! File operation jobs run on backend worker threads, but only the overwrite confirmation, when a
//! file with the same name exists at the copy/move destination, involves the UI. `JobUiDelegate`
//! delegates this confirmation and isolates UI dependencies such as HWND on the implementation side
//! (`Win32JobUiDelegate` in presentation). It corresponds to `AskUserActionInterface` /
//! `JobUiDelegate` of KIO.

use crate::domain::file_system::{FailureDetail, NameEquivalence, UnfinishedItem};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The result of the overwrite operation the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    /// Keep the existing item and copy/move under a different name (#801).
    KeepBoth,
    /// Same as above, applied to all following conflicts.
    KeepBothAll,
    Cancel,
}

/// The conflict resolution for one file, after the "apply to all" state has been resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Overwrite,
    Skip,
    /// Keep the existing item and write under a different name. **The caller decides the new
    /// name** — the rule for unique names is held by `application::unique_name`, and the means of
    /// detecting an existing item (`exists` / `resolve_existing` / the server's `Overwrite: F`)
    /// differs per FS, so no name is carried here.
    KeepBoth,
    Cancel,
}

/// The comparison material for one side (the source or the destination) of a conflicting item
/// (#801).
///
/// Every field is an `Option` because some values cannot be obtained depending on the FS (the
/// folder size of a cloud, the modification time inside an archive, and so on). A field that could
/// not be obtained is passed as `None`, and the dialog side omits that row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConflictSide {
    pub size: Option<u64>,
    pub modified: Option<std::time::SystemTime>,
    pub is_dir: bool,
    /// Carried only to pick the icon in the overwrite dialog (#3066): a Google-native item is
    /// shown with the icon of the extension Drive for desktop registers for it.
    pub subkind: Option<crate::domain::file_system::ItemSubkind>,
}

impl ConflictSide {
    /// Extracts the comparison material from an item that has already been obtained.
    ///
    /// Every route that detects a conflict holds a `FileItem`, so there is exactly one way of
    /// extracting it, here (if the same conversion were written across layers, the display would
    /// diverge when only one of them is fixed).
    pub fn of(item: &crate::domain::file_system::FileItem) -> Self {
        Self {
            // The `size` of a directory is 0 or undefined depending on the FS, so it cannot be
            // used for comparison.
            size: (!item.is_dir()).then_some(item.size),
            modified: item.last_modified,
            is_dir: item.is_dir(),
            subkind: item.subkind,
        }
    }
}

/// The full set of material for the user to decide about one overwrite conflict (#801).
///
/// A route that knows only the name (an FS where obtaining metadata needs an extra round trip and
/// that cannot afford that round trip) builds it with [`ConflictInfo::named`]. Both sides become
/// `ConflictSide::default()`, and the dialog shows only the name as before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictInfo {
    /// The name about to be written (= the name of the source).
    ///
    /// **It is not necessarily the name of the entity at the destination.** On an FS that detects
    /// collisions by folding case and accents (one whose [`NameEquivalence`] is not `Exact`),
    /// trying to write `Test.txt` can hit `tèst.txt`. The real name on the destination side is
    /// obtained with [`dest_name`].
    ///
    /// [`NameEquivalence`]: crate::domain::file_system::NameEquivalence
    /// [`dest_name`]: Self::dest_name
    pub name: String,
    /// The name of the item that actually exists at the destination. It differs from
    /// [`name`](Self::name) only when the collision was detected by folding.
    ///
    /// `None` means "could not be obtained" — the route of [`ConflictInfo::named`], and the route
    /// where obtaining the metadata failed. Read it through [`dest_name`](Self::dest_name), which
    /// falls back to `name`.
    pub dest_name: Option<String>,
    /// The side about to be written.
    pub source: ConflictSide,
    /// The side that is already at the destination.
    pub dest: ConflictSide,
    /// The tolerance within which modification times count as "the same time" (#1485). Used for the
    /// judgment by which the dialog puts a "newer" mark.
    ///
    /// **It is stamped in exactly one place, [`ConflictResolver`]** (right before asking the
    /// delegate). The routes that detect conflicts are scattered per FS (cloud, WebDAV, S3, across
    /// FSs), and the settings do not reach them — stamping in the resolver that every route
    /// necessarily passes through leaves nothing missed, compared with carrying it to every route.
    ///
    /// The default here is also the default of the settings (2 seconds). A `ConflictInfo` that was
    /// not stamped is merely "treated like a user who has not touched the settings", and does not
    /// lean in the direction that breaks the judgment.
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// The boundary path of the source item as it was submitted to the FS call, when the FS sets it
    /// ([`for_source`](Self::for_source)). `None` for the FSs that name the item as the job did.
    pub src: Option<PathBuf>,
}

impl ConflictInfo {
    /// A conflict where only the name is known.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// A conflict where the metadata of both sides is available.
    ///
    /// Add the real name of the destination with [`with_dest_name`](Self::with_dest_name). On an FS
    /// that detects collisions by folding, omitting it leaves the dialog unable to say "which one
    /// will disappear" (#1186).
    pub fn new(name: impl Into<String>, source: ConflictSide, dest: ConflictSide) -> Self {
        Self {
            name: name.into(),
            dest_name: None,
            source,
            dest,
            timestamp_tolerance: Default::default(),
            src: None,
        }
    }

    /// Attaches the source item as it was submitted to the FS call. Set by a server-side FS whose
    /// conflict name may differ from the name the job submitted (e.g. the current name of a source
    /// renamed after it was put on the clipboard), so that a skip is attributed to the item and not to
    /// a name (#3420).
    pub fn for_source(mut self, src: &Path) -> Self {
        self.src = Some(src.to_path_buf());
        self
    }

    /// Stamps the modification time tolerance (#1485). Called by [`ConflictResolver`] right before
    /// it asks the delegate.
    pub fn with_timestamp_tolerance(
        mut self,
        tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Self {
        self.timestamp_tolerance = tolerance;
        self
    }

    /// Attaches the name of the item that actually exists at the destination.
    ///
    /// Every route that detected a conflict holds the existing `FileItem`, so no additional round
    /// trip is needed.
    pub fn with_dest_name(mut self, name: impl Into<String>) -> Self {
        self.dest_name = Some(name.into());
        self
    }

    /// The name of the item that actually exists at the destination. If it was not obtained, fall
    /// back to [`name`](Self::name).
    pub fn dest_name(&self) -> &str {
        self.dest_name.as_deref().unwrap_or(&self.name)
    }

    /// Whether the spelling of the name differs between the source and the destination (= whether
    /// the conflict was detected by folding).
    ///
    /// The dialog attaches the real names to both sides only when this is true. Attaching them when
    /// it is false (an ordinary same-name collision) would make the appearance merely redundant in
    /// the great majority of conflicts.
    pub fn names_differ(&self) -> bool {
        self.dest_name() != self.name
    }
}

/// The default action of unattended mode (#1448). Instead of asking at every collision, one
/// action is chosen in advance.
///
/// **"Ask" is not here** — it is the `None` of `Option<UnattendedPolicy>`, and represents the
/// current behavior that does not use unattended mode. If it were mixed into the enum,
/// [`ConflictResolver::unattended`] would return `Some` even for a resolver that chose "ask", and
/// the side that reads whether suppressing the confirmation is needed (the flag mapping of the
/// local FS) would have to add one more branch every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattendedPolicy {
    /// Always overwrite.
    Overwrite,
    /// Always skip (keep the existing item and do not write).
    Skip,
    /// Always write under a different name (the existing item is kept too).
    KeepBoth,
    /// Overwrite if the source is newer, otherwise skip.
    ///
    /// **Skips when the material for the judgment (the modification times of both sides) is
    /// incomplete.** Unattended mode cannot ask, so if it must lean toward the side that is not
    /// known, the only option is the side that does not destroy the existing item.
    KeepNewer,
}

impl UnattendedPolicy {
    /// Resolves it from the spelling in the settings. **Unset, `"off"` and unknown spellings are
    /// all `None` = ask.**
    ///
    /// Falling back to the default on an unknown spelling is the same as other settings (ACL,
    /// icons). The "default" here is the current behavior = the asking side, so a typo never turns
    /// into an unattended bulk overwrite.
    pub fn from_config_str(value: Option<&str>) -> Option<Self> {
        match value?.trim() {
            "overwrite" => Some(Self::Overwrite),
            "skip" => Some(Self::Skip),
            "keep-both" => Some(Self::KeepBoth),
            "newer" => Some(Self::KeepNewer),
            _ => None,
        }
    }

    /// The spelling to save. Paired with [`from_config_str`](Self::from_config_str).
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Overwrite => "overwrite",
            Self::Skip => "skip",
            Self::KeepBoth => "keep-both",
            Self::KeepNewer => "newer",
        }
    }

    /// The spelling that represents "ask" (no unattended mode).
    pub const OFF: &'static str = "off";

    /// The order in which the choices are listed to the user (the **single source**). The first is
    /// `None` = "ask" = the current behavior, and the rest follow in declaration order.
    ///
    /// The "unattended mode" combo of the settings dialog (#1448) and the "on conflict" combo of the
    /// destination input dialog (#2017; the policy for that one transfer only) draw on this same
    /// order. `Option`s are listed because "ask" is not a value of this enum (`None` is it). If the
    /// order were held in two places, the moment one choice is inserted the label of one and the
    /// saved value would be swapped.
    ///
    /// **That the first is `None`** is pinned by a test, because if the order were changed, the
    /// copies of a user who has not touched the settings would silently start overwriting.
    pub const CHOICES: [Option<Self>; 5] = [
        None,
        Some(Self::Overwrite),
        Some(Self::Skip),
        Some(Self::KeepBoth),
        Some(Self::KeepNewer),
    ];
}

/// Abstraction of the operations a job (worker thread) delegates to the UI.
pub trait JobUiDelegate: Send + Sync {
    /// Asks for the overwrite choice when a file with the same name exists at the copy/move
    /// destination.
    ///
    /// When `multiple` is `true` (during a multi-file operation), it asks with "apply to the
    /// rest".
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice;

    /// Asks for the password of an encrypted archive (#1397). `None` is the user's abort.
    ///
    /// `archive_name` is the file name of the archive (not the path). `retry` means "the key passed
    /// just before was wrong"; when true, the wording changes to a re-entry prompt.
    ///
    /// The default is to **abort without asking**. This keeps a test delegate or a route without an
    /// HWND from leaning toward "answering something on its own" every time an implementation is
    /// added (unlike the default of overwriting, a key cannot be guessed).
    fn ask_archive_password(&self, _archive_name: &str, _retry: bool) -> Option<String> {
        None
    }
}

/// A delegate that asks nothing and always overwrites. Used in tests and headless operation (no
/// HWND).
pub struct NoopJobUiDelegate;

impl JobUiDelegate for NoopJobUiDelegate {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        OverwriteChoice::Overwrite
    }
}

/// A helper that holds the "apply to all" state of conflict resolution (`overwrite_all` /
/// `skip_all`) and asks the `JobUiDelegate` only when necessary.
///
/// Used to remove direct writes of state flags from the copy/move loop. One instance is created
/// per operation (multiple files).
pub struct ConflictResolver<'a> {
    /// What this transfer has placed so far (#3404).
    own_items: OwnItems,
    /// Whether the item being transferred meets an earlier item of the same transfer
    /// ([`set_against_own`](Self::set_against_own)).
    against_own: bool,
    /// Whether an item was left out because of `against_own`.
    kept_own: bool,
    /// The names whose existing item was left as it is, so that the transfer placed nothing there.
    /// `true` = the item was placed under another name ("Keep both").
    left_names: Vec<(String, bool)>,
    /// The skips since the last [`take_left_names`](Self::take_left_names), recorded always (not only
    /// when [`tracks_own_items`](Self::tracks_own_items)), with the source the FS attached
    /// ([`ConflictInfo::for_source`]). They feed the "Skipped" rows of server-side transfers (#3420).
    skipped: Vec<(String, Option<PathBuf>)>,
    /// The overwrites the FS refused since the last [`take_left_names`](Self::take_left_names)
    /// (#3423).
    refused: Vec<RefusedOverwrite>,
    delegate: &'a dyn JobUiDelegate,
    multiple: bool,
    overwrite_all: bool,
    skip_all: bool,
    /// "Keep both from now on too" (#801).
    keep_both_all: bool,
    /// How many conflicts were resolved as an overwrite (`Overwrite`). Used by the Undo foundation
    /// (#560) for the reversibility judgment (a copy/move in which an overwrite happened loses the
    /// existing item through the reverse operation, so it is not made an Undo target).
    /// **Not counted for `KeepBoth`** — the existing item is kept, so the reverse operation loses
    /// nothing. An overwrite that was then not carried out is taken back
    /// ([`withdraw_overwrite`](Self::withdraw_overwrite)), so this is a count and not a flag.
    overwrites: usize,
    /// Whether the permission to overwrite was presented to the user and approved **before this
    /// operation started** (#940).
    preapproved: bool,
    /// The default action of unattended mode (#1448). `None` asks the delegate as before.
    ///
    /// The point is that it is **held by the resolver**. Every route that resolves conflicts
    /// (cloud, across FSs, WebDAV, the local native transfer) already receives a
    /// `&mut ConflictResolver`, so the policy reaches all routes without changing a single FS
    /// signature.
    unattended: Option<UnattendedPolicy>,
    /// The tolerance within which modification times count as "the same time" (#1485). Stamped
    /// into the [`ConflictInfo`] right before asking the delegate, and the "newer" mark of the
    /// dialog follows it.
    ///
    /// **[`UnattendedPolicy::KeepNewer`] of unattended mode does not look at it** (see
    /// [`keep_newer`]).
    timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
}

impl<'a> ConflictResolver<'a> {
    /// `delegate`: the delegate for the overwrite confirmation. `multiple`: `true` for a multi-file
    /// operation.
    pub fn new(delegate: &'a dyn JobUiDelegate, multiple: bool) -> Self {
        Self {
            own_items: OwnItems::default(),
            against_own: false,
            kept_own: false,
            left_names: Vec::new(),
            skipped: Vec::new(),
            refused: Vec::new(),
            delegate,
            multiple,
            overwrite_all: false,
            skip_all: false,
            keep_both_all: false,
            overwrites: 0,
            preapproved: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
        }
    }

    /// A resolver for unattended mode (#1448). Conflicts are resolved immediately by `policy`, and
    /// the delegate is not asked.
    ///
    /// It accepts `multiple` because there is no route that returns the policy to "ask" — this
    /// resolver never calls the delegate, so `multiple` is unused, but being constructible with the
    /// same arguments as [`new`](Self::new) makes the caller's branching one level shallower.
    pub fn with_unattended(
        delegate: &'a dyn JobUiDelegate,
        multiple: bool,
        policy: UnattendedPolicy,
    ) -> Self {
        Self {
            unattended: Some(policy),
            ..Self::new(delegate, multiple)
        }
    }

    /// Builds a resolver from the policy and tolerance resolved from the settings. When `policy` is
    /// `None`, it behaves like [`new`](Self::new).
    ///
    /// The branch of "unattended mode or not" is closed in this one place — if the same `match`
    /// were written in `CopyJob` and `MoveJob`, only one of them could have its default direction
    /// changed. `timestamp_tolerance` (#1485) is also distributed from here for the same reason.
    pub fn for_policy(
        delegate: &'a dyn JobUiDelegate,
        multiple: bool,
        policy: Option<UnattendedPolicy>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Self {
        let base = match policy {
            Some(policy) => Self::with_unattended(delegate, multiple, policy),
            None => Self::new(delegate, multiple),
        };
        Self {
            timestamp_tolerance,
            ..base
        }
    }

    /// A resolver that resolves overwrites as **pre-approved** (folder sync, #940).
    ///
    /// Sync is executed after showing "what will be overwritten" in a list and obtaining approval,
    /// so asking again during execution would be a double confirmation. Moreover, a difference
    /// would be inserted between what was shown in the preview and what actually happens, namely
    /// the user's additional judgment (the acceptance criterion "preview = what is executed").
    ///
    /// The FS side reads [`is_preapproved`](Self::is_preapproved), and an FS that has the OS's
    /// native confirmation UI (local) suppresses it too.
    pub fn preapproved(delegate: &'a dyn JobUiDelegate) -> Self {
        Self {
            own_items: OwnItems::default(),
            against_own: false,
            kept_own: false,
            left_names: Vec::new(),
            skipped: Vec::new(),
            refused: Vec::new(),
            delegate,
            multiple: true,
            // Also block the route that asks the delegate (cloud FSs go through this one).
            overwrite_all: true,
            skip_all: false,
            keep_both_all: false,
            overwrites: 0,
            preapproved: true,
            // A pre-approval does not ask the delegate, so there is no dialog to stamp into
            // (#1485). The judgment of differences has been done by the scan (`SyncScanJob`), and
            // the settings reach it.
            timestamp_tolerance: Default::default(),
            // Sync is similar to unattended mode in that it **overwrites without asking**, but the
            // grounds differ — for unattended mode it is the result of the user approving a list
            // beforehand, whereas here it is the default written in the settings.
            // If `Overwrite` were put here, sync would go through the same branch as unattended
            // mode in the local flag mapping, and would stay green even if `preapproved` were
            // removed.
            unattended: None,
        }
    }

    /// The default action of unattended mode (#1448). `None` is "ask at every collision" = the
    /// current behavior.
    ///
    /// Read by an FS without its own confirmation UI (the local native transfer) to decide the
    /// flags passed to the shell.
    pub fn unattended(&self) -> Option<UnattendedPolicy> {
        self.unattended
    }

    /// Whether overwrites are pre-approved. Used by an FS that performs native transfers to decide
    /// whether to show the OS's overwrite confirmation dialog.
    pub fn is_preapproved(&self) -> bool {
        self.preapproved
    }

    /// Whether the transfer has to remember what it places (#3404). Not for a folder sync, whose list
    /// was approved as it is, and not for "Keep both", which never replaces anything.
    pub fn tracks_own_items(&self) -> bool {
        !self.preapproved && self.unattended != Some(UnattendedPolicy::KeepBoth)
    }

    /// Whether an item that meets an earlier item of the same transfer is left at the source without a
    /// question (#3404): unattended, and after "Overwrite all" in the confirmation. That answer was
    /// given about what is at the destination, not about the transfer's own items.
    pub fn protects_own_items(&self) -> bool {
        self.tracks_own_items() && (self.unattended.is_some() || self.overwrite_all)
    }

    /// What this transfer has placed so far.
    pub fn own_items(&self) -> &OwnItems {
        &self.own_items
    }

    /// See [`own_items`](Self::own_items).
    pub fn own_items_mut(&mut self) -> &mut OwnItems {
        &mut self.own_items
    }

    /// Announces whether the next item meets an earlier one of the same transfer. For a server-side
    /// transfer, which cannot tell by itself (#3404).
    pub fn set_against_own(&mut self, against_own: bool) {
        self.against_own = against_own;
        self.kept_own = false;
    }

    /// Whether the item announced by [`set_against_own`](Self::set_against_own) was left out because
    /// of the earlier one.
    pub fn kept_own(&self) -> bool {
        self.kept_own
    }

    /// Whether the rest of the transfer replaces nothing any more ("Skip all" / "Keep both for all").
    pub fn replaces_nothing_more(&self) -> bool {
        self.skip_all || self.keep_both_all
    }

    /// The skipped names, with the source the FS attached, since the last
    /// [`take_left_names`](Self::take_left_names) (#3420).
    pub fn skipped(&self) -> &[(String, Option<PathBuf>)] {
        &self.skipped
    }

    /// Takes the names whose existing item was left as it is since the last call, and whether the item
    /// was placed under another name instead.
    pub fn take_left_names(&mut self) -> Vec<(String, bool)> {
        self.skipped.clear();
        self.refused.clear();
        std::mem::take(&mut self.left_names)
    }

    /// Takes back the last [`Overwrite`](ConflictResolution::Overwrite) answer, which is not carried
    /// out: the existing item stays (#3423).
    pub fn withdraw_overwrite(&mut self) {
        self.overwrites = self.overwrites.saturating_sub(1);
    }

    /// Notes that a server-side FS does not carry out the overwrite it was just told to do, because a
    /// folder is involved and the existing item would be lost (#3423). Both items stay as they are,
    /// the transfer goes on, and the job lists `src` with the reason.
    ///
    /// `src` is the item as it was submitted to the FS call, `name` the one given to
    /// [`resolve`](Self::resolve).
    pub fn refuse_overwrite(
        &mut self,
        src: &Path,
        name: &str,
        source_is_dir: bool,
        dest_is_dir: bool,
    ) {
        self.withdraw_overwrite();
        let detail = if source_is_dir == dest_is_dir {
            FailureDetail::of(&crate::domain::error::AppError::OverwriteUnsupported(
                name.to_string(),
            ))
        } else {
            FailureDetail::other_kind()
        };
        log::info!("not overwritten, because a folder is involved: {src:?} -> {name:?}");
        self.refused.push(RefusedOverwrite {
            src: src.to_path_buf(),
            detail,
        });
        if self.tracks_own_items() {
            self.left_names.push((name.to_string(), false));
        }
    }

    /// The overwrites refused since the last [`take_left_names`](Self::take_left_names) (#3423).
    pub fn refused(&self) -> &[RefusedOverwrite] {
        &self.refused
    }

    /// Whether an overwrite has been resolved even once through this resolver (#560).
    pub fn overwrote(&self) -> bool {
        self.overwrites > 0
    }

    /// Whether the next [`resolve`](Self::resolve) needs the contents of the [`ConflictInfo`].
    ///
    /// When false, the caller **can skip the collection itself**. Depending on the FS, collection
    /// is a round trip (`get_item` / listing children / PROPFIND), so paying for items known to be
    /// unnecessary would become a pile of wasted round trips in a bulk copy of many selected items.
    /// To skip it, pass [`ConflictInfo::named`] (the result is decided without looking at the
    /// name).
    ///
    /// **It is not "whether it asks"** (#1448). The "keep the newer" of unattended mode does not
    /// ask the delegate, but it compares the modification times of both sides, so it needs the
    /// material — if the name `needs_conflict_info` were kept while returning `true`, a reader could
    /// read it as "unattended even though it asks?", and conversely folding it into "does not ask =
    /// can be skipped" would leave the comparison material empty, and the policy would silently
    /// lean toward skipping everything.
    pub fn needs_conflict_info(&self) -> bool {
        match self.unattended {
            // Modification times are compared, so the material is needed.
            Some(UnattendedPolicy::KeepNewer) => true,
            // The answer is decided without looking at the name.
            Some(_) => false,
            None => !(self.skip_all || self.keep_both_all || self.overwrite_all),
        }
    }

    /// Resolves the conflict for one file.
    ///
    /// If an "all …" choice has already been selected, the delegate is not asked, and the conflict
    /// is resolved immediately from the held state.
    pub fn resolve(&mut self, conflict: &ConflictInfo) -> ConflictResolution {
        let resolution = self.resolve_inner(conflict);
        match resolution {
            ConflictResolution::Overwrite => self.overwrites += 1,
            ConflictResolution::Skip | ConflictResolution::KeepBoth => {
                if resolution == ConflictResolution::Skip {
                    self.skipped
                        .push((conflict.name.clone(), conflict.src.clone()));
                }
                if self.tracks_own_items() {
                    self.left_names.push((
                        conflict.name.clone(),
                        resolution == ConflictResolution::KeepBoth,
                    ));
                }
            }
            _ => {}
        }
        resolution
    }

    fn resolve_inner(&mut self, conflict: &ConflictInfo) -> ConflictResolution {
        if self.against_own && self.protects_own_items() {
            self.kept_own = true;
            return ConflictResolution::Skip;
        }
        // Unattended mode (#1448) is checked before the "all …" flags. This resolver never calls
        // the delegate, so `skip_all` and the like are never set, but putting it later would read
        // as "they could be set", and later only one of them would be touched.
        if let Some(policy) = self.unattended {
            return match policy {
                UnattendedPolicy::Overwrite => ConflictResolution::Overwrite,
                UnattendedPolicy::Skip => ConflictResolution::Skip,
                UnattendedPolicy::KeepBoth => ConflictResolution::KeepBoth,
                UnattendedPolicy::KeepNewer => keep_newer(conflict),
            };
        }
        if self.skip_all {
            return ConflictResolution::Skip;
        }
        if self.keep_both_all {
            return ConflictResolution::KeepBoth;
        }
        if self.overwrite_all {
            return ConflictResolution::Overwrite;
        }
        // The tolerance is stamped here (#1485). The settings do not reach the side that creates
        // conflicts (the FS implementations), so it is added at **this one point that every route
        // necessarily passes through**. The clone happens only in the branch that actually asks.
        let conflict = conflict
            .clone()
            .with_timestamp_tolerance(self.timestamp_tolerance);
        match self.delegate.ask_overwrite(&conflict, self.multiple) {
            OverwriteChoice::Overwrite => ConflictResolution::Overwrite,
            OverwriteChoice::OverwriteAll => {
                self.overwrite_all = true;
                ConflictResolution::Overwrite
            }
            OverwriteChoice::Skip => ConflictResolution::Skip,
            OverwriteChoice::SkipAll => {
                self.skip_all = true;
                ConflictResolution::Skip
            }
            OverwriteChoice::KeepBoth => ConflictResolution::KeepBoth,
            OverwriteChoice::KeepBothAll => {
                self.keep_both_all = true;
                ConflictResolution::KeepBoth
            }
            OverwriteChoice::Cancel => ConflictResolution::Cancel,
        }
    }
}

/// An overwrite that a server-side FS did not carry out
/// ([`ConflictResolver::refuse_overwrite`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedOverwrite {
    /// The item as it was submitted to the FS call.
    pub src: PathBuf,
    /// The reason for the list.
    pub detail: FailureDetail,
}

/// What one transfer has placed at the destination (#3404).
///
/// A later item of the same transfer that lands on one of them must not be taken for a conflict with
/// the user's own item.
#[derive(Default)]
pub struct OwnItems {
    /// Destination folder → folded name → the items with that name. The fold is coarser than the rule
    /// of any file system; the caller of [`find`](Self::find) decides.
    dirs: HashMap<PathBuf, HashMap<String, Vec<(String, OwnItem)>>>,
    /// The folders in which everything counts as placed by the transfer: a native transfer carried
    /// them as a whole, so what is in them is not known one by one.
    whole: HashSet<PathBuf>,
}

/// One item of [`OwnItems`].
pub enum OwnItem {
    /// A folder, with the path its children were placed in.
    Dir(PathBuf),
    /// A file, or whatever a native transfer carried as a whole. The details are noted only for "Keep
    /// the newer one", which can still replace it.
    Item(Option<Box<OwnFile>>),
}

/// What is needed to list an already placed file after a newer one replaced it.
pub struct OwnFile {
    /// The modification time of the source. The one at the destination may be the time of the upload.
    pub modified: Option<SystemTime>,
    /// The row for the list.
    pub row: UnfinishedItem,
}

impl OwnItems {
    /// A key that is equal for every pair of names that some file system takes for one.
    pub fn fold(name: &str) -> String {
        NameEquivalence::IgnoreCaseAndAccents
            .name_key(name)
            .to_uppercase()
    }

    /// Notes that everything in `dir` was placed by the transfer.
    pub fn note_whole(&mut self, dir: &Path) {
        self.whole.insert(dir.to_path_buf());
    }

    /// Whether everything in `dir` was placed by the transfer.
    pub fn is_whole(&self, dir: &Path) -> bool {
        self.whole.contains(dir)
    }

    /// Notes that `item` was placed as `name` in `dir`. An earlier one under the same spelling is
    /// replaced.
    pub fn note(&mut self, dir: &Path, name: &str, item: OwnItem) {
        let names = self.dirs.entry(dir.to_path_buf()).or_default();
        let same_fold = names.entry(Self::fold(name)).or_default();
        match same_fold.iter_mut().find(|(other, _)| other == name) {
            Some((_, placed)) => *placed = item,
            None => same_fold.push((name.to_string(), item)),
        }
    }

    /// The item placed as `name` in `dir`. `same` decides about a name that is spelled differently, and
    /// is asked only then.
    pub fn find(
        &self,
        dir: &Path,
        name: &str,
        same: impl Fn(&str) -> bool,
    ) -> Option<(&str, &OwnItem)> {
        let same_fold = self.dirs.get(dir)?.get(&Self::fold(name))?;
        same_fold
            .iter()
            .find(|(other, _)| other == name)
            .or_else(|| same_fold.iter().find(|(other, _)| same(other)))
            .map(|(other, item)| (other.as_str(), item))
    }
}

/// The judgment for one item of "keep the newer" (#1448).
///
/// **Overwrites only when the source is strictly newer.** Equal times do not overwrite — the
/// contents are not necessarily the same, but since unattended mode cannot ask, leaning toward the
/// side that does not rewrite loses nothing. It also skips, for the same reason, on an FS where
/// even one side's modification time cannot be obtained (inside an archive, some clouds).
///
/// # Why it does **not** look at the tolerance (#1485)
///
/// The local native transfer entrusts this policy to the shell's `FOFX_KEEPNEWERFILE`, and there is
/// no means of passing the tolerance (with the flag the OS itself does the comparison of times).
/// If only this place were loosened, **the same setting and the same operation would become
/// different things depending on the kind of destination** — a file newer by 1 second would be
/// overwritten locally and skipped on a cloud. For the same reason that
/// `local_filesystem::transfer::expand_colliding_folders` deliberately aligns the granularity of
/// folder collisions, this is not split here.
///
/// The tolerance takes effect on the **display side** (the "newer" mark of the overwrite
/// confirmation dialog) and in the judgments of compare and sync; NextFiler compares there by
/// itself, so the same rule can be applied on every FS.
fn keep_newer(conflict: &ConflictInfo) -> ConflictResolution {
    match (conflict.source.modified, conflict.dest.modified) {
        (Some(src), Some(dest)) if src > dest => ConflictResolution::Overwrite,
        _ => ConflictResolution::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn conflict_side_of_carries_the_subkind() {
        use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
        use crate::domain::google_export::GoogleNativeKind;
        let subkind = Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document));
        let item = FileItem::new("x".into(), "x".into(), FileType::File, 0, None, 0);
        assert_eq!(ConflictSide::of(&item).subkind, None);
        assert_eq!(
            ConflictSide::of(&item.with_subkind(subkind)).subkind,
            subkind
        );
    }

    /// A test delegate that records the number of calls and returns a fixed choice.
    struct CountingDelegate {
        choice: OverwriteChoice,
        calls: AtomicUsize,
    }

    impl JobUiDelegate for CountingDelegate {
        fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.choice
        }
    }

    /// A helper to write a name-only conflict briefly, for the readability of the tests.
    fn info(name: &str) -> ConflictInfo {
        ConflictInfo::named(name)
    }

    fn delegate(choice: OverwriteChoice) -> CountingDelegate {
        CountingDelegate {
            choice,
            calls: AtomicUsize::new(0),
        }
    }

    #[test]
    fn overwrite_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::OverwriteAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "does not ask again after OverwriteAll"
        );
    }

    #[test]
    fn skip_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Skip);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Skip);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "does not ask again after SkipAll"
        );
    }

    #[test]
    fn single_choices_prompt_each_time() {
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            2,
            "a single Overwrite asks every time"
        );
    }

    #[test]
    fn cancel_is_propagated() {
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Cancel);
    }

    #[test]
    fn overwrote_tracks_any_overwrite() {
        // Once an overwrite has been resolved even one time, overwrote() is true (#560).
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert!(!r.overwrote());
        r.resolve(&info("a"));
        assert!(r.overwrote());
    }

    /// A refused overwrite (#3423) is not an overwrite, but it does not hide one that happened, and the
    /// name counts as left for the items after it.
    #[test]
    fn a_refused_overwrite_replaced_nothing() {
        let d = delegate(OverwriteChoice::OverwriteAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        r.refuse_overwrite(Path::new("/s/a"), "a", true, false);
        assert!(!r.overwrote());
        assert_eq!(r.refused().len(), 1);
        r.resolve(&info("b"));
        r.resolve(&info("c"));
        r.refuse_overwrite(Path::new("/s/c"), "c", true, true);
        assert!(r.overwrote(), "b was overwritten");
        assert_eq!(
            r.take_left_names(),
            [("a".to_string(), false), ("c".to_string(), false)]
        );
        assert!(r.refused().is_empty(), "cleared for the next group");
    }

    #[test]
    fn overwrote_false_when_only_skip() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        r.resolve(&info("b"));
        assert!(!r.overwrote(), "no overwrite happened with Skip only");
    }

    #[test]
    fn keep_both_all_skips_further_prompts() {
        // "Apply to the rest" takes effect for KeepBoth just as for overwrite/skip (#801 acceptance
        // condition).
        let d = delegate(OverwriteChoice::KeepBothAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::KeepBoth);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::KeepBoth);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "does not ask again after KeepBothAll"
        );
    }

    #[test]
    fn keep_both_prompts_each_time() {
        let d = delegate(OverwriteChoice::KeepBoth);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve(&info("a")), ConflictResolution::KeepBoth);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::KeepBoth);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            2,
            "a single KeepBoth asks every time"
        );
    }

    #[test]
    fn keep_both_never_marks_an_overwrite() {
        // The existing item is kept and the copy is written under a different name, so the reverse
        // operation loses nothing. If this were set, the operation would drop out of the Undo
        // targets (#560).
        let d = delegate(OverwriteChoice::KeepBothAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        r.resolve(&info("b"));
        assert!(!r.overwrote());
    }

    #[test]
    fn needs_conflict_info_turns_off_once_an_all_choice_is_locked_in() {
        // Once an "all …" choice is settled, nothing is asked = there is no need to collect the
        // comparison material either. If this always returned true, a bulk copy of 100 items would
        // needlessly pay for 100 round trips.
        for all in [
            OverwriteChoice::OverwriteAll,
            OverwriteChoice::SkipAll,
            OverwriteChoice::KeepBothAll,
        ] {
            let d = delegate(all);
            let mut r = ConflictResolver::new(&d, true);
            assert!(r.needs_conflict_info(), "{all:?}: asks for the first");
            r.resolve(&info("a"));
            assert!(!r.needs_conflict_info(), "{all:?}: not asked afterwards");
        }
        // A single choice leaves no state, so it asks for the next item too.
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve(&info("a"));
        assert!(r.needs_conflict_info());
        // A pre-approved one (#940) does not ask from the start.
        assert!(!ConflictResolver::preapproved(&d).needs_conflict_info());
    }

    #[test]
    fn conflict_info_carries_both_sides() {
        // The name-only route has both sides empty (the dialog omits the metadata rows).
        let named = ConflictInfo::named("a.txt");
        assert_eq!(named.source, ConflictSide::default());
        assert_eq!(named.dest, ConflictSide::default());

        let source = ConflictSide {
            size: Some(10),
            modified: None,
            is_dir: false,
            subkind: None,
        };
        let dest = ConflictSide {
            size: Some(20),
            modified: None,
            is_dir: false,
            subkind: None,
        };
        let full = ConflictInfo::new("a.txt", source, dest);
        assert_eq!(full.name, "a.txt");
        assert_eq!(full.source.size, Some(10));
        assert_eq!(full.dest.size, Some(20));
    }

    #[test]
    fn the_dest_name_falls_back_to_the_source_name() {
        // On the route where the real name of the destination could not be obtained (`named` /
        // metadata retrieval failure), it asks with one name as before. If this fell to an empty
        // string, the heading of the dialog would have no name.
        assert_eq!(ConflictInfo::named("a.txt").dest_name(), "a.txt");
        assert!(!ConflictInfo::named("a.txt").names_differ());
        let info = ConflictInfo::new("a.txt", ConflictSide::default(), ConflictSide::default());
        assert_eq!(info.dest_name(), "a.txt");
        assert!(!info.names_differ());
    }

    #[test]
    fn a_folded_conflict_keeps_both_names() {
        // A conflict detected by folding case and accents (#1186). The one that disappears is the
        // `tèst.txt` at the destination, so its real name must survive to the end.
        let info = ConflictInfo::new("Test.txt", ConflictSide::default(), ConflictSide::default())
            .with_dest_name("tèst.txt");
        assert_eq!(info.name, "Test.txt");
        assert_eq!(info.dest_name(), "tèst.txt");
        assert!(info.names_differ());
    }

    #[test]
    fn an_exact_match_is_not_reported_as_differing() {
        // An ordinary collision that matched without folding. Attaching the real name does not make
        // it a "mismatch" (the condition for not changing the appearance of the dialog).
        let info = ConflictInfo::new("a.txt", ConflictSide::default(), ConflictSide::default())
            .with_dest_name("a.txt");
        assert!(!info.names_differ());
    }

    #[test]
    fn preapproved_overwrites_without_asking() {
        // A pre-approved one (#940) never asks the delegate. Asking would be a double confirmation,
        // and the user's additional judgment would be inserted between what was shown in the
        // preview and what actually happens.
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::preapproved(&d);
        assert!(r.is_preapproved());
        assert_eq!(r.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(r.resolve(&info("b")), ConflictResolution::Overwrite);
        assert_eq!(d.calls.load(Ordering::Relaxed), 0);
        assert!(r.overwrote());
    }

    #[test]
    fn plain_resolver_is_not_preapproved() {
        // A normal copy/move shows the Explorer-compliant confirmation (#576). It must not be
        // suppressed by default.
        let d = delegate(OverwriteChoice::Overwrite);
        assert!(!ConflictResolver::new(&d, true).is_preapproved());
    }

    /// Builds a conflict with modification times (for the `KeepNewer` judgment). The unit is
    /// seconds.
    fn timed(src: Option<u64>, dest: Option<u64>) -> ConflictInfo {
        let at = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        ConflictInfo::new(
            "a.txt",
            ConflictSide {
                size: None,
                modified: src.map(at),
                is_dir: false,
                subkind: None,
            },
            ConflictSide {
                size: None,
                modified: dest.map(at),
                is_dir: false,
                subkind: None,
            },
        )
    }

    /// Unattended mode answers according to the policy without asking the delegate **even once**
    /// (#1448).
    ///
    /// The delegate is rigged to return `Cancel` — if it were asked, the result would be `Cancel`,
    /// so both "it was not called" and "it answered according to the policy" fail at the same time.
    #[test]
    fn an_unattended_policy_answers_without_asking() {
        for (policy, expected) in [
            (UnattendedPolicy::Overwrite, ConflictResolution::Overwrite),
            (UnattendedPolicy::Skip, ConflictResolution::Skip),
            (UnattendedPolicy::KeepBoth, ConflictResolution::KeepBoth),
        ] {
            let d = delegate(OverwriteChoice::Cancel);
            let mut r = ConflictResolver::with_unattended(&d, true, policy);
            assert_eq!(r.resolve(&info("a")), expected, "{policy:?}");
            assert_eq!(r.resolve(&info("b")), expected, "{policy:?}");
            assert_eq!(d.calls.load(Ordering::Relaxed), 0, "{policy:?}: was asked");
        }
    }

    /// "Keep the newer" overwrites **only when the source is strictly newer** (#1448).
    ///
    /// Sides with missing material and equal times lean toward skipping because unattended mode
    /// cannot ask — leaning toward overwriting when unsure would silently destroy a file whose
    /// destination is newer.
    #[test]
    fn keep_newer_overwrites_only_a_strictly_newer_source() {
        let cases = [
            (
                Some(200),
                Some(100),
                ConflictResolution::Overwrite,
                "the source is newer",
            ),
            (
                Some(100),
                Some(200),
                ConflictResolution::Skip,
                "the destination is newer",
            ),
            (Some(100), Some(100), ConflictResolution::Skip, "same time"),
            (
                None,
                Some(100),
                ConflictResolution::Skip,
                "no time on the source",
            ),
            (
                Some(100),
                None,
                ConflictResolution::Skip,
                "no time on the destination",
            ),
            (None, None, ConflictResolution::Skip, "both times missing"),
        ];
        for (src, dest, expected, label) in cases {
            let d = delegate(OverwriteChoice::Cancel);
            let mut r = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer);
            assert_eq!(r.resolve(&timed(src, dest)), expected, "{label}");
            assert_eq!(d.calls.load(Ordering::Relaxed), 0, "{label}: was asked");
        }
    }

    /// Only "keep the newer" needs the comparison material (#1448).
    ///
    /// If this fell to the same `false` as the other policies, the FS side would pass
    /// [`ConflictInfo::named`], the modification times of both sides would become `None`, and **the
    /// policy would silently turn into skipping everything**. Conversely, making it `true` for all
    /// policies would pay for FS round trips even for the 3 policies whose answer is decided
    /// without looking at the name.
    #[test]
    fn only_keep_newer_needs_the_conflict_info() {
        let d = delegate(OverwriteChoice::Cancel);
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
        ] {
            assert!(
                !ConflictResolver::with_unattended(&d, true, policy).needs_conflict_info(),
                "{policy:?}"
            );
        }
        assert!(
            ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer)
                .needs_conflict_info()
        );
    }

    /// `overwrote()` (#560) is set in unattended mode too only when it actually overwrote.
    ///
    /// Setting it too often drops the operation out of the Undo targets, and failing to set it
    /// records an operation that loses the existing item as reversible.
    #[test]
    fn unattended_marks_an_overwrite_only_when_it_overwrites() {
        let d = delegate(OverwriteChoice::Cancel);

        let mut overwrite =
            ConflictResolver::with_unattended(&d, true, UnattendedPolicy::Overwrite);
        overwrite.resolve(&info("a"));
        assert!(overwrite.overwrote());

        for policy in [UnattendedPolicy::Skip, UnattendedPolicy::KeepBoth] {
            let mut r = ConflictResolver::with_unattended(&d, true, policy);
            r.resolve(&info("a"));
            assert!(!r.overwrote(), "{policy:?}");
        }

        let mut newer = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::KeepNewer);
        newer.resolve(&timed(Some(100), Some(200)));
        assert!(
            !newer.overwrote(),
            "a KeepNewer that skipped did not overwrite"
        );
        newer.resolve(&timed(Some(200), Some(100)));
        assert!(newer.overwrote());
    }

    /// Unattended mode is a different thing from pre-approval (#940). If they are mixed up, the
    /// suppression of the double confirmation in folder sync gets swapped with the unattended mode
    /// setting (sync does not read the settings).
    #[test]
    fn unattended_and_preapproved_are_separate_signals() {
        let d = delegate(OverwriteChoice::Cancel);

        let unattended = ConflictResolver::with_unattended(&d, true, UnattendedPolicy::Overwrite);
        assert_eq!(unattended.unattended(), Some(UnattendedPolicy::Overwrite));
        assert!(
            !unattended.is_preapproved(),
            "unattended mode is not a pre-approval"
        );

        let preapproved = ConflictResolver::preapproved(&d);
        assert!(preapproved.is_preapproved());
        assert_eq!(
            preapproved.unattended(),
            None,
            "a pre-approval is not unattended mode"
        );

        assert_eq!(ConflictResolver::new(&d, true).unattended(), None);
    }

    /// The entry point that resolves from the settings. When `None` is passed, the behavior must be
    /// the same as [`new`](ConflictResolver::new) (= asks).
    #[test]
    fn for_policy_falls_back_to_asking() {
        let d = delegate(OverwriteChoice::Overwrite);
        let mut ask = ConflictResolver::for_policy(&d, true, None, Default::default());
        assert_eq!(ask.resolve(&info("a")), ConflictResolution::Overwrite);
        assert_eq!(d.calls.load(Ordering::Relaxed), 1, "was not asked");
        assert_eq!(ask.unattended(), None);

        let policy = ConflictResolver::for_policy(
            &d,
            true,
            Some(UnattendedPolicy::Skip),
            Default::default(),
        );
        assert_eq!(policy.unattended(), Some(UnattendedPolicy::Skip));
    }

    /// The modification time tolerance is stamped onto the `ConflictInfo` by the resolver before
    /// being passed to the dialog (#1485).
    ///
    /// Conflicts are created by the FS implementations, and the settings do not reach them — if the
    /// form of adding it at **the one point right before asking** breaks, only the "newer" mark of
    /// the dialog ignores the settings. The value that arrived is inspected directly because a test
    /// that looks at how the "newer" mark appears **cannot distinguish a forgotten stamp from a
    /// setting of tolerance 0**.
    #[test]
    fn the_resolver_stamps_the_tolerance_onto_the_conflict_it_asks_about() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;
        use std::sync::Mutex;

        struct Recording(Mutex<Vec<ConflictInfo>>);
        impl JobUiDelegate for Recording {
            fn ask_overwrite(&self, conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
                self.0.lock().unwrap().push(conflict.clone());
                OverwriteChoice::Skip
            }
        }

        let d = Recording(Mutex::new(Vec::new()));
        let tolerance = TimestampTolerance::from_secs(3600);
        let mut r = ConflictResolver::for_policy(&d, true, None, tolerance);
        // The conflict itself is created with the default tolerance (the FS implementations do not
        // know the settings).
        let raw = timed(Some(200), Some(100));
        assert_eq!(raw.timestamp_tolerance, TimestampTolerance::default());
        assert_eq!(r.resolve(&raw), ConflictResolution::Skip);

        let seen = d.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "was not asked");
        assert_eq!(seen[0].timestamp_tolerance, tolerance, "was not stamped");
        // Only the tolerance was stamped; the comparison material passes through.
        assert_eq!(seen[0].source, raw.source);
        assert_eq!(seen[0].dest, raw.dest);
        assert_eq!(seen[0].name, raw.name);
    }

    /// "Keep the newer" does **not** look at the tolerance (#1485).
    ///
    /// Between locals it is entrusted to `FOFX_KEEPNEWERFILE` and Windows does the time comparison,
    /// so loosening only here would make the same setting and the same operation different things
    /// depending on the kind of destination. This pins that even when a loose tolerance is passed,
    /// a 1-second difference leans toward overwriting.
    #[test]
    fn keep_newer_ignores_the_timestamp_tolerance() {
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::for_policy(
            &d,
            true,
            Some(UnattendedPolicy::KeepNewer),
            TimestampTolerance::from_secs(3600),
        );
        assert_eq!(
            r.resolve(&timed(Some(101), Some(100))),
            ConflictResolution::Overwrite,
            "overwrites when merely 1 second newer (does not follow the tolerance)"
        );
        assert_eq!(
            r.resolve(&timed(Some(100), Some(101))),
            ConflictResolution::Skip
        );
        assert_eq!(d.calls.load(Ordering::Relaxed), 0, "was asked");
    }

    /// Spellings and policies round-trip one to one. If the saving side and the reading side were
    /// written separately, the moment one value is added a setting that "can be saved but cannot be
    /// read" would be born.
    #[test]
    fn the_policy_spelling_round_trips() {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert_eq!(
                UnattendedPolicy::from_config_str(Some(policy.as_config_str())),
                Some(policy),
                "{policy:?}"
            );
        }
    }

    /// **Unset, `"off"` and unknown spellings all fall to "ask"** (#1448).
    ///
    /// The settings file can be written by hand, so a typo must not lean toward "overwrites without
    /// the user knowing". A difference in case is also treated as an unknown spelling (the same
    /// convention as `copy_acl`, #1583).
    #[test]
    fn an_unreadable_spelling_falls_back_to_asking() {
        for value in [
            None,
            Some(UnattendedPolicy::OFF),
            Some("bogus"),
            Some("Overwrite"),
            Some("keep both"),
            Some(""),
        ] {
            assert_eq!(
                UnattendedPolicy::from_config_str(value),
                None,
                "{value:?} is read as a policy"
            );
        }
    }

    /// The order ([`UnattendedPolicy::CHOICES`]) **starts with "ask" and contains every policy
    /// without exception** (#2017).
    ///
    /// The first is pinned because both the settings panel and the destination dialog follow the
    /// convention "an out-of-range value falls to the first", and if the first changed to
    /// overwriting, the copies of a user who has not touched anything would silently destroy
    /// existing items. Exhaustiveness is bound with a `match` — if a variant is added and forgotten
    /// in the order, that policy becomes a hole: it cannot be chosen in either the settings or the
    /// dialog, yet `from_config_str` can read it.
    #[test]
    fn the_choice_list_starts_with_ask_and_covers_every_policy() {
        assert_eq!(UnattendedPolicy::CHOICES[0], None, "the first is \"ask\"");
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            // If a variant is added, this fails to compile as non-exhaustive.
            match policy {
                UnattendedPolicy::Overwrite
                | UnattendedPolicy::Skip
                | UnattendedPolicy::KeepBoth
                | UnattendedPolicy::KeepNewer => {}
            }
            assert!(
                UnattendedPolicy::CHOICES.contains(&Some(policy)),
                "{policy:?} is not in the order"
            );
        }
        let distinct: std::collections::HashSet<_> = UnattendedPolicy::CHOICES
            .iter()
            .map(|c| c.map(UnattendedPolicy::as_config_str))
            .collect();
        assert_eq!(
            distinct.len(),
            UnattendedPolicy::CHOICES.len(),
            "the order has a duplicate"
        );
    }

    #[test]
    fn noop_delegate_always_overwrites() {
        let d = NoopJobUiDelegate;
        assert_eq!(
            d.ask_overwrite(&info("a"), true),
            OverwriteChoice::Overwrite
        );
    }
}
