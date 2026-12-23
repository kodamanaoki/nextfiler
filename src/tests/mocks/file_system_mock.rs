use crate::domain::archive_format::{ArchiveFormat, CompressOptions, CompressionLevel};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, CompressibleFileSystem, DeleteOutcome, FileIdentity, FileItem, FileSystem,
    FileType, ListingSink, NameEquivalence, ProgressInfo, RestoreOutcome, ShellActionFileSystem,
    TimestampSupport, TransferDest, TrashRestoreOutcome, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::watcher::{DirectoryWatch, FsEvent, WatchableFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// The content of [`MockFileSystem::rename_batch_script`]: `(indices that could be renamed,
/// error text)`.
pub type RenameBatchScript = (Vec<usize>, String);

/// How to build the error injected into [`MockFileSystem::attribute_errors`] (`AppError` is not
/// `Clone`).
pub type MakeError = fn() -> AppError;

/// One step of [`MockFileSystem::script_get_item`] (#2362).
#[derive(Debug, Clone)]
pub enum GetItemStep {
    /// It exists. Returns an item whose creation time is this value.
    Created(std::time::SystemTime),
    /// It definitely does not exist (`PathNotFound`).
    NotFound,
    /// The query itself fails (indeterminate).
    Fail(String),
}

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
    pub calls: Arc<Mutex<Vec<CallLog>>>,
    pub should_fail: Arc<Mutex<bool>>,
    /// Whether it declares support for permanent deletion (#862). Defaults to `true` (the
    /// equivalent of the local FS). A test that wants to reproduce the behavior of a cloud
    /// equivalent (sending to the Recycle Bin) uses `set_permanent_delete_support(false)`.
    pub permanent_delete_supported: Arc<Mutex<bool>>,
    /// Whether it declares that `create_file` is an exclusive new creation (#1391). Defaults to
    /// `true` (the equivalent of the local FS). A test that wants to reproduce the SFTP / cloud
    /// equivalent (a creation that overwrites an existing one) uses
    /// `set_exclusive_create_support(false)`.
    pub exclusive_create_supported: Arc<Mutex<bool>>,
    /// Whether it declares itself a target of the Virtual Trash (#1434). Defaults to `false`
    /// (the same as the default implementation).
    pub virtual_trash_supported: Arc<Mutex<bool>>,
    /// The declaration of `supports_trash_restore` (#2712). Defaults to `false` (the same as the
    /// default implementation). When `true`, `restore_trashed` records
    /// [`CallLog::RestoreTrashed`] and succeeds.
    pub trash_restore_supported: Arc<Mutex<bool>>,
    /// The paths for which `restore_trashed` answers "not in the Recycle Bin either"
    /// (`PathNotFound`) (#2712). Defaults to empty = all of them are restored.
    pub trash_restore_gone: Arc<Mutex<Vec<PathBuf>>>,
    /// The record of the `TrashedItem` lists that `restore_trashed` received (one element per
    /// call. #2713).
    pub restored_items: Arc<Mutex<Vec<Vec<TrashedItem>>>>,
    /// The basis of `item_location` (#2714). With `Some(base)`, it returns
    /// `base.sibling_from_fs_path(path)`. Defaults to `None` (the same as the default
    /// implementation).
    pub item_location_base: Arc<Mutex<Option<crate::domain::virtual_path::VirtualPath>>>,
    /// The paths declared as unable to be sent to the Recycle Bin (#1706). Defaults to empty =
    /// all of them can be sent.
    ///
    /// **Do not let the mock decide from the shape of a name.** The decision itself lives in the
    /// check of the real FS (`LocalFileSystem::can_move_to_trash`); if the mock held the same
    /// rule, the UI's check would go green thanks to the mock's cleverness. Here the test only
    /// declares the fact "this item cannot be sent".
    pub untrashable_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// Names for which `check_fits` answers `FileTooLargeForFileSystem` (#3375).
    pub too_large_names: Arc<Mutex<Vec<String>>>,
    /// The paths for which `try_exists` returns `Err(AppError::Io(os error 59))` (#2140).
    /// Imitates the state where the local FS answers "unknown" on a momentary NAS drop. `exists`
    /// has no registration, so it is `false` = the same answer as the production `exists`, which
    /// folds an `Err`.
    pub unknown_presence: Arc<Mutex<Vec<PathBuf>>>,
    /// How long each `try_exists` takes (#3484). Zero unless set.
    pub presence_delay: std::time::Duration,
    /// Whether `delete_items` captures and returns the paths inside the Recycle Bin (#563 /
    /// #1757). Defaults to `false` = capture is unsupported (the cloud equivalent) and it
    /// returns an empty Vec. With `true`, it makes and returns a `$Recycle.Bin`-style path per
    /// item, imitating the local FS's "reversible deletion".
    ///
    /// The spelling of the captured path means nothing (the caller only round-trips it). What is
    /// made here is only **the count and the correspondence**; the capture rules of the real FS
    /// are checked on the local FS side.
    pub trash_capture: Arc<Mutex<bool>>,
    pub errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The `owner` that `rename` / `rename_batch` received (one element per call, #2346). The
    /// default implementation of `rename_batch` calls `rename` per item, so those are included
    /// too.
    pub rename_owners: Arc<Mutex<Vec<Option<isize>>>>,
    /// The `owner` that `create_file` received (one element per call, #2344).
    pub create_file_owners: Arc<Mutex<Vec<Option<isize>>>>,
    /// When set, `rename_batch` returns this result instead of the default implementation
    /// (#2346). `(indices that could be renamed, error text)`. Imitates the local FS's "does not
    /// stop on a failure and renames only some".
    pub rename_batch_script: Arc<Mutex<Option<RenameBatchScript>>>,
    /// The `intent` that `rename_batch` received (one element per call, #2366).
    pub rename_batch_intents: Arc<Mutex<Vec<crate::domain::file_system::RenameIntent>>>,
    /// The `(path, mask)` that `set_attributes_masked` received (one element per call, #1464).
    /// The value side is still pushed into [`CallLog::SetAttributes`] as before — so that
    /// existing tests that assert "was not called" do not pass vacuously because the place
    /// where it is recorded changed.
    pub attribute_masks: Arc<Mutex<Vec<(PathBuf, u32)>>>,
    /// Makes `set_attributes_masked` fail per item (#2668). After the call is recorded, the
    /// function's result is returned as `Err`. Independent of the whole-FS failure of
    /// `should_fail`.
    pub attribute_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// Makes `update_timestamps` fail per item (#2672). The same shape as `attribute_errors`:
    /// it returns `Err` after the call is recorded. Because it can hold a type, a kind of `Io`
    /// and the like can be injected.
    pub timestamp_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// Makes `execute` (open with the default action) fail per item (#2904). The same shape as
    /// `attribute_errors`: it returns `Err` after the call is recorded. Because it can hold a
    /// type, the cancellation of a security warning (`OperationCancelled`) and a genuine launch
    /// failure (`Io`) can be told apart.
    pub execute_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// Makes `edit` (the `edit` verb) fail per item (#3077). The same shape as `execute_errors`:
    /// typed, so a cancel at the security warning (`OperationCancelled`) and a real launch failure
    /// can be told apart. Looked at before `errors` (which always becomes `Unknown`).
    pub edit_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// Makes `create_dir` fail for one created path, with a specific type (#2975).
    pub create_dir_errors: Arc<Mutex<HashMap<PathBuf, MakeError>>>,
    /// The paths for which `get_item(path)` fails (#1984).
    ///
    /// It is a **separate slot** from [`errors`](Self::errors) because making that one apply to
    /// `get_item` too would change the meaning of the existing 22 `set_error` calls (most are
    /// meant to fail the write side, and are written on the premise that the source's
    /// `get_item` succeeds).
    pub get_item_errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The paths for which only `delete_items_permanently(path)` fails (#2362).
    ///
    /// [`errors`](Self::errors) also applies to renaming the same path, so it cannot express
    /// "it can be renamed but cannot be permanently deleted" (a link made under an ACL that
    /// allows creation but not deletion).
    pub permanent_delete_errors: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The results returned one at a time from the front each time `get_item(path)` is called
    /// (#2362). When exhausted, it goes back to the normal behavior. It plays out the item at
    /// the same path being swapped, disappearing or becoming unqueryable midway.
    pub get_item_script: Arc<Mutex<HashMap<PathBuf, std::collections::VecDeque<GetItemStep>>>>,
    /// Whether `list_directory` **was passed a cancel token** (one element per call, #1984).
    ///
    /// It records only whether it was passed and the mock does not look at it. "Does it carry
    /// the token as far as the FS" is the caller's responsibility, and **how it takes effect
    /// after arriving is each FS's contract** (`local_filesystem::query` looks at it inside the
    /// listing loop).
    pub list_cancel_supplied: Arc<Mutex<Vec<bool>>>,
    /// Whether `open_read_bounded` was passed a cancel token (one element per call, #2108).
    ///
    /// It records only whether it was passed and the mock does not look at it.
    pub open_read_bounded_cancel_supplied: Arc<Mutex<Vec<bool>>>,
    /// Pre-populated byte data served by `open_read()`.
    pub read_data: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    /// The paths for which `open_read_bounded()` returns [`AppError::ArchiveEntryTooLarge`]
    /// (#1094).
    ///
    /// A format that cannot be read sequentially (RAR) cannot extract only the head of an entry
    /// over the limit, and the contract is to say "only the head cannot be read" with this type.
    /// It is **not "cannot be read"**, so whether the caller falls back to reading the whole
    /// entry cannot be verified unless this is set up.
    pub bounded_too_large: Arc<Mutex<Vec<PathBuf>>>,
    /// The paths for which `open_read()` returns [`AppError::Unsupported`] (#1878).
    ///
    /// Imitates items that have no body bytes — Box's `web_link` (#1864) and Google Drive's
    /// native formats (#1868). `open_read` also fails merely by not setting up `read_data`, but
    /// that cannot be told apart from "the test forgot to set it up". It is a separate slot to
    /// show in its spelling that **the failure is intended**.
    pub open_read_unsupported: Arc<Mutex<Vec<PathBuf>>>,
    /// The paths whose reader gives the data and then fails, like a dropped connection (#3449).
    pub broken_reads: Arc<Mutex<Vec<PathBuf>>>,
    /// Byte data written via `open_write()` / `MockWriter::flush()`.
    pub write_data: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    /// When true, `open_write()` returns a `PermissionDenied` error.
    pub open_write_fail: Arc<Mutex<bool>>,
    /// When true, `begin_write_batch()` fails (#1477).
    pub begin_batch_fail: Arc<Mutex<bool>>,
    /// The number of calls to `begin_write_batch()` / `commit_write_batch()` (#1477). It is a
    /// separate slot because pushing them into `calls` would break existing tests that compare
    /// the call list strictly.
    pub begin_batch_calls: Arc<Mutex<usize>>,
    pub commit_batch_calls: Arc<Mutex<usize>>,
    /// When true, `commit_write_batch()` fails (#1477).
    pub commit_batch_fail: Arc<Mutex<bool>>,
    /// Custom directory listings returned by `list_directory()`.
    /// When set for a path, the exists() check is bypassed.
    pub directory_listings: Arc<Mutex<HashMap<PathBuf, Vec<FileItem>>>>,
    /// Paths that `get_item()` should report as `FileType::Dir`.
    pub dir_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// The paths for which `get_item()` returns `FileType::Symlink` (#2879). Reproduces an FS
    /// that does not follow links (FTP's `stat` is looked up from the parent's LIST).
    pub symlink_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// An override of the **display name** that `get_item()` returns (#1855).
    ///
    /// The default is `path.file_name()`, but that cannot imitate an FS that has **names that
    /// cannot be written in the spelling of a path** — Google Drive allows `/` and `\` in an
    /// item name, while Windows' `Path` splits on both as separators. A route whose source is an
    /// FS where names and paths are not one-to-one (flat-id systems) can only be reproduced by
    /// setting this up.
    pub item_names: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The identifier of the real entity that `file_identity()` returns (#1466). A path that is
    /// not set up gives `None` (the equivalent of an FS that cannot obtain an identifier, such
    /// as the cloud). Setting the same value on another path imitates an "alias".
    pub file_identities: Arc<Mutex<HashMap<PathBuf, FileIdentity>>>,
    /// When true, `as_shell_actionable()` returns `Some(self)` (regarded as having the
    /// Recycle Bin capability of the local FS). For the reversibility tests of the Undo
    /// foundation (#560).
    pub shell_actionable: bool,
    /// When true, the permanent deletion of the Recycle Bin (`empty_recycle_bin` /
    /// `delete_recycle_bin_items`) **returns `Ok` without deleting a single real entity**
    /// (#1765). On a real machine this is what happens when the shell's confirm dialog is
    /// closed with [No], and the return value cannot be told apart from a success.
    pub shell_delete_cancelled: bool,
    /// When not 0, `delete_recycle_bin_items` returns "**what was passed was deleted but n items
    /// were not found in the Recycle Bin**" (#1765). The results (what was deleted) and an `Err`
    /// come back at the same time, and an implementation that can carry only one of them drops
    /// the deleted part from the history (the same failure as #1764).
    ///
    /// It does not model which items were not found (the implementation decides that by
    /// matching).
    pub shell_delete_missing: usize,
    /// When true, the permanent deletion of Recycle Bin items reports a change but confirms
    /// **only the first** item as gone (`deleted_any` with a shorter `deleted`, no `Err`) (#3030).
    /// On a real machine this is a selection where an item was skipped in the shell's own
    /// dialog, or whose existence check failed.
    pub shell_delete_unconfirmed: bool,
    /// When true, restoring from the Recycle Bin (`restore_items` / `restore_all_items`)
    /// **returns `Ok` without restoring a single real entity** (#1784). On a real machine this
    /// is what happens when "Restore All" is run on an empty Recycle Bin, and when the
    /// conflict dialog is closed with [Cancel]; the return value cannot be told apart from a
    /// success.
    pub shell_restore_nothing: bool,
    /// When true, a restore brings something back but reports that not every item is confirmed
    /// back (`unconfirmed`, no `Err`) (#3030) — an item passed over in the shell's conflict
    /// dialog.
    pub shell_restore_unconfirmed: bool,
    /// Called inside the three shell-run Recycle Bin operations (`delete_recycle_bin_items` /
    /// `restore_items` / `empty_recycle_bin`) and inside `execute` / `edit` (the security warning
    /// of a file with the Mark of the Web, #3073) and `show_properties` (posted messages are
    /// dispatched during the call, #3170), standing in for what the shell's nested message loop
    /// may do while its dialog is up — such as the main window being closed (#3047).
    pub shell_dialog_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// When true, `empty_recycle_bin` finds the Recycle Bin already empty (nothing deleted, and
    /// `nothing_to_delete` set, #3047).
    pub shell_bin_already_empty: bool,
    /// When true, `as_web_openable()` returns `Some(self)` (the cloud equivalent, #857).
    /// `document_url()` / `browser_url()` return `PathNotFound` if the corresponding map has no
    /// registration.
    ///
    /// Note: if a URL is registered and the execute route is taken, the presentation side
    /// actually calls `ShellExecuteW`. So that CI does not launch an external app, verify the
    /// branches while leaving it **unregistered (= failing)**.
    pub web_openable: bool,
    /// Whether `as_exportable()` is `Some` (#1874).
    pub exportable: bool,
    /// The choice of export formats (#1885). Defaults to Drive's own download default (= the
    /// fixed value of #1874).
    pub export_formats: crate::domain::google_export::GoogleExportFormats,
    /// The URL that `document_url()` returns. Path -> URL (#858).
    pub document_urls: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The URL that `browser_url()` returns. Path -> URL (#858).
    pub browser_urls: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// A simulation of a flat-ID cloud (Box/GD) (#774): `dir` -> the set of names that exist
    /// directly under it. `resolve_existing` checks names against this set and, on a match,
    /// returns a path equivalent to a real id. A synthetic path never becomes a valid id, so for
    /// flat-ID systems `exists` stays false (unless registered separately).
    pub flat_id_children: Arc<Mutex<HashMap<PathBuf, Vec<String>>>>,
    /// The return value of `requires_create_before_write()`. `true` in the flat-ID simulation.
    pub requires_create: bool,
    /// The list of drives that `list_drives()` returns. Defaults to a one-drive configuration
    /// (`"C:\"`) **with a trailing `\`**, the same as the production local FS. A list with
    /// several drives or after a hot plug is swapped in with `with_drives`.
    pub drives: Arc<Mutex<Vec<String>>>,
    /// Roots (`"D:\"` form) for which `is_drive_ready` answers `false` (#3046). Empty = all ready.
    pub unready_drives: Vec<String>,
    /// The display name that `get_display_name` returns (path -> name). A path with no
    /// registration gets the same answer as the trait default (`file_name()`).
    /// Used by tests that check the wiring of the route that looks up the shell's display name
    /// (`shell:Desktop` -> `デスクトップ`) (#2415).
    pub display_names: HashMap<PathBuf, String>,
    /// The return value of `timestamp_change_support()`. Defaults to `None` (unsupported).
    ///
    /// "Only the modified time is supported" (the Google Drive equivalent) has no
    /// `read_timestamps`, so the only source of both the dialog's initial values and the Undo's
    /// old values is the `last_modified` of `get_item`. It can be swapped in to pin the branch
    /// of that route (#1527).
    pub timestamp_support: TimestampSupport,
    /// The `last_modified` that `get_item()` returns. Defaults to `None` (= the equivalent of an
    /// FS that has no modified time).
    pub item_last_modified: Option<std::time::SystemTime>,
    /// The modification time of one item, over [`item_last_modified`](Self::item_last_modified).
    pub item_modified: Arc<Mutex<HashMap<PathBuf, std::time::SystemTime>>>,
    /// The return value of `supports_attribute_change()`. Defaults to `false` (unsupported).
    pub attribute_change: bool,
    /// The return value of `supports_zone_identifier_removal()`. Defaults to `false`
    /// (unsupported, #1373).
    pub zone_identifier_removal: bool,
    /// The return value of `fetched_copy_zone()`. `None` (unset) gives the trait default
    /// (Internet, #2896).
    pub fetched_copy_zone: Option<Option<crate::domain::zone_identifier::ZoneId>>,
    /// Whether `as_watchable()` returns `Some(self)` (the local FS equivalent, #1375). Defaults
    /// to `false`.
    ///
    /// The default is false because in production too only the local FS has directory watching,
    /// and so as not to change the behavior of tests unrelated to watching. A test that wants to
    /// observe the attachment of a watch itself opens it with [`watchable`](Self::watchable).
    pub watchable: bool,
    /// The `(path, debounce window)` that `watch()` received (#1375).
    ///
    /// **Whether a watch was set up cannot be told from the caller's state alone** (the slot
    /// stays `None` when none was set up either), so the presence, the count and the debounce
    /// window passed of the attachment are observed here.
    pub watch_log: Arc<Mutex<Vec<(PathBuf, std::time::Duration)>>>,
    /// The `(path, debounce window)` that `watch_subtree()` received (#2250 M1). Recording it
    /// separately from `watch_log` lets a test observe "was a recursive watch requested"
    /// distinctly from a non-recursive one.
    pub watch_subtree_log: Arc<Mutex<Vec<(PathBuf, std::time::Duration)>>>,
    /// The `attributes` that `get_item()` returns. Defaults to 0.
    ///
    /// An attribute change at the tree entrance (#1620) has no `FileItem`, so this is the only
    /// source of the old attributes for the Undo. It can be swapped in to pin that route.
    pub item_attributes: u32,
    /// Whether the `ConflictResolver` that `copy_items` received was already pre-approved
    /// (#940).
    ///
    /// The production local FS uses this declaration to decide whether to show the OS overwrite
    /// confirm UI. Unless it is recorded here, a test cannot pin "does the sync transfer as
    /// approved", and it would be noticed only on a real machine (an OS dialog appears for an
    /// overwrite that should have been approved, and the sync stops).
    pub copy_preapproved: Arc<Mutex<Vec<bool>>>,
    /// The answer of `native_move_rewrites_data` (#2621). Defaults to `false` (the equivalent of
    /// re-pointing within the same volume). Setting it true lets a test measure the behavior of
    /// a local move across volumes (with verification: copy -> check -> delete).
    pub native_move_rewrites: Arc<Mutex<bool>>,
    /// Whether `copy_items_partial(.., collect_verify_pairs = true)` returns the top-level pairs
    /// that arrived into `verify_pairs` (#2621). Defaults to `false` (an FS that does not note
    /// them = `None`). Imitates the capture of the local FS's shell transfer.
    pub reports_verify_pairs: Arc<Mutex<bool>>,
    /// The rows not carried that `copy_items_partial` returns (#2621). Imitates the per-item
    /// outcomes of a shell transfer (skipping the children of a folder, etc.). Defaults to
    /// empty.
    pub copy_unfinished: Arc<Mutex<Vec<crate::domain::file_system::UnfinishedItem>>>,
    /// Replaces the landings that `copy_items_partial` returns (#2621). If `Some`, it returns
    /// these — imitating the shape where the unattended mode descends into a conflicting folder
    /// and returns only the landings of the children, not the top.
    pub copy_dests_override: Arc<Mutex<Option<Vec<TransferDest>>>>,
    /// The list of **unattended-mode policies** (`ConflictResolver::unattended()`) of the
    /// resolvers that `copy_items` / `move_items` received (#2017). One is pushed per call.
    ///
    /// Whether it comes from the settings value or from the dialog choice, the form that
    /// reaches the job is this single one, so "which one won" is measured here. Like
    /// `copy_preapproved`, it is not added to [`CallLog`] (so that the existing matching does
    /// not have to assert the policy too).
    pub transfer_unattended: Arc<Mutex<Vec<Option<crate::domain::job_ui::UnattendedPolicy>>>>,
    /// The list of **names to go by at the destination** that `copy_items` / `move_items`
    /// received (#1479). One list is pushed per call (an empty list if called with `None`).
    ///
    /// It is a separate slot instead of being added to [`CallLog`] so that existing tests that
    /// match `CallLog::CopyItems` do not end up asserting that **no rename was passed** —
    /// rewriting the expectations of a route unrelated to the flatten copy (#1479) would hide
    /// the mutation on that side.
    pub transfer_dest_names: Arc<Mutex<Vec<Vec<Option<String>>>>>,
    /// Whether `copy_items` / `move_items` capture and return the actual destinations
    /// ([`TransferDest`]) (#1645).
    ///
    /// Defaults to `false` (the cloud equivalent = capture unsupported, an empty `Vec`). With
    /// `true` it becomes the local FS equivalent and returns as many `TransferDest`s as src.
    /// **The reversibility decision of the Undo (`clean`) is decided by the counts matching**,
    /// so that decision cannot be verified while nothing is captured.
    pub capture_transfer_dests: bool,
    /// The paths for which `remove_empty_dir` refuses with an `Err` (#2029).
    ///
    /// On a real FS the reason for failing is "not empty", but the mock does not update
    /// `directory_listings` on a transfer, so deciding from that would fail everything. Here the
    /// test declares only the fact "this folder is not empty".
    pub nonempty_dirs: Arc<Mutex<Vec<PathBuf>>>,
    /// Whether `duplicate_item` raises the flag of the `cancellation_token` it received (#2066).
    ///
    /// A lever for measuring whether the flag it received is the real one. With `true`, the
    /// `duplicate_item` call itself succeeds, and a test can verify that the flag it was passed
    /// is raised and the job stops before the next item.
    pub raise_cancel_on_duplicate: Arc<Mutex<bool>>,
    /// Whether `duplicate_item` returns `OperationCancelled` **leaving a partial product**
    /// (#2066. Attribution moved to the FS's return value in the PR#2067 review P1).
    ///
    /// When set, it returns `(Some(a path containing a real id that cannot be synthesized),
    /// Err(OperationCancelled))` — a lever for measuring the shape where the return value
    /// carries as is "the container the FS actually made", which a synthetic path
    /// (`join_child`) cannot express. It binds the job layer to use the return value as is
    /// rather than comparing `exists` before and after.
    pub cancel_inside_duplicate_leaving_partial: Arc<Mutex<bool>>,
    /// The return value of `supports_link_creation()` (#1342). Defaults to `true`.
    pub link_creation_supported: Arc<Mutex<bool>>,
    /// The value that `name_equivalence()` returns (defaults to `IgnoreCase`, #1459
    /// self-review).
    ///
    /// Used to make only one pane declare [`NameEquivalence::Exact`] when checking a comparison
    /// that follows the stricter of the two sides, such as copying marks to the opposite pane
    /// (`mark_copy_controller`). A folder without an entry in `name_equivalence_in` falls back to it.
    pub name_equivalence: Arc<Mutex<NameEquivalence>>,
    /// The per-folder rules that `name_equivalence_in()` returns (#3386): the folders whose rule is
    /// known. A folder with no entry is one whose attribute cannot be read: an ASCII case pair in
    /// the listing makes it `Exact`, otherwise it gets `name_equivalence()`.
    pub name_equivalence_in: Arc<Mutex<HashMap<PathBuf, NameEquivalence>>>,
    /// The return value of `filesystem_location()` (`from` -> `to`, #2299). Defaults to empty =
    /// all `None` (imitating a Shell location that does not resolve to a real folder). Only
    /// paths registered with `with_filesystem_location` return `Some`.
    pub filesystem_locations: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    /// The canonical parsing name that [`FileSystem::namespace_parsing_name`] returns (#2416).
    /// Defaults to empty (imitating a location with no alias). Only paths registered with
    /// `with_namespace_parsing_name` give `Some`.
    pub namespace_parsing_names: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallLog {
    ListDirectory(PathBuf),
    /// One existence check. Both `exists` and `try_exists` push it (#2138) — so that a test that
    /// pins "existence was not checked" does not depend on which entry point the code under
    /// test goes through.
    Exists(PathBuf),
    SetAttributes(PathBuf, u32),
    /// `WritableFileSystem::remove_zone_identifier` (#1373).
    RemoveZoneIdentifier(PathBuf),
    /// `(parent, name)` (#1855). Recorded as the same pair as `CreateFile` — if kept as one
    /// joined path, which spelling it was would vanish from the log when the name contains a
    /// separator.
    CreateDir(PathBuf, String),
    CreateFile(PathBuf, String),
    Rename(PathBuf, String),
    /// `WritableFileSystem::rename_without_elevation` (#2347). It is recorded apart from
    /// [`Rename`](Self::Rename) so that a test can say that a rename that may show the elevation
    /// UI was not used.
    RenameWithoutElevation(PathBuf, String),
    DeleteItems(Vec<PathBuf>),
    /// Permanent deletion that does not go through the Recycle Bin (#862).
    DeleteItemsPermanently(Vec<PathBuf>),
    /// `WritableFileSystem::delete_permanently_without_elevation` (#2368).
    /// It is recorded apart from [`DeleteItemsPermanently`](Self::DeleteItemsPermanently) so that
    /// a test can say that a permanent deletion that may show the elevation UI was not used.
    DeletePermanentlyWithoutElevation(Vec<PathBuf>),
    /// `WritableFileSystem::remove_empty_dir` (#2029). A test checks that the order of calls is
    /// deepest first.
    RemoveEmptyDir(PathBuf),
    CopyItems(Vec<PathBuf>, PathBuf),
    MoveItems(Vec<PathBuf>, PathBuf),
    /// `WritableFileSystem::duplicate_item`. `(duplicate source, destination directory, name to
    /// create)`. The destination is recorded too (#2261) to see that the destination, which
    /// differs per item, actually reached the FS.
    DuplicateItem(PathBuf, PathBuf, String),
    /// `WritableFileSystem::create_link` (#1342). `(destination directory, name, link target,
    /// kind)`. **The kind is recorded too** so that a test can match that the way `LinkMode` is
    /// lowered to `LinkKind` reached the FS through the job.
    CreateLink(PathBuf, String, PathBuf, crate::domain::link::LinkKind),
    UpdateTimestamps(PathBuf),
    /// A compress request (source paths, destination, format, password, compression level).
    /// **The format, key and level are recorded too** so that a test can match that the choices
    /// made in the UI reached the FS through the job (#866 / #1650 / #1454). An argument that is
    /// not recorded would slip through even if mixed up.
    CompressItems(
        Vec<PathBuf>,
        PathBuf,
        ArchiveFormat,
        Option<String>,
        CompressionLevel,
    ),
    /// An extract request (archive, extract destination, the choices made in the UI). **The
    /// choices are recorded too** for the same reason as [`CallLog::CompressItems`] — an
    /// argument that is not recorded slips through even if mixed up, so a test could no longer
    /// tell "did the dialog's check reach the FS" (#1364).
    ExtractItems(
        PathBuf,
        PathBuf,
        crate::domain::archive_format::ExtractOptions,
    ),
    OpenRead(PathBuf),
    /// `FileSystem::open_read_bounded` (bounded read, #1091). Recorded apart from `OpenRead` so
    /// that the limit can be verified (whether the caller passes the limit to the FS cannot be
    /// told from the number of bytes read alone).
    OpenReadBounded(PathBuf, u64),
    /// `(destination, size hint)`. **The hint is recorded too** because if it is wrong, the
    /// destination cloud builds `Content-Range` with a wrong total (#1874. For an item that is
    /// converted and written out, the listing's `size` is not the amount of body bytes). The
    /// destination path alone cannot tell the mix-up.
    OpenWrite(PathBuf, Option<u64>),
    /// `ShellActionFileSystem::execute` (to verify the branch of the execute route, #857).
    Execute(PathBuf),
    /// `ShellActionFileSystem::edit` (to verify the branch of `E`, #1886). **Recorded
    /// separately** from [`CallLog::Execute`] — both `E` and `X` hand over to the shell, but this
    /// Issue was about the routes that decide the target FS having split, so folding them into
    /// the same record would let a mix-up slip through.
    Edit(PathBuf),
    /// `ShellActionFileSystem::show_properties` (to verify the entrance guard, #1113). The
    /// caller discards the return value (`let _ =`), so unless it is recorded a test cannot tell
    /// "was the shell's property sheet opened".
    ShowProperties(PathBuf),
    /// `ShellActionFileSystem::restore_items` (restoring from the Recycle Bin, #1326).
    RestoreItems(Vec<PathBuf>),
    /// `ShellActionFileSystem::restore_all_items` (restoring everything in the Recycle Bin,
    /// #1326). It is a call that takes no path, so unless it is recorded a test cannot tell
    /// "was it called".
    RestoreAllItems,
    /// `ShellActionFileSystem::empty_recycle_bin` (emptying the Recycle Bin, #1326).
    EmptyRecycleBin,
    /// `ShellActionFileSystem::delete_recycle_bin_items` (permanent deletion of items in the
    /// Recycle Bin, #1600). It is a different thing from [`CallLog::DeleteItemsPermanently`] —
    /// that one deletes through `WritableFileSystem` without going through the Recycle Bin and
    /// does not hold inside the Recycle Bin (`ShellFileSystem` has no `as_writable()`). They
    /// are separate records so that which one was called is not mixed up.
    RecycleBinDelete(Vec<PathBuf>),
    /// `WritableFileSystem::restore_trashed` (restoring the server-side Recycle Bin, #2712).
    /// `(paths, names)`.
    RestoreTrashed(Vec<PathBuf>, Option<Vec<String>>),
    /// `WebOpenableFileSystem::document_url` (to verify the branch of the execute route, #858).
    DocumentUrl(PathBuf),
    /// `WebOpenableFileSystem::browser_url` (to verify the branch of the execute route, #858).
    BrowserUrl(PathBuf),
}

/// Like the real FS, notifies progress once per processed item.
///
/// Unless progress is sent, a test cannot check "how the calls pile up", such as whether the
/// progress is recomposed into a serial number across the whole job (#940). Counts only; bytes
/// are not handled.
fn report_item_progress(
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    paths: &[PathBuf],
) {
    let Some(progress) = progress else {
        return;
    };
    for (index, path) in paths.iter().enumerate() {
        progress(ProgressInfo {
            total_items: paths.len(),
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

/// In-memory writer that accumulates bytes and commits them to `MockFileSystem::write_data`
/// on `flush()`.
struct MockWriter {
    buf: Vec<u8>,
    storage: Arc<Mutex<HashMap<PathBuf, Vec<u8>>>>,
    path: PathBuf,
}

impl std::io::Write for MockWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.storage
            .lock()
            .unwrap()
            .insert(self.path.clone(), self.buf.clone());
        Ok(())
    }
}

impl MockFileSystem {
    /// The history of the `intent` that `rename_batch` received (in call order. #2366).
    pub fn rename_batch_intents(&self) -> Vec<crate::domain::file_system::RenameIntent> {
        self.rename_batch_intents.lock().unwrap().clone()
    }

    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(PathBuf::from).collect(),
            calls: Arc::new(Mutex::new(Vec::new())),
            should_fail: Arc::new(Mutex::new(false)),
            permanent_delete_supported: Arc::new(Mutex::new(true)),
            virtual_trash_supported: Arc::new(Mutex::new(false)),
            trash_restore_supported: Arc::new(Mutex::new(false)),
            trash_restore_gone: Arc::new(Mutex::new(Vec::new())),
            restored_items: Arc::new(Mutex::new(Vec::new())),
            item_location_base: Arc::new(Mutex::new(None)),
            exclusive_create_supported: Arc::new(Mutex::new(true)),
            untrashable_paths: Arc::new(Mutex::new(Vec::new())),
            too_large_names: Arc::new(Mutex::new(Vec::new())),
            unknown_presence: Arc::new(Mutex::new(Vec::new())),
            presence_delay: Default::default(),
            trash_capture: Arc::new(Mutex::new(false)),
            errors: Arc::new(Mutex::new(HashMap::new())),
            rename_owners: Arc::new(Mutex::new(Vec::new())),
            create_file_owners: Arc::new(Mutex::new(Vec::new())),
            rename_batch_script: Arc::new(Mutex::new(None)),
            rename_batch_intents: Arc::new(Mutex::new(Vec::new())),
            attribute_masks: Arc::new(Mutex::new(Vec::new())),
            attribute_errors: Arc::new(Mutex::new(HashMap::new())),
            timestamp_errors: Arc::new(Mutex::new(HashMap::new())),
            execute_errors: Arc::new(Mutex::new(HashMap::new())),
            edit_errors: Arc::new(Mutex::new(HashMap::new())),
            create_dir_errors: Arc::new(Mutex::new(HashMap::new())),
            get_item_errors: Arc::new(Mutex::new(HashMap::new())),
            permanent_delete_errors: Arc::new(Mutex::new(HashMap::new())),
            get_item_script: Arc::new(Mutex::new(HashMap::new())),
            list_cancel_supplied: Arc::new(Mutex::new(Vec::new())),
            open_read_bounded_cancel_supplied: Arc::new(Mutex::new(Vec::new())),
            read_data: Arc::new(Mutex::new(HashMap::new())),
            bounded_too_large: Arc::new(Mutex::new(Vec::new())),
            open_read_unsupported: Arc::new(Mutex::new(Vec::new())),
            broken_reads: Arc::new(Mutex::new(Vec::new())),
            write_data: Arc::new(Mutex::new(HashMap::new())),
            open_write_fail: Arc::new(Mutex::new(false)),
            begin_batch_fail: Arc::new(Mutex::new(false)),
            begin_batch_calls: Arc::new(Mutex::new(0)),
            commit_batch_calls: Arc::new(Mutex::new(0)),
            commit_batch_fail: Arc::new(Mutex::new(false)),
            directory_listings: Arc::new(Mutex::new(HashMap::new())),
            dir_paths: Arc::new(Mutex::new(Vec::new())),
            symlink_paths: Arc::new(Mutex::new(Vec::new())),
            item_names: Arc::new(Mutex::new(HashMap::new())),
            file_identities: Arc::new(Mutex::new(HashMap::new())),
            fetched_copy_zone: None,
            shell_actionable: false,
            shell_delete_cancelled: false,
            shell_delete_missing: 0,
            shell_delete_unconfirmed: false,
            shell_restore_nothing: false,
            shell_restore_unconfirmed: false,
            shell_dialog_hook: None,
            shell_bin_already_empty: false,
            web_openable: false,
            exportable: false,
            export_formats: crate::domain::google_export::GoogleExportFormats::default(),
            document_urls: Arc::new(Mutex::new(HashMap::new())),
            browser_urls: Arc::new(Mutex::new(HashMap::new())),
            flat_id_children: Arc::new(Mutex::new(HashMap::new())),
            requires_create: false,
            drives: Arc::new(Mutex::new(vec!["C:\\".to_string()])),
            unready_drives: Vec::new(),
            display_names: HashMap::new(),
            timestamp_support: TimestampSupport::None,
            item_last_modified: None,
            item_modified: Arc::new(Mutex::new(HashMap::new())),
            attribute_change: false,
            zone_identifier_removal: false,
            item_attributes: 0,
            watchable: false,
            watch_log: Arc::new(Mutex::new(Vec::new())),
            watch_subtree_log: Arc::new(Mutex::new(Vec::new())),
            copy_preapproved: Arc::new(Mutex::new(Vec::new())),
            native_move_rewrites: Arc::new(Mutex::new(false)),
            reports_verify_pairs: Arc::new(Mutex::new(false)),
            copy_unfinished: Arc::new(Mutex::new(Vec::new())),
            copy_dests_override: Arc::new(Mutex::new(None)),
            transfer_unattended: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_names: Arc::new(Mutex::new(Vec::new())),
            capture_transfer_dests: false,
            nonempty_dirs: Arc::new(Mutex::new(Vec::new())),
            raise_cancel_on_duplicate: Arc::new(Mutex::new(false)),
            cancel_inside_duplicate_leaving_partial: Arc::new(Mutex::new(false)),
            link_creation_supported: Arc::new(Mutex::new(true)),
            name_equivalence: Arc::new(Mutex::new(NameEquivalence::IgnoreCase)),
            name_equivalence_in: Arc::new(Mutex::new(HashMap::new())),
            filesystem_locations: Arc::new(Mutex::new(HashMap::new())),
            namespace_parsing_names: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Registers `filesystem_location(from)` to return `Some(to)` (#2299). A knob for imitating
    /// a Shell location that resolves to a real folder (`shell:Downloads`, etc.) — a path with
    /// no registration stays `None` (the default, imitating a namespace root such as the
    /// desktop).
    pub fn with_filesystem_location(self, from: &str, to: &str) -> Self {
        self.filesystem_locations
            .lock()
            .unwrap()
            .insert(PathBuf::from(from), PathBuf::from(to));
        self
    }

    /// Registers `namespace_parsing_name(from)` to return `Some(to)` (#2416). A knob for
    /// imitating an alias of a namespace location (`shell:RecycleBinFolder`, etc.).
    pub fn with_namespace_parsing_name(self, from: &str, to: &str) -> Self {
        self.namespace_parsing_names
            .lock()
            .unwrap()
            .insert(PathBuf::from(from), PathBuf::from(to));
        self
    }

    /// Swaps in the return value of [`FileSystem::name_equivalence`] (#1459 self-review).
    pub fn set_name_equivalence(&self, value: NameEquivalence) {
        *self.name_equivalence.lock().unwrap() = value;
    }

    /// Sets the rule `name_equivalence_in(dir)` returns (#3386).
    pub fn set_name_equivalence_in(&self, dir: PathBuf, value: NameEquivalence) {
        self.name_equivalence_in.lock().unwrap().insert(dir, value);
    }

    /// Makes `remove_empty_dir` declare that this folder is not empty (#2029).
    pub fn set_nonempty_dir(&self, path: PathBuf) {
        self.nonempty_dirs.lock().unwrap().push(path);
    }

    /// Makes `copy_items` / `move_items` capture the actual destinations (the local FS
    /// equivalent, #1645).
    pub fn capture_transfer_dests(mut self) -> Self {
        self.capture_transfer_dests = true;
        self
    }

    /// Swaps in the return value of `timestamp_change_support()` (#1527).
    pub fn timestamp_support(mut self, support: TimestampSupport) -> Self {
        self.timestamp_support = support;
        self
    }

    /// Swaps in the `last_modified` that `get_item()` returns (#1527).
    pub fn item_last_modified(mut self, t: std::time::SystemTime) -> Self {
        self.item_last_modified = Some(t);
        self
    }

    /// Makes `supports_attribute_change()` `true` (#1620).
    pub fn attribute_change(mut self) -> Self {
        self.attribute_change = true;
        self
    }

    /// Pins the return value of `fetched_copy_zone()` (#2896).
    pub fn with_fetched_copy_zone(
        mut self,
        zone: Option<crate::domain::zone_identifier::ZoneId>,
    ) -> Self {
        self.fetched_copy_zone = Some(zone);
        self
    }

    /// Makes `supports_zone_identifier_removal()` `true` (#1373).
    pub fn zone_identifier_removal(mut self) -> Self {
        self.zone_identifier_removal = true;
        self
    }

    /// Swaps in the `attributes` that `get_item()` returns (#1620).
    pub fn item_attributes(mut self, attributes: u32) -> Self {
        self.item_attributes = attributes;
        self
    }

    /// Swaps in the list that `list_drives()` returns. Pass values in the `"C:\"` form to match
    /// the implementation of the supplier (`LocalFileSystem`) (#972 was caused by a mismatch of
    /// this trailing `\`).
    pub fn with_drives(self, drives: Vec<&str>) -> Self {
        *self.drives.lock().unwrap() = drives.into_iter().map(String::from).collect();
        self
    }

    /// Makes `is_drive_ready(root)` return `false` for these roots (the `"D:\"` form), simulating
    /// a drive with no media (#3046). Without it every drive is ready.
    pub fn with_unready_drives(mut self, drives: Vec<&str>) -> Self {
        self.unready_drives = drives.into_iter().map(String::from).collect();
        self
    }

    /// Makes `get_display_name(path)` return `name` (#2415).
    pub fn with_display_name(mut self, path: &str, name: &str) -> Self {
        self.display_names
            .insert(PathBuf::from(path), name.to_string());
        self
    }

    /// Makes this a mock whose `as_shell_actionable()` returns `Some` (the local FS equivalent).
    pub fn shell_actionable(mut self) -> Self {
        self.shell_actionable = true;
        self
    }

    /// Makes the existence check of these paths "unknown" (#2140). `try_exists` then returns
    /// `Err(AppError::Io(os error 59))`. A knob for imitating a momentary NAS drop.
    pub fn presence_unknown(self, paths: Vec<&str>) -> Self {
        *self.unknown_presence.lock().unwrap() = paths.iter().map(PathBuf::from).collect();
        self
    }

    /// Makes each `try_exists` take this long, as on a slow server (#3484).
    pub fn slow_presence(mut self, delay: std::time::Duration) -> Self {
        self.presence_delay = delay;
        self
    }

    /// Makes a mock in which the permanent deletion of the Recycle Bin was **canceled** (`Ok`,
    /// but not a single real entity was deleted) (#1765). Equivalent to the state where the
    /// shell's confirm dialog was closed with [No].
    pub fn shell_delete_cancelled(mut self) -> Self {
        self.shell_delete_cancelled = true;
        self
    }

    /// Makes a mock in which the permanent deletion of the Recycle Bin **partially fails** (some
    /// were deleted, but `n` items were not found in the Recycle Bin and an `Err` is returned
    /// too) (#1765).
    pub fn shell_delete_missing(mut self, count: usize) -> Self {
        self.shell_delete_missing = count;
        self
    }

    /// Makes a mock in which the permanent deletion of Recycle Bin items confirms only the first
    /// item as gone, without an error (#3030).
    pub fn shell_delete_unconfirmed(mut self) -> Self {
        self.shell_delete_unconfirmed = true;
        self
    }

    /// Makes a mock in which restoring from the Recycle Bin **restores nothing** (`Ok`, but the
    /// results are empty) (#1784). Equivalent to running "Restore All" on an empty
    /// Recycle Bin.
    pub fn shell_restore_nothing(mut self) -> Self {
        self.shell_restore_nothing = true;
        self
    }

    /// Runs `hook` while the shell's dialog would be up in the shell-run Recycle Bin operations
    /// (#3047). See [`Self::shell_dialog_hook`].
    pub fn on_shell_dialog(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.shell_dialog_hook = Some(Arc::new(hook));
        self
    }

    /// Makes a mock whose Recycle Bin is already empty when it is emptied (#3047).
    pub fn shell_bin_already_empty(mut self) -> Self {
        self.shell_bin_already_empty = true;
        self
    }

    fn run_shell_dialog_hook(&self) {
        if let Some(hook) = &self.shell_dialog_hook {
            hook();
        }
    }

    /// The results of a restore (#1784). Both a selective restore and a full restore are decided
    /// by the same knob — both return only "did even one come back", so there is no reason to
    /// give each route a different rule.
    fn restore_outcome(&self) -> RestoreOutcome {
        if self.shell_restore_nothing {
            RestoreOutcome::none()
        } else {
            RestoreOutcome {
                unconfirmed: self.shell_restore_unconfirmed,
                ..RestoreOutcome::restored()
            }
        }
    }

    /// Makes a mock in which a restore brings something back but not every item is confirmed
    /// back (#3030).
    pub fn shell_restore_unconfirmed(mut self) -> Self {
        self.shell_restore_unconfirmed = true;
        self
    }

    /// Makes a mock whose `as_watchable()` returns `Some` (the local FS equivalent) (#1375).
    /// It sets up no real watch; it only records the request into
    /// [`watch_log`](Self::watch_log).
    pub fn watchable(mut self) -> Self {
        self.watchable = true;
        self
    }

    /// The `(path, debounce window)` of the watches requested so far (#1375).
    pub fn watch_requests(&self) -> Vec<(PathBuf, std::time::Duration)> {
        self.watch_log.lock().unwrap().clone()
    }

    /// The `(path, debounce window)` of the **recursive** watches requested so far (#2250 M1).
    pub fn watch_subtree_requests(&self) -> Vec<(PathBuf, std::time::Duration)> {
        self.watch_subtree_log.lock().unwrap().clone()
    }

    /// Makes a mock whose `as_web_openable()` returns `Some` (the cloud equivalent) (#857).
    /// URLs are unregistered by default, so `document_url()` / `browser_url()` fail, which lets
    /// a test verify only the branches without the execute route launching an external app.
    pub fn web_openable(mut self) -> Self {
        self.web_openable = true;
        self
    }

    /// Makes a mock whose `as_exportable()` returns `Some` (the Google Drive equivalent) (#1874).
    ///
    /// Whether to convert is decided per item by `subkind` — returning `Some` does not itself
    /// mean "always convert". Names are made through the same single source as the
    /// implementation (`GoogleNativeKind::plan`).
    pub fn exportable(mut self) -> Self {
        self.exportable = true;
        self
    }

    /// Swaps in the choice of export formats (#1885). Used together with `exportable()`.
    ///
    /// The same value that the implementation (`GoogleDriveProvider`) reads from
    /// `ExportFormatCell` is placed here, so "how does the destination name change when the
    /// setting is changed" can be measured through the FS.
    pub fn with_export_formats(
        mut self,
        formats: crate::domain::google_export::GoogleExportFormats,
    ) -> Self {
        self.export_formats = formats;
        self
    }

    /// Simulates a flat-ID cloud (Box/GD) (#774). Regards `names` as existing directly under
    /// `dir`, matches names in `resolve_existing`, and makes `requires_create_before_write()`
    /// `true`. `exists()` stays false unless registered separately (a flat id cannot look up a
    /// synthetic path).
    pub fn with_flat_id_children(self, dir: &str, names: Vec<&str>) -> Self {
        self.flat_id_children.lock().unwrap().insert(
            PathBuf::from(dir),
            names.into_iter().map(String::from).collect(),
        );
        Self {
            requires_create: true,
            ..self
        }
    }

    pub fn get_calls(&self) -> Vec<CallLog> {
        self.calls.lock().unwrap().clone()
    }

    /// Pushes one existence check as [`CallLog::Exists`] (shared by `exists` / `try_exists`).
    fn record_exists(&self, path: &Path) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Exists(path.to_path_buf()));
    }

    /// Whether it is a registered path (an empty path equivalent to the root, and `.`, always
    /// exist). Nothing is recorded.
    fn presence_of(&self, path: &Path) -> bool {
        let p = path.to_path_buf();
        let normalized_p = crate::domain::virtual_path::normalize_path_buf(&p);
        self.existing_paths.contains(&normalized_p)
            || p.as_os_str().is_empty()
            || p == Path::new(".")
    }

    pub fn set_should_fail(&self, fail: bool) {
        *self.should_fail.lock().unwrap() = fail;
    }

    /// Makes `duplicate_item` raise the `cancellation_token` it was passed (#2066).
    pub fn set_raise_cancel_on_duplicate(&self, v: bool) {
        *self.raise_cancel_on_duplicate.lock().unwrap() = v;
    }

    /// Makes `duplicate_item` play out "create the destination partway, then abort" (#2066).
    pub fn set_cancel_inside_duplicate_leaving_partial(&self, v: bool) {
        *self.cancel_inside_duplicate_leaving_partial.lock().unwrap() = v;
    }

    /// Switches whether permanent deletion is supported (#862).
    pub fn set_permanent_delete_support(&self, supported: bool) {
        *self.permanent_delete_supported.lock().unwrap() = supported;
    }

    /// Switches whether it is a target of the Virtual Trash (#1434).
    pub fn set_virtual_trash_support(&self, supported: bool) {
        *self.virtual_trash_supported.lock().unwrap() = supported;
    }

    /// Sets the items for which `restore_trashed` answers "not in the Recycle Bin either"
    /// (#2712).
    pub fn set_trash_restore_gone(&self, paths: Vec<PathBuf>) {
        *self.trash_restore_gone.lock().unwrap() = paths;
    }

    /// Switches whether it declares support for restoring from the server-side Recycle Bin
    /// (#2712).
    pub fn set_trash_restore_support(&self, supported: bool) {
        *self.trash_restore_supported.lock().unwrap() = supported;
    }

    /// Sets the basis of the location that `item_location` (#2714) returns. Puts the boundary
    /// path on the identity of `base`.
    pub fn set_item_location_base(&self, base: Option<crate::domain::virtual_path::VirtualPath>) {
        *self.item_location_base.lock().unwrap() = base;
    }

    /// Switches whether exclusive new creation is supported (#1391).
    pub fn set_exclusive_create_support(&self, supported: bool) {
        *self.exclusive_create_supported.lock().unwrap() = supported;
    }

    /// Declares that this item cannot be sent to the Recycle Bin (#1706).
    pub fn set_untrashable(&self, path: PathBuf) {
        self.untrashable_paths.lock().unwrap().push(path);
    }

    /// Makes `delete_items` capture the paths inside the Recycle Bin (#563 / #1757). The local
    /// FS equivalent.
    pub fn set_trash_capture(&self, capture: bool) {
        *self.trash_capture.lock().unwrap() = capture;
    }

    pub fn set_error(&self, path: PathBuf, error: String) {
        self.errors.lock().unwrap().insert(path, error);
    }

    /// Fails only `get_item(path)` (#1984). For the reason, see
    /// [`get_item_errors`](Self::get_item_errors).
    pub fn set_get_item_error(&self, path: PathBuf, error: String) {
        self.get_item_errors.lock().unwrap().insert(path, error);
    }

    /// Sets up the results of `get_item(path)` in call order (#2362). For the reason, see
    /// [`get_item_script`](Self::get_item_script).
    pub fn script_get_item(&self, path: PathBuf, steps: Vec<GetItemStep>) {
        self.get_item_script
            .lock()
            .unwrap()
            .insert(path, steps.into());
    }

    /// Fails only `path` for permanent deletion (`delete_items_permanently` and the
    /// non-elevating `delete_permanently_without_elevation` (#2368)) (#2362). For the reason,
    /// see [`permanent_delete_errors`](Self::permanent_delete_errors).
    pub fn set_permanent_delete_error(&self, path: PathBuf, error: String) {
        self.permanent_delete_errors
            .lock()
            .unwrap()
            .insert(path, error);
    }

    /// The shared behavior of permanent deletion. Records `log`, looks at `should_fail`, fails
    /// by `errors` and `permanent_delete_errors`, and stops at the first failure. The only
    /// difference between `delete_items_permanently*` and `delete_permanently_without_elevation`
    /// (#2368) is the variant it records.
    fn permanent_delete_outcome(
        &self,
        paths: &[PathBuf],
        log: CallLog,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // Attach the variant that was called, so that the failure text tells which route it was.
        let which = match &log {
            CallLog::DeletePermanentlyWithoutElevation(_) => "delete_permanently_without_elevation",
            _ => "delete_items_permanently",
        };
        self.calls.lock().unwrap().push(log);

        if *self.should_fail.lock().unwrap() {
            return (
                DeleteOutcome::none(),
                Err(AppError::Unknown(format!("Mock error: {which}").into())),
            );
        }

        let errors = self.errors.lock().unwrap();
        let permanent_errors = self.permanent_delete_errors.lock().unwrap();
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut result = Ok(());
        for path in paths {
            if let Some(err) = errors.get(path).or_else(|| permanent_errors.get(path)) {
                result = Err(AppError::Unknown(err.clone().into()));
                break;
            }
            deleted.push(path.clone());
        }
        drop(permanent_errors);
        drop(errors);
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// Pre-populate a file's byte content so that `open_read()` can serve it.
    pub fn set_read_data(&self, path: PathBuf, data: Vec<u8>) {
        self.read_data.lock().unwrap().insert(path, data);
    }

    /// Retrieve bytes written to `path` by a `MockWriter`.
    pub fn get_write_data(&self, path: &Path) -> Option<Vec<u8>> {
        self.write_data.lock().unwrap().get(path).cloned()
    }

    /// Fails `open_read_bounded(path, _)` with [`AppError::ArchiveEntryTooLarge`] (#1094).
    /// `open_read()` still succeeds, so a format where "only the head cannot be read" (RAR) can
    /// be reproduced.
    pub fn set_bounded_read_too_large(&self, path: PathBuf) {
        self.bounded_too_large.lock().unwrap().push(path);
    }

    /// Fails `open_read(path)` with [`AppError::Unsupported`] (#1878). Imitates an item that has
    /// no body bytes (Box's `web_link` / Google Drive's native formats).
    pub fn set_open_read_unsupported(&self, path: PathBuf) {
        self.open_read_unsupported.lock().unwrap().push(path);
    }

    /// Makes the reader of `path` fail after its data (#3449).
    pub fn set_read_breaks(&self, path: PathBuf) {
        self.broken_reads.lock().unwrap().push(path);
    }

    /// Set a custom listing returned by `list_directory()` for `path`.
    /// Bypasses the `exists()` check, allowing pipe-format SharePoint paths.
    pub fn set_directory_listing(&self, path: PathBuf, items: Vec<FileItem>) {
        self.directory_listings.lock().unwrap().insert(path, items);
    }

    /// Mark `path` so that `get_item()` returns `FileType::Dir`.
    pub fn mark_as_dir(&self, path: PathBuf) {
        self.dir_paths.lock().unwrap().push(path);
    }

    /// Makes `get_item()` return `FileType::Symlink` for `path` (#2879).
    pub fn mark_as_symlink(&self, path: PathBuf) {
        self.symlink_paths.lock().unwrap().push(path);
    }

    /// Makes the name that `get_item()` returns for `path` be `name` (#1855).
    ///
    /// For details, see [`item_names`](Self::item_names).
    pub fn set_file_identity(&self, path: PathBuf, identity: FileIdentity) {
        self.file_identities.lock().unwrap().insert(path, identity);
    }

    pub fn set_item_name(&self, path: PathBuf, name: &str) {
        self.item_names
            .lock()
            .unwrap()
            .insert(path, name.to_string());
    }
}

impl FileSystem for MockFileSystem {
    fn item_location(&self, path: &Path) -> Option<crate::domain::virtual_path::VirtualPath> {
        self.item_location_base
            .lock()
            .unwrap()
            .as_ref()
            .map(|base| base.sibling_from_fs_path(path))
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ListDirectory(path.to_path_buf()));
        self.list_cancel_supplied
            .lock()
            .unwrap()
            .push(cancel.is_some());

        // Return custom listing if set — bypasses exists() to support pipe-format paths.
        let custom = self.directory_listings.lock().unwrap().get(path).cloned();
        let items = if let Some(items) = custom {
            items
        } else {
            if !self.exists(path) {
                return Err(AppError::PathNotFound(path.display().to_string()));
            }

            if let Some(err) = self.errors.lock().unwrap().get(path) {
                return Err(AppError::Unknown(err.clone().into()));
            }

            if *self.should_fail.lock().unwrap() {
                return Err(AppError::Unknown(
                    "Mock error: list_directory".to_string().into(),
                ));
            }

            vec![FileItem::new(
                "dummy.txt".to_string(),
                path.join("dummy.txt"),
                FileType::File,
                100,
                None,
                0,
            )]
        };

        sink.push_batch(items);
        Ok(())
    }

    fn file_identity(&self, path: &Path) -> Option<FileIdentity> {
        self.file_identities.lock().unwrap().get(path).copied()
    }

    fn name_equivalence(&self) -> NameEquivalence {
        *self.name_equivalence.lock().unwrap()
    }

    fn name_equivalence_in(&self, dir: &Path, names: &[&str]) -> NameEquivalence {
        if let Some(value) = self.name_equivalence_in.lock().unwrap().get(dir) {
            return *value;
        }
        let pair = names.iter().enumerate().any(|(i, a)| {
            names[i + 1..]
                .iter()
                .any(|b| a != b && a.eq_ignore_ascii_case(b))
        });
        if pair {
            NameEquivalence::Exact
        } else {
            self.name_equivalence()
        }
    }

    fn filesystem_location(&self, path: &Path) -> Option<PathBuf> {
        self.filesystem_locations.lock().unwrap().get(path).cloned()
    }

    fn namespace_parsing_name(&self, path: &Path) -> Option<PathBuf> {
        self.namespace_parsing_names
            .lock()
            .unwrap()
            .get(path)
            .cloned()
    }

    fn exists(&self, path: &Path) -> bool {
        self.record_exists(path);
        self.presence_of(path)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        self.record_exists(path);
        std::thread::sleep(self.presence_delay);
        let normalized_p = crate::domain::virtual_path::normalize_path_buf(path);
        if self
            .unknown_presence
            .lock()
            .unwrap()
            .contains(&normalized_p)
        {
            return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
        }
        Ok(self.presence_of(path))
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: list_drives".to_string().into(),
            ));
        }
        Ok(self.drives.lock().unwrap().clone())
    }

    fn is_drive_ready(&self, root: &str) -> bool {
        !self
            .unready_drives
            .iter()
            .any(|unready| unready.eq_ignore_ascii_case(root))
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        if let Some(name) = self.display_names.get(path) {
            return Some(name.clone());
        }
        // Without a registration, the same answer as the trait default (so as not to change the
        // premises of existing tests).
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .or_else(|| {
                path.is_absolute()
                    .then(|| path.to_string_lossy().to_string())
            })
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: get_item".to_string().into()));
        }

        if let Some(err) = self.get_item_errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        let step = self
            .get_item_script
            .lock()
            .unwrap()
            .get_mut(path)
            .and_then(|q| q.pop_front());
        let created = match step {
            Some(GetItemStep::NotFound) => {
                return Err(AppError::PathNotFound(path.display().to_string()));
            }
            Some(GetItemStep::Fail(err)) => return Err(AppError::Unknown(err.into())),
            Some(GetItemStep::Created(t)) => Some(t),
            None => None,
        };

        let is_dir = self.dir_paths.lock().unwrap().contains(&path.to_path_buf());

        // Report the actual size of pre-populated read_data if present.
        let size = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .map(|d| d.len() as u64)
            .unwrap_or(0);

        // For pipe-format SharePoint paths ("site|drive|item/path"), Rust's Path
        // treats '/' as a separator so file_name() correctly returns the last segment.
        // A name that was explicitly set up takes priority (#1855. See `item_names`).
        let name = self
            .item_names
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .or_else(|| path.file_name().map(|s| s.to_string_lossy().to_string()))
            .unwrap_or_else(|| "mock".to_string());

        let mut item = FileItem::new(
            name,
            path.to_path_buf(),
            if is_dir {
                FileType::Directory
            } else if self
                .symlink_paths
                .lock()
                .unwrap()
                .contains(&path.to_path_buf())
            {
                FileType::Symlink
            } else {
                FileType::File
            },
            size,
            self.item_modified
                .lock()
                .unwrap()
                .get(path)
                .copied()
                .or(self.item_last_modified),
            self.item_attributes,
        );
        if created.is_some() {
            item.created = created;
        }
        Ok(item)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenRead(path.to_path_buf()));

        if self
            .open_read_unsupported
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::Unsupported);
        }

        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("MockFileSystem: no read_data for {}", path.display()),
                ))
            })?;

        if self.broken_reads.lock().unwrap().iter().any(|p| p == path) {
            struct Dropped;
            impl std::io::Read for Dropped {
                fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                    Err(std::io::ErrorKind::ConnectionReset.into())
                }
            }
            return Ok(Box::new(std::io::Read::chain(
                std::io::Cursor::new(data),
                Dropped,
            )));
        }
        Ok(Box::new(std::io::Cursor::new(data)))
    }

    /// Bounded read (#1091). Records `OpenReadBounded` rather than `OpenRead`, and the real
    /// work is `take(limit)` as in the default implementation (the mock's `open_read` is a
    /// Cursor, so lazy is enough).
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenReadBounded(path.to_path_buf(), limit));
        self.open_read_bounded_cancel_supplied
            .lock()
            .unwrap()
            .push(cancel.is_some());

        if self
            .bounded_too_large
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::ArchiveEntryTooLarge(path.display().to_string()));
        }

        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("MockFileSystem: no read_data for {}", path.display()),
                ))
            })?;

        Ok(Box::new(std::io::Read::take(
            std::io::Cursor::new(data),
            limit,
        )))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        Some(self)
    }

    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        self.fetched_copy_zone
            .unwrap_or(Some(crate::domain::zone_identifier::ZoneId::Internet))
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        self.shell_actionable
            .then_some(self as &dyn ShellActionFileSystem)
    }

    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        self.web_openable
            .then_some(self as &dyn WebOpenableFileSystem)
    }

    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        self.exportable
            .then_some(self as &dyn crate::domain::file_system::ExportableFileSystem)
    }

    fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> {
        self.watchable.then_some(self as &dyn WatchableFileSystem)
    }
}

/// A stub that records only the **requests** for watching (#1375). It does no real file
/// watching.
///
/// Used to verify whether a watch is attached (pause, exclusion, item-count threshold) and the
/// debounce window that was passed. No events occur, so `on_change` is never called and nothing
/// is pushed into `events`.
impl WatchableFileSystem for MockFileSystem {
    fn watch(
        &self,
        path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        self.watch_log
            .lock()
            .unwrap()
            .push((path.to_path_buf(), debounce));
        Ok(Box::new(StubDirectoryWatch))
    }

    fn watch_subtree(
        &self,
        path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        self.watch_subtree_log
            .lock()
            .unwrap()
            .push((path.to_path_buf(), debounce));
        Ok(Box::new(StubDirectoryWatch))
    }
}

/// The running handle that [`MockFileSystem::watch`] returns. Neither stopping nor arming does
/// anything.
struct StubDirectoryWatch;

impl DirectoryWatch for StubDirectoryWatch {
    fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
        true
    }
}

/// The capability to convert and write out (#1874). As in the Google Drive implementation, the
/// decision looks only at `subkind`.
impl crate::domain::file_system::ExportableFileSystem for MockFileSystem {
    fn export_plan(
        &self,
        name: &str,
        subkind: Option<crate::domain::file_system::ItemSubkind>,
    ) -> Option<crate::domain::file_system::ExportPlan> {
        match subkind {
            Some(crate::domain::file_system::ItemSubkind::GoogleNative(kind)) => {
                Some(kind.plan(name, self.export_formats))
            }
            _ => None,
        }
    }

    fn open_export(
        &self,
        path: &Path,
        _plan: &crate::domain::file_system::ExportPlan,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
        let data = self
            .read_data
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default();
        let len = data.len() as u64;
        Ok((Box::new(std::io::Cursor::new(data)), Some(len)))
    }
}

/// For the execute route (#857 / #858) tests. Returns the registered URL and fails if it is
/// unregistered.
impl WebOpenableFileSystem for MockFileSystem {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::BrowserUrl(path.to_path_buf()));
        Self::lookup_url(&self.browser_urls, path)
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DocumentUrl(path.to_path_buf()));
        Self::lookup_url(&self.document_urls, path)
    }
}

impl MockFileSystem {
    /// Notes the list of destination names that the transfer received (#1479). `None` is pushed
    /// as an empty list — "it was called but no rename was passed" and "it was not called at
    /// all" are different claims, so one list is always left per call.
    fn record_dest_names(&self, dest_names: Option<&[Option<String>]>) {
        self.transfer_dest_names.lock().unwrap().push(
            dest_names
                .map(<[Option<String>]>::to_vec)
                .unwrap_or_default(),
        );
    }

    /// The actual destinations of a transfer (#1645). An empty `Vec` unless it declares that it
    /// captures (the cloud equivalent = outside the Undo's scope).
    ///
    /// Builds the actual destinations. **Places them under the names that `dest_names` points
    /// to** (#1479) — unless the result is the same as the production FS renaming and placing,
    /// only the destination that the Undo records would keep the original name in the mock, and
    /// the round trip of a flatten copy could not be measured by a test.
    fn transfer_dests(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
    ) -> Vec<TransferDest> {
        if !self.capture_transfer_dests {
            return Vec::new();
        }
        srcs.iter()
            .enumerate()
            .map(|(i, src)| TransferDest {
                dest: crate::domain::fs_boundary_path::join_child(
                    dest,
                    &crate::domain::file_system::dest_name_at(
                        dest_names,
                        i,
                        &src.file_name().unwrap_or_default().to_string_lossy(),
                    ),
                ),
                src: src.clone(),
                overwrote: false,
            })
            .collect()
    }

    fn lookup_url(
        urls: &Arc<Mutex<HashMap<PathBuf, String>>>,
        path: &Path,
    ) -> Result<String, AppError> {
        urls.lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().to_string()))
    }
}

/// A no-op implementation for the reversibility decision (#560) tests. It does no real shell
/// operations.
impl ShellActionFileSystem for MockFileSystem {
    fn execute(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Execute(path.to_path_buf()));
        self.run_shell_dialog_hook();
        match self.execute_errors.lock().unwrap().get(path).copied() {
            Some(make) => Err(make()),
            None => Ok(()),
        }
    }

    fn edit(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Edit(path.to_path_buf()));
        self.run_shell_dialog_hook();
        if let Some(make) = self.edit_errors.lock().unwrap().get(path).copied() {
            return Err(make());
        }
        // Makes a launch failure reproducible (in production, no app answers the `edit` verb and
        // it is `SE_ERR_NOASSOC`, #1886). Whether the caller swallows the failure cannot be told
        // from the record alone (the same reason as `show_properties`, #1123).
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        Ok(())
    }

    fn show_properties(&self, path: &Path, _window: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ShowProperties(path.to_path_buf()));
        // `ShellExecuteExW` dispatches posted messages during the *Properties* verb too (#3170).
        self.run_shell_dialog_hook();
        // Makes a launch failure reproducible (in production `ShellExecuteExW` returns FALSE,
        // #1514). Whether the caller swallows the failure cannot be told from the record alone
        // (#1123).
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        Ok(())
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        _window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RestoreItems(paths.to_vec()));
        self.run_shell_dialog_hook();
        (self.restore_outcome(), Ok(()))
    }

    fn restore_all_items(&self, _window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::RestoreAllItems);
        (self.restore_outcome(), Ok(()))
    }

    fn empty_recycle_bin(&self, _window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::EmptyRecycleBin);
        self.run_shell_dialog_hook();
        // The operation names no target, so only the mark goes into the results (#1765).
        let outcome = DeleteOutcome {
            deleted_any: !self.shell_delete_cancelled && !self.shell_bin_already_empty,
            nothing_to_delete: self.shell_bin_already_empty,
            ..DeleteOutcome::none()
        };
        (outcome, Ok(()))
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        _window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RecycleBinDelete(paths.to_vec()));
        self.run_shell_dialog_hook();
        let outcome = if self.shell_delete_cancelled {
            DeleteOutcome::none()
        } else {
            DeleteOutcome {
                deleted: if self.shell_delete_unconfirmed {
                    paths.iter().take(1).cloned().collect()
                } else {
                    paths.to_vec()
                },
                deleted_any: true,
                ..DeleteOutcome::none()
            }
        };
        let result = if self.shell_delete_missing > 0 {
            Err(AppError::RecycleBinDeleteFailed(self.shell_delete_missing))
        } else {
            Ok(())
        };
        (outcome, result)
    }
}

impl WritableFileSystem for MockFileSystem {
    fn check_fits(&self, _dest_dir: &Path, name: &str, _len: u64) -> Result<(), AppError> {
        if self
            .too_large_names
            .lock()
            .unwrap()
            .iter()
            .any(|n| n == name)
        {
            return Err(AppError::FileTooLargeForFileSystem {
                name: name.to_string(),
                file_system: "FAT32".to_string(),
            });
        }
        Ok(())
    }

    fn begin_write_batch(&self) -> Result<(), AppError> {
        *self.begin_batch_calls.lock().unwrap() += 1;
        if *self.begin_batch_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock begin_write_batch failure".into()));
        }
        Ok(())
    }

    fn commit_write_batch(&self) -> Result<(), AppError> {
        *self.commit_batch_calls.lock().unwrap() += 1;
        if *self.commit_batch_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock commit_write_batch failure".into()));
        }
        Ok(())
    }

    fn requires_create_before_write(&self) -> bool {
        self.requires_create
    }

    fn native_move_rewrites_data(&self, _srcs: &[PathBuf], _dest: &Path) -> bool {
        *self.native_move_rewrites.lock().unwrap()
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        collect_verify_pairs: bool,
    ) -> (
        crate::domain::file_system::NativeCopyOutcome,
        Result<(), AppError>,
    ) {
        // The same conversion as the default implementation (`split_transfer_result`). The only
        // difference is that it can return pairs.
        let (mut dests, result) =
            crate::domain::file_system::split_transfer_result(self.copy_items(
                srcs,
                names,
                dest_names,
                dest,
                owner,
                conflict,
                progress_callback,
                cancellation_token,
            ));
        if let Some(over) = self.copy_dests_override.lock().unwrap().clone() {
            dests = over;
        }
        let pairs =
            (collect_verify_pairs && *self.reports_verify_pairs.lock().unwrap()).then(|| {
                dests
                    .iter()
                    .map(|d| {
                        crate::domain::file_system::VerifyPair::from_paths(
                            d.src.clone(),
                            d.dest.clone(),
                        )
                    })
                    .collect()
            });
        let mut outcome = crate::domain::file_system::NativeCopyOutcome::from_dests(dests);
        outcome.verify_pairs = pairs;
        outcome.unfinished = self.copy_unfinished.lock().unwrap().clone();
        (outcome, result)
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        self.timestamp_support
    }

    fn supports_attribute_change(&self) -> bool {
        self.attribute_change
    }

    fn supports_zone_identifier_removal(&self) -> bool {
        self.zone_identifier_removal
    }

    fn remove_zone_identifier(&self, path: &Path) -> Result<bool, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RemoveZoneIdentifier(path.to_path_buf()));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: remove_zone_identifier".to_string().into(),
            ));
        }
        Ok(true)
    }

    fn removes_empty_dirs(&self) -> bool {
        true
    }

    /// Returns `Err` only for paths registered in `nonempty_dirs` (#2029). Otherwise it is
    /// always `Ok(EmptyDirRemoval::Removed)` — it does not look at `should_fail` (the tests of
    /// #2029 are meant to stay independent of the existing failure tests that use
    /// `should_fail`).
    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RemoveEmptyDir(path.to_path_buf()));

        if self
            .nonempty_dirs
            .lock()
            .unwrap()
            .contains(&path.to_path_buf())
        {
            return Err(AppError::Unknown(
                "Mock error: remove_empty_dir: not empty".to_string().into(),
            ));
        }
        Ok(crate::domain::file_system::EmptyDirRemoval::Removed)
    }

    /// A flat-ID cloud (Box/GD) simulation (#774): returns a name match registered in
    /// `flat_id_children` as a path equivalent to a real id. If unregistered, `None`
    /// (hierarchical-path systems = the default behavior).
    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        let map = self.flat_id_children.lock().unwrap();
        let hit = map
            .get(dir)
            .is_some_and(|names| names.iter().any(|n| n == name));
        Ok(hit.then(|| dir.join(format!("__id__{}", name))))
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::SetAttributes(path.to_path_buf(), attributes));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: set_attributes".to_string().into(),
            ));
        }
        Ok(())
    }

    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        self.attribute_masks
            .lock()
            .unwrap()
            .push((path.to_path_buf(), mask));
        let result = self.set_attributes(path, attributes);
        let injected = self.attribute_errors.lock().unwrap().get(path).copied();
        match injected {
            Some(make) => Err(make()),
            None => result,
        }
    }

    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        _: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateDir(path.to_path_buf(), name.to_string()));

        // Joining is `join_child` (not `Path::join`). This mock is used both for local physical
        // paths and for FS-boundary URL / ID chains, and a Windows `\` must not be inserted into
        // the latter.
        let path = &crate::domain::fs_boundary_path::join_child(path, name);
        if let Some(make) = self.create_dir_errors.lock().unwrap().get(path) {
            return Err(make());
        }
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: create_dir".to_string().into(),
            ));
        }
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.create_file_owners.lock().unwrap().push(owner);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateFile(path.to_path_buf(), name.to_string()));

        let target_path = path.join(name);
        // If it declares exclusive new creation, it refuses an existing one as declared (#1391).
        // If it only declared that and the implementation let existing ones pass through, the
        // tests of jobs that rely on "it stops if it exists" would guard nothing.
        if *self.exclusive_create_supported.lock().unwrap() && self.presence_of(&target_path) {
            return Err(AppError::AlreadyExists(name.to_string()));
        }
        if let Some(err) = self.errors.lock().unwrap().get(&target_path) {
            return Err(AppError::Unknown(err.clone().into()));
        }
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: create_file".to_string().into(),
            ));
        }
        Ok(target_path)
    }

    fn rename(&self, path: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.rename_owners.lock().unwrap().push(owner);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Rename(path.to_path_buf(), new_name.to_string()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string().into()));
        }
        Ok(())
    }

    fn rename_without_elevation(&self, path: &Path, new_name: &str) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::RenameWithoutElevation(
                path.to_path_buf(),
                new_name.to_string(),
            ));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string().into()));
        }
        Ok(())
    }

    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        intent: crate::domain::file_system::RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> crate::domain::file_system::RenameBatchOutcome {
        use crate::domain::file_system::RenameBatchOutcome;
        self.rename_batch_intents.lock().unwrap().push(intent);
        if let Some((renamed, message)) = self.rename_batch_script.lock().unwrap().clone() {
            self.rename_owners.lock().unwrap().push(owner);
            return RenameBatchOutcome {
                renamed,
                actual_paths: Default::default(),
                error: Some(AppError::Unknown(message.into())),
            };
        }
        // Without a setup, it is the default implementation itself (it delegates to the real
        // thing rather than copying its behavior).
        crate::domain::file_system::rename_batch_sequentially(self, items, owner, cancel, progress)
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let (outcome, result) = self.delete_items_partial(paths, names, owner, progress, cancel);
        result.map(|()| outcome.trashed)
    }

    /// This is the real thing (`delete_items` is a thin wrapper). It is made so that **each
    /// item's success or failure is decided independently** — on hitting a named error it stops
    /// there and returns **the results up to that point** (#1764).
    ///
    /// The real FSs behave that way too (the shell's `PerformOperations()` succeeds as long as
    /// even one item could be queued, and the cloud fails partway while deleting one by one). A
    /// mock that makes the whole batch an `Err` cannot reproduce the defects of partial
    /// failure in a test.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return (DeleteOutcome::none(), Err(AppError::OperationCancelled));
        }

        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DeleteItems(paths.to_vec()));

        if *self.should_fail.lock().unwrap() {
            // The whole FS is unusable (not a single item is deleted).
            return (
                DeleteOutcome::none(),
                Err(AppError::Unknown(
                    "Mock error: delete_items".to_string().into(),
                )),
            );
        }

        let errors = self.errors.lock().unwrap();
        // The local FS equivalent (capture supported) returns `(original path, path inside the
        // Recycle Bin)` = reversible. A mock without capture support has no path inside the
        // Recycle Bin, so it stays empty (outside the Undo's scope).
        let capture = *self.trash_capture.lock().unwrap();
        let mut trashed: Vec<TrashedItem> = Vec::new();
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut result = Ok(());
        for (i, path) in paths.iter().enumerate() {
            if let Some(err) = errors.get(path) {
                result = Err(AppError::Unknown(err.clone().into()));
                break;
            }
            deleted.push(path.clone());
            if capture {
                trashed.push(TrashedItem {
                    src: path.clone(),
                    trash: PathBuf::from(format!("C:\\$Recycle.Bin\\mock\\$R{i}")),
                });
            }
        }
        drop(errors);
        report_item_progress(_progress, &paths[..deleted.len()]);
        let outcome = DeleteOutcome::from_progress(paths, deleted, false, trashed, &result);
        (outcome, result)
    }

    fn supports_permanent_delete(&self) -> bool {
        *self.permanent_delete_supported.lock().unwrap()
    }

    fn supports_exclusive_create(&self) -> bool {
        *self.exclusive_create_supported.lock().unwrap()
    }

    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        *self.virtual_trash_supported.lock().unwrap()
    }

    fn supports_trash_restore(&self) -> bool {
        *self.trash_restore_supported.lock().unwrap()
    }

    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        names: Option<&[String]>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        self.restored_items.lock().unwrap().push(items.to_vec());
        // The results and the record are handled by the key (`trash`).
        let paths: Vec<PathBuf> = items.iter().map(|i| i.trash.clone()).collect();
        self.calls.lock().unwrap().push(CallLog::RestoreTrashed(
            paths.to_vec(),
            names.map(<[String]>::to_vec),
        ));
        let gone_set = self.trash_restore_gone.lock().unwrap().clone();
        let (gone, restored): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|p| gone_set.contains(p));
        let result = match gone.first() {
            Some(p) => Err(AppError::PathNotFound(p.to_string_lossy().into_owned())),
            None => Ok(()),
        };
        (TrashRestoreOutcome { restored, gone }, result)
    }

    fn can_move_to_trash(&self, path: &Path) -> bool {
        !self
            .untrashable_paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == path)
    }

    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.delete_items_permanently_partial(paths, names, owner, progress, cancel)
            .1
    }

    /// This is the real thing (`delete_items_permanently` is a thin wrapper). Permanent deletion,
    /// like [`Self::delete_items_partial`], **decides each item's success or failure
    /// independently** (#1764). No material for restoring is produced, so what is returned is
    /// only the mark of "was it deleted".
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return (DeleteOutcome::none(), Err(AppError::OperationCancelled));
        }

        self.permanent_delete_outcome(paths, CallLog::DeleteItemsPermanently(paths.to_vec()))
    }

    /// Permanent deletion without elevation (#2368). Only the recorded variant differs; the
    /// failure setup is the same as [`Self::delete_items_permanently_partial`].
    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        self.permanent_delete_outcome(
            paths,
            CallLog::DeletePermanentlyWithoutElevation(paths.to_vec()),
        )
        .1
    }

    fn copy_items(
        &self,
        driver_srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        // The production local FS uses this declaration to decide whether the OS confirm UI
        // appears, so record it to let tests verify it (#940).
        self.copy_preapproved
            .lock()
            .unwrap()
            .push(conflict.is_preapproved());
        self.transfer_unattended
            .lock()
            .unwrap()
            .push(conflict.unattended());
        self.record_dest_names(dest_names);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CopyItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: copy_items".to_string().into(),
            ));
        }
        report_item_progress(_progress, driver_srcs);
        Ok(self.transfer_dests(driver_srcs, dest_names, dest))
    }

    fn move_items(
        &self,
        driver_srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        if _cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        self.transfer_unattended
            .lock()
            .unwrap()
            .push(conflict.unattended());
        self.record_dest_names(dest_names);
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::MoveItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: move_items".to_string().into(),
            ));
        }
        Ok(self.transfer_dests(driver_srcs, dest_names, dest))
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.calls.lock().unwrap().push(CallLog::DuplicateItem(
            src.to_path_buf(),
            dest_dir.to_path_buf(),
            new_name.to_string(),
        ));

        // The shape of being stopped leaving a partial product (#2066. PR#2067 review P1). To
        // measure that the return value carries as is "the real id of the container the FS
        // actually made", which a synthetic path (`join_child`) cannot express, it returns a
        // spelling that synthesis cannot produce.
        if *self.cancel_inside_duplicate_leaving_partial.lock().unwrap() {
            return (
                Some(PathBuf::from(format!("mock-real-id:{new_name}"))),
                Err(AppError::OperationCancelled),
            );
        }

        if let Some(err) = self.errors.lock().unwrap().get(src) {
            return (None, Err(AppError::Unknown(err.clone().into())));
        }
        // A failure set up on the creation target (`join_child(dest_dir, new_name)`) (#2677).
        // Looked up separately from the duplicate source, in order to fail **only one in the
        // middle** of a numbered series made from the same duplicate source.
        let dest = crate::domain::fs_boundary_path::join_child(dest_dir, new_name);
        if let Some(err) = self.errors.lock().unwrap().get(&dest) {
            return (None, Err(AppError::Unknown(err.clone().into())));
        }

        if *self.should_fail.lock().unwrap() {
            return (
                None,
                Err(AppError::Unknown(
                    "Mock error: duplicate_item".to_string().into(),
                )),
            );
        }

        // A lever for measuring whether the flag it received is the real one (#2066). If
        // `DuplicateJob` passes `ctx.cancellation_token`, it sees the flag raised here before the
        // next item and stops.
        if *self.raise_cancel_on_duplicate.lock().unwrap()
            && let Some(token) = cancellation_token
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        (
            Some(crate::domain::fs_boundary_path::join_child(
                dest_dir, new_name,
            )),
            Ok(()),
        )
    }

    fn supports_link_creation(&self) -> bool {
        *self.link_creation_supported.lock().unwrap()
    }

    fn create_link(
        &self,
        dest_dir: &Path,
        name: &str,
        target: &Path,
        kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        self.calls.lock().unwrap().push(CallLog::CreateLink(
            dest_dir.to_path_buf(),
            name.to_string(),
            target.to_path_buf(),
            kind,
        ));

        if let Some(err) = self.errors.lock().unwrap().get(target) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        Ok(crate::domain::fs_boundary_path::join_child(dest_dir, name))
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<std::time::SystemTime>,
        _modified: Option<std::time::SystemTime>,
        _accessed: Option<std::time::SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::UpdateTimestamps(path.to_path_buf()));

        let injected = self.timestamp_errors.lock().unwrap().get(path).copied();
        if let Some(make) = injected {
            return Err(make());
        }

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone().into()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: update_timestamps".to_string().into(),
            ));
        }
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::OpenWrite(path.to_path_buf(), size_hint));

        if *self.open_write_fail.lock().unwrap() {
            return Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Mock open_write failure",
            )));
        }

        Ok(Box::new(MockWriter {
            buf: Vec::new(),
            storage: self.write_data.clone(),
            path: path.to_path_buf(),
        }))
    }
}

/// A read-only wrapper around `MockFileSystem`.
/// `as_writable()` and `as_compressible()` always return `None`,
/// making this useful for testing "unsupported write" code paths.
pub struct MockReadOnlyFs(pub MockFileSystem);

impl FileSystem for MockReadOnlyFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(path)
    }

    /// Forwards to the delegate (#1091). With the default implementation, the inner record would
    /// become `OpenRead`.
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read_bounded(path, limit, cancel)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        None
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }
}

impl CompressibleFileSystem for MockFileSystem {
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::CompressItems(
            srcs.to_vec(),
            dest.to_path_buf(),
            options.format(),
            options.password().map(|p| p.to_string()),
            options.level(),
        ));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            for src in srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone().into()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: compress_items".to_string().into(),
            ));
        }
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _: Option<isize>,
        _password_source: crate::domain::file_system::PasswordSource<'_>,
        options: crate::domain::archive_format::ExtractOptions,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::ExtractItems(
            src.to_path_buf(),
            dest.to_path_buf(),
            options,
        ));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(src) {
                return Err(AppError::Unknown(err.clone().into()));
            }
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone().into()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: extract_items".to_string().into(),
            ));
        }
        Ok(())
    }
}

/// A wrapper that delegates its capabilities wholesale to a base FS (the same shape as the
/// search result's `SearchFileSystem`, #1763).
///
/// Used to measure whether the predicate that checks "is it the same FS" (`is_same_filesystem`
/// and the redundant guards, self/descendant decision and native transfer dispatch built on it)
/// **answers with the base even through a wrapper**.
///
/// Like `SearchFileSystem`, it passes reads and `as_writable` straight to the base and claims
/// the base through [`FileSystem::delegation_base`]. **It does nothing beyond that** — if the
/// mock itself were made to tell "is it a search", then even with the decision on the code
/// under test removed, the mock would cover for it and go green.
pub struct MockDelegatingFs {
    base: Arc<dyn FileSystem>,
}

impl MockDelegatingFs {
    pub fn new(base: Arc<dyn FileSystem>) -> Self {
        Self { base }
    }
}

impl FileSystem for MockDelegatingFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.base.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.base.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.base.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read(path)
    }

    /// Forwards as is to the delegate (#2187). With the default implementation (`open_read()`),
    /// the route that asks for the key would vanish altogether.
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read_with_password(path, source)
    }

    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.base.as_ref())
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base.as_writable()
    }
}

/// A mock of an FS that sits on top of a physical file (#1477). It adds only the
/// [`FileSystem::backing_file`] that the archive FS of a physical archive claims, and passes
/// reads and writes straight to the base.
///
/// Used to create the situation "the same archive was opened as separate instances in two
/// panes" without a real archive.
pub struct MockBackedFs {
    base: MockFileSystem,
    backing: PathBuf,
}

impl MockBackedFs {
    pub fn new(backing: &str) -> Self {
        Self::with_base(backing, MockFileSystem::new(vec![]))
    }

    /// Puts it on top of a base that already has contents (items, read data) and call records.
    pub fn with_base(backing: &str, base: MockFileSystem) -> Self {
        Self {
            base,
            backing: PathBuf::from(backing),
        }
    }
}

impl FileSystem for MockBackedFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        self.base.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.base.list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.base.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read(path)
    }

    fn backing_file(&self) -> Option<&Path> {
        Some(self.backing.as_path())
    }

    /// Writes are delegated to the base, so the identity claims the base too (the convention of
    /// #1763). Whether it is the same archive is answered by its own `backing_file`
    /// (`is_same_store` also looks at the claim from before stripping).
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(&self.base)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base.as_writable()
    }
}

#[cfg(test)]
mod zone_identifier_tests {
    use super::*;

    /// Calling `WritableFileSystem::remove_zone_identifier` pushes into
    /// `CallLog::RemoveZoneIdentifier` (#1373). The `UnblockJob` tests stand on this recording
    /// route, so it is pinned first on the mock alone.
    #[test]
    fn remove_zone_identifier_is_recorded_in_call_log() {
        let fs = MockFileSystem::new(vec![]).zone_identifier_removal();
        let path = PathBuf::from("C:\\downloads\\a.txt");

        assert!(fs.supports_zone_identifier_removal());
        assert!(fs.remove_zone_identifier(&path).unwrap());

        let calls = fs.calls.lock().unwrap();
        assert_eq!(calls.as_slice(), &[CallLog::RemoveZoneIdentifier(path)]);
    }
}
