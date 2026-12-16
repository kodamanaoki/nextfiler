//! Utilities of the presentation layer

use crate::application::job_manager::WindowHandle;
use crate::application::transfer_rate::TransferRate;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

/// Converts a Win32 `HWND` into the [`WindowHandle`] at the application boundary. When passing a
/// window to the `request_*` of the JobManager, the presentation side goes through this
/// conversion so that the windows crate type is not exposed to the application (#694).
impl From<HWND> for WindowHandle {
    fn from(hwnd: HWND) -> Self {
        WindowHandle(hwnd.0 as isize)
    }
}

/// The parsing name of the UsersFiles shell folder that is reused for the **icon** of the Home
/// node (#656).
///
/// In #681 the destination of Home moved to the `home://` pseudo root, but so as not to change
/// the appearance in the tree, only the icon is still taken from this shell folder
/// ([`section_header_icon`](crate::presentation::icon_helper::section_header_icon)).
pub const HOME_PARSING_NAME: &str = "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}";

/// The fixed localized display name of the Home / section nodes of the tree (#656).
///
/// The single source for showing the same name in the tree, the tabs and the address bar. All
/// section headers, including Home (`home://`), are taken from the scheme registry (wiring
/// aggregation #664 / #681). `None` for any other path.
pub fn section_display_name(vpath: &VirtualPath) -> Option<String> {
    match vpath {
        // The display name of a section header (`home://` / `pinned://` / `drives://` /
        // `cloud://` / `wsl://`) is taken from the scheme registry as the single source.
        VirtualPath::Physical(p) => {
            crate::application::navigator::section_spec_for(&p.to_string_lossy())
                .map(|spec| (spec.display_name)())
        }
        _ => None,
    }
}

/// The name that shows a location in the history drop-down and the like (#656).
/// The Home / section nodes use the fixed localized name, and anything else uses
/// `address_bar_path()`.
pub fn display_path(vpath: &VirtualPath) -> String {
    section_display_name(vpath).unwrap_or_else(|| vpath.address_bar_path())
}

/// Whether the path is a synthetic container item that has no real entity (byte stream) (#656).
///
/// The service roots of the cloud section (SharePoint etc.), the SharePoint site nodes and the
/// OneDrive sign-in placeholders cannot be `open_read`, so they cannot be a drag source (putting
/// them in a lazily rendered `IDataObject` would result in an empty / error drop). It is used for
/// the decision to suppress starting a drag. Real folders (the real ID of `gdrive://{id}`, a real
/// SharePoint URL, etc.) are not included.
pub fn is_synthetic_container_path(path: &str) -> bool {
    crate::application::navigator::service_svg_id(path).is_some()
        || path
            .starts_with(crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX)
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_PERSONAL_PATH
        || path == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_BUSINESS_PATH
}

/// Whether this is the "Pinned" section header (`pinned://`, #657).
pub fn is_pinned_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
    )
}

/// Whether this is the "Synced folders" section header (`sync://`, #1508).
pub fn is_synced_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH
    )
}

/// Whether this is the "Tags" section header (`tag://`, #1318).
///
/// **The aggregated location (`tag://{id}`) is false.** That is a `VirtualPath::TagQuery`, and
/// [`VirtualPath::is_tag_query`] holds its decision. The children of the header are tags, while
/// the children of the aggregate are real entities — the treatment is the exact opposite, so one
/// predicate must not serve both.
pub fn is_tag_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH
    )
}

/// In the listing of a section header (`cloud://` / `tag://`), the SVG resource to **apply
/// directly to the row icon** (`None` if there is none, #656 / #1318).
///
/// These rows have pseudo paths, so sending them to role resolution would land them on the
/// generic folder icon. So the listing side sets the SVG directly
/// (`apply_section_listing_icons`), and the resolution layer excludes the same rows from its
/// targets (`build_role_item`). **This is the single source so that those two see the same
/// answer** — if they were written separately, on the day only one is added, "role resolution
/// overwrites with the folder icon right after the SVG is applied" (or the reverse: it is not
/// applied and is also excluded from resolution, so it ends up with an empty icon).
///
/// Tags (`tag://`) have no per-row differentiation, and every row gets the same price tag SVG.
/// **Only the color differs per row**, so [`section_listing_icon`] adds that as a separate axis —
/// this function is kept as a static table that depends on neither the theme nor the settings.
/// The exclusion decision of the resolution layer (`build_role_item`) consults this one, because
/// whether to exclude has nothing to do with whether a color can be produced.
pub fn section_listing_svg_id(current: &VirtualPath, item_path: &str) -> Option<u16> {
    if is_cloud_root(current) {
        return crate::application::navigator::service_svg_id(item_path);
    }
    if is_tag_root(current) {
        return Some(crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID);
    }
    None
}

/// The specification of one icon applied to a row / node of a section header (#656 / #1318 /
/// #1771).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SectionListingIcon {
    /// The SVG resource to bake.
    pub res_id: u16,
    /// The color to burn in (`0xRRGGBB`). `None` keeps the original color of the SVG.
    pub tint: Option<u32>,
}

/// The **single point** that decides the icon of a row / node of a section header (#1771).
///
/// Three paths go through it — the initial construction of the "Tags" section of the tree
/// (`build_tree_roots`), its rebuild (`TreeController::refresh_tag_section`), and the listing of
/// `tag://` / `cloud://` (`apply_section_listing_icons`). From the tree, the parent (`tag://`)
/// is passed as `current`. **That the three go through the same function is the requirement
/// itself** — Issue #1771 includes "the tree and the listing decide the color by the same rule"
/// in its scope, and if the color were derived in only one of them, on the day a tag color is
/// added the tree and the listing would show different pictures.
///
/// [`res_id`](SectionListingIcon::res_id) is taken from the static table
/// [`section_listing_svg_id`], and [`tint`](SectionListingIcon::tint) from
/// [`TagState::icon_tint_for_location`](crate::presentation::itemviews::tag_badges::TagState::icon_tint_for_location),
/// which takes the theme and the settings into account. **A cloud row has `tint` as `None`**
/// (a path other than `tag://` has no color), so a multicolor brand logo is never flattened to
/// a single color.
pub fn section_listing_icon(
    current: &VirtualPath,
    item_path: &str,
    tags: &crate::presentation::itemviews::tag_badges::TagState,
) -> Option<SectionListingIcon> {
    let res_id = section_listing_svg_id(current, item_path)?;
    Some(SectionListingIcon {
        res_id,
        tint: tags.icon_tint_for_location(item_path),
    })
}

/// Whether that listing can be a target of [`section_listing_svg_id`] (**decided by the current
/// location alone, without looking at the rows**).
///
/// The entry point to consult once, before the per-row decision. It is false for ordinary
/// folders, so a listing of 100,000 items does not need to be swept over all rows (applying the
/// icons is a hot path that runs on every enumeration, #1266).
///
/// Its definition is derived from the **same set of predicates** as [`section_listing_svg_id`],
/// so only one of them can never grow.
pub fn is_section_listing(current: &VirtualPath) -> bool {
    is_cloud_root(current) || is_tag_root(current)
}

/// Whether this is the "Drives" section header (`drives://`, #656).
pub fn is_drives_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
    )
}

/// Whether this is the "Cloud Drives" section header (`cloud://`, #656).
pub fn is_cloud_root(vpath: &VirtualPath) -> bool {
    matches!(
        vpath,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH
    )
}

/// Whether this is a **listing that is not a real folder** — a place that merely lines up and
/// shows real entities located elsewhere, where nothing can be placed and whose descendants
/// cannot be enumerated by the same `FileSystem` (#2289).
///
/// An operation that "treats that listing as the tree of one folder" cannot put the true
/// location on **either side** here. There are 3 users, and they all consult this one so that
/// the exclusion sets do not diverge:
/// - Subtree bulk application (#485, [`supports_apply_view_props`]): the scan keeps using the
///   `FileSystem` from the start for the descendants too, so starting from a pseudo file system
///   that makes everything except the root a `PathNotFound` breaks down right below it, and
///   causes an inconsistency where the descendants are all replaced but the subtree is not
///   applied.
/// - Folder sync (#940 / #2256): making it the sync source means the descendants cannot be
///   enumerated and the copy always fails, yet only the deletion of the mirror (the deletion is
///   executed first) succeeds on the sync destination (measured with `pinned://`).
/// - Folder comparison marks (#861 / #2283): the counterpart is looked up by name, but the names
///   lined up there come from separate locations, so matching them is meaningless (the same
///   name is folded into one entry by the index).
///
/// Targets:
/// - Synthetic views (`search://` / `tag://{id}`, [`VirtualPath::is_synthetic_view`]).
/// - Section headers (`home://` / `pinned://` / `tag://` / `drives://` / `cloud://` /
///   `wsl://`): `SectionRootFileSystem` makes everything except the root a `PathNotFound`. The
///   decision is delegated to the scheme registry (`is_section_root`), so this needs no change
///   when sections are added (#658).
/// - Synthetic roots (`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://{url}` /
///   each cloud service root and the OneDrive sign-in placeholders): the children switch to a
///   real file system, so the pseudo file system at the start cannot enumerate anything other
///   than the root / site (the real drive / library URLs).
/// - The Recycle Bin (the Shell's RecycleBin): a listing of deleted items whose original
///   locations are scattered.
/// - Shell namespaces that are not file systems (This PC, Control Panel, Network, Libraries,
///   those without `SFGAO_FILESYSTEM`; #2298): what is lined up there are drives and applets,
///   matching their names against the names of real folders is meaningless, and bulk
///   application would scan all drives from the children (`C:\` etc.). A Shell that resolves to
///   a real folder, such as `shell:SendTo`, is not included. The decision calls COM once
///   ([`shell_location_is_filesystem`](crate::infrastructure::shell_filesystem::shell_location_is_filesystem);
///   if it cannot be resolved, it falls to the including side).
///
/// **The real entities under** a section or a synthetic root (`C:\`,
/// `\\wsl.localhost\Ubuntu`, real cloud folders) are not included. The destination guard for
/// paste and create looks at [`VirtualPath::is_synthetic_view`] rather than this (a section
/// header has `None` for `as_writable()`, so the ordinary write guard takes care of it).
pub fn is_non_folder_listing(vpath: &VirtualPath) -> bool {
    if vpath.is_synthetic_view() {
        return true;
    }
    // Section headers and synthetic roots (pseudo file systems whose children switch to a real
    // file system). Both are represented by pseudo path strings of `VirtualPath::Physical`.
    if let VirtualPath::Physical(p) = vpath {
        let s = p.to_string_lossy();
        if crate::application::navigator::is_section_root(&s)
            || s == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH
            || s == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH
            || is_synthetic_container_path(&s)
        {
            return true;
        }
    }
    if vpath.is_recycle_bin() {
        return true;
    }
    match vpath {
        VirtualPath::Shell(parsing_name) => {
            !crate::infrastructure::shell_filesystem::shell_location_is_filesystem(parsing_name)
        }
        _ => false,
    }
}

/// Whether the current folder is a "real directory tree" that can be a target of subtree bulk
/// application (#485, `ApplyViewPropsJob`). The set of exclusions and the reasons are held by
/// [`is_non_folder_listing`].
pub fn supports_apply_view_props(vpath: &VirtualPath) -> bool {
    !is_non_folder_listing(vpath)
}

/// A summary of the operation targets (the marks, or the cursor row if there are none; #2424)
/// (#680). The count excluding `..`, the total size of files only, and whether it contains at
/// least one file. Folders are not included in the size (following Explorer; no recursive
/// calculation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SelectionSummary {
    pub count: usize,
    pub size: u64,
    pub has_file: bool,
}

/// Aggregates a summary from a sequence of references to the selected items (#680). `..`
/// (ParentDir) is included in neither the count nor the size.
///
/// The status bar calls this every time the selection changes, so it folds over the references
/// as they are without cloning the `FileItem`. The caller (the view) can pass the references on
/// the model as they are.
pub fn summarize_selection<'a>(items: impl Iterator<Item = &'a FileItem>) -> SelectionSummary {
    let mut s = SelectionSummary::default();
    for item in items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        s.count += 1;
        if !item.is_dir() {
            s.size = s.size.saturating_add(item.size);
            s.has_file = true;
        }
    }
    s
}

/// Formats a byte count into a human-readable string (shared by the selection size and disk
/// capacity of the status bar and the meta line of the preview, #680). Base 1024 with
/// B/KB/MB/GB/TB; only B is an integer, and the others have one decimal place.
pub fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Builds the one "speed / time remaining" line shown in the progress dialog (#904).
///
/// A job whose remaining byte count is unknown (such as a multi-item cross-FS transfer) shows
/// only the speed.
pub fn format_transfer_rate(rate: &TransferRate) -> String {
    let speed = crate::fl!("progress-speed", size = format_size(speed_bytes(rate)));
    match rate.eta {
        Some(eta) => {
            let eta = crate::fl!("progress-eta", time = format_duration(eta));
            crate::fl!("progress-rate-line", speed = speed, eta = eta)
        }
        None => speed,
    }
}

/// Reduces the speed to an integer of bytes per second. NaN / negative / infinite values are
/// treated as 0 (`as u64` turns NaN into 0 and saturates out-of-range values, but the intent is
/// made explicit).
pub fn speed_bytes(rate: &TransferRate) -> u64 {
    if rate.bytes_per_sec.is_finite() && rate.bytes_per_sec > 0.0 {
        rate.bytes_per_sec as u64
    } else {
        0
    }
}

/// The breakdown of the time remaining after rounding for display (#904). Which catalog key to
/// look up is also decided by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationParts {
    Seconds(u64),
    Minutes(u64),
    MinutesSeconds(u64, u64),
    HoursMinutes(u64, u64),
}

/// Rounds the time remaining to a granularity for display (#904).
///
/// **Seconds are rounded up in steps of 5 seconds.** The estimate from a moving average has no
/// more precision than that, and a display that decreases one second at a time is hard to follow
/// by eye. 0 seconds is never shown (the lower limit is 5 seconds).
///
/// The point is to **decide the unit after rounding**. If the unit were decided first, when the
/// rounding reaches exactly the next unit, "about 60 seconds", "3 minutes 60 seconds" and "about
/// 60 minutes" would come out.
pub fn duration_parts(remaining: std::time::Duration) -> DurationParts {
    let total = (remaining.as_secs_f64().ceil() as u64).div_ceil(5).max(1) * 5;
    if total < 60 {
        return DurationParts::Seconds(total);
    }
    if total < 3600 {
        let minutes = total / 60;
        return match total % 60 {
            0 => DurationParts::Minutes(minutes),
            secs => DurationParts::MinutesSeconds(minutes, secs),
        };
    }
    DurationParts::HoursMinutes(total / 3600, (total % 3600) / 60)
}

/// Formats the time remaining for display (#904). The rounding rule is held by
/// [`duration_parts`].
pub fn format_duration(remaining: std::time::Duration) -> String {
    match duration_parts(remaining) {
        DurationParts::Seconds(s) => crate::fl!("duration-seconds", seconds = s),
        DurationParts::Minutes(m) => crate::fl!("duration-minutes", minutes = m),
        DurationParts::MinutesSeconds(m, s) => {
            crate::fl!("duration-minutes-seconds", minutes = m, seconds = s)
        }
        DurationParts::HoursMinutes(h, m) => {
            crate::fl!("duration-hours-minutes", hours = h, minutes = m)
        }
    }
}

/// If this is a local disk path whose free / total capacity can be queried with
/// `GetDiskFreeSpaceExW`, returns that physical path (the drive free space display of the status
/// bar, #680).
///
/// Only paths under a drive letter (`C:\...`, [`std::path::Prefix::Disk`] / `VerbatimDisk`) are
/// targets. UNC (`\\server\share`), cloud, archive-internal and pseudo file system sections give
/// `None` (`as_physical_path` returns `Some` only for `Physical`, so together with the Disk
/// prefix check non-disks are rejected).
pub fn local_disk_query_path(vpath: &VirtualPath) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let path = vpath.as_physical_path()?;
    match path.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            Some(path.clone())
        }
        _ => None,
    }
}

/// Queries `(free, total)` bytes with `GetDiskFreeSpaceExW` (#680 / #881). `None` on failure.
/// The free amount uses the amount that can be allocated to the caller (reflecting quotas).
///
/// The single source of the status bar (#680) and the drive bar (#881). **It is a synchronous
/// call, so do not call it directly from the UI thread** — on a slow drive it does not return
/// for seconds (go through [`spawn_disk_free_total`]). It also does not poll continuously; it is
/// triggered **only at milestones** such as navigation, opening the drop-down and the start of a
/// hover. A query that may involve unready media or a disconnected network drive is wrapped in
/// [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// (without wrapping, a "Please insert a disk" dialog appears / it blocks for a long time).
pub fn disk_free_total(path: &std::path::Path) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    // The query target is **the current path itself**, not rounded to the drive root, so when a
    // folder beyond `MAX_PATH` (260) is open, a long path arrives here. Measured: for a real
    // 300-character directory, the ordinary form gives `ERROR_PATH_NOT_FOUND` and the `\\?\`
    // form succeeds (#1327). On failure the capacity display silently disappears. A folder with
    // an abnormal name causes the same symptom, so it goes through `existing_item_wide` (#1719).
    let wide = crate::infrastructure::win32_path::existing_item_wide(path);
    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_to_caller),
            Some(&mut total),
            None,
        )
        .ok()?;
    }
    Some((free_to_caller, total))
}

/// Calls [`disk_free_total`] on a background thread and passes the result to `on_done` (#881 /
/// #1192). `false` if the thread could not be started (`on_done` is not called).
///
/// Used by the status bar. The thread itself is started by [`spawn_disk_probe`].
pub fn spawn_disk_free_total(
    path: PathBuf,
    on_done: impl FnOnce(Option<(u64, u64)>) + Send + 'static,
) -> bool {
    spawn_disk_probe(move || disk_free_total(&path), on_done)
}

/// Runs `query`, which touches a drive, on a background thread and passes the result to
/// `on_done`. `false` if the thread could not be started (`on_done` is not called).
///
/// **The only entry for querying disk capacity from the UI thread.** `GetDiskFreeSpaceExW` is
/// not necessarily fast; on a real mapped network drive it was measured at 5,841ms when
/// connected and cold (1ms when warm, 0ms for a local fixed disk). Calling it synchronously
/// freezes the app for that time, so both the drive bar (#881, which also asks for the file
/// system name, #3378) and the status bar (#1192, through [`spawn_disk_free_total`]) go through
/// here.
///
/// This function takes on 3 promises in one place:
///
/// - It wraps in
///   [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors).
///   Without wrapping, a "Please insert a disk" dialog appears for unready media, and for a
///   disconnected network drive it does not return for tens of seconds. The error mode is a
///   **per-thread** setting, so wrapping at the caller has no effect — it must be wrapped inside
///   the worker.
/// - It uses `thread::Builder`. `thread::spawn` panics if creation fails, so on a route called
///   from the UI thread (wnd_proc) the whole process would go down.
/// - The cut-off is left to the caller. This does not wait (whether to wait depends on the
///   caller's context, and only the drop-down waits, with a budget).
pub fn spawn_disk_probe<T>(
    query: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(T) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("nf-disk-probe".to_string())
        .spawn(move || {
            let probed =
                crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(query);
            on_done(probed);
        })
        .is_ok()
}

/// The three values of whether a path exists (#1198), and its `GetFileAttributesW` probe.
///
/// The definition is on the
/// [`infrastructure::local_filesystem::query`](crate::infrastructure::local_filesystem::query)
/// side (moved there in #2140). `LocalFileSystem::try_exists` uses the same dispatch, so the
/// body is placed over there so as not to create an infrastructure → presentation dependency,
/// and only the name is left here.
pub use crate::infrastructure::local_filesystem::query::{PathPresence, path_presence};

/// Dispatches a failure of a file system call to [`PathPresence`] (#1310).
///
/// The cloud / connection file system version of
/// [`presence_from_error`](crate::infrastructure::local_filesystem::query::presence_from_error).
/// Whereas that one looks at Win32 failure codes, this one looks at the variants of
/// [`AppError`]. The weight of the decision (`Missing` leads to an action that cannot be taken
/// back) and the way it falls to the safe side are the same, and it gives `Missing` **only when
/// it is certain that it does not exist**.
///
/// `Missing` is only [`AppError::PathNotFound`]. Each FS lowers the cloud's "does not exist" to
/// this variant from HTTP 404 or the SFTP `NoSuchFile`, and this takes that assertion as it is
/// (the dispatch is not scattered per FS).
///
/// Everything else is `Unknown` = **the existing side**. In particular
/// [`AppError::Unauthorized`] / [`AppError::AuthenticationError`] are the typical "it exists but
/// just cannot be seen", and being thrown out of the displayed folder the moment authentication
/// lapses would be a problem. A communication cut (`Io` / the error strings of each service) is
/// the same.
pub fn presence_from_app_error(err: &crate::domain::error::AppError) -> PathPresence {
    use crate::domain::error::AppError;
    // The wrapper "it was grabbed without going through resolution" (#1802) is a description of
    // the target, not a reason. If it is not stripped before dispatching, the same failure turns
    // into "undeterminable" only when it comes via a tab.
    match err.root_cause() {
        AppError::PathNotFound(_) => PathPresence::Missing,
        _ => PathPresence::Unknown,
    }
}

/// Whether `path` exists as far as `fs` is concerned (#1310). The file system version of
/// [`path_presence`].
///
/// The decision is delegated to
/// [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists) (#2164). The
/// rule that decides "certainly does not exist" — only `PathNotFound` becomes `Ok(false)`, and
/// a communication cut or lapsed authentication is raised as `Err` — was consolidated into the
/// `try_exists` of each FS in #2139, and if the failure of `get_item` were dispatched again here,
/// there would be two copies of the same rule (every time a discrimination such as Dropbox's 409
/// `path/not_found` or the FTP 550 idiom is added, whether it also takes effect in the other
/// would have to be counted separately). `Ok(false)` is `Missing`, and `Err` is dispatched with
/// [`presence_from_app_error`] (including the `Unresolved` stripping, `Missing` is only
/// `PathNotFound`).
///
/// Unlike `get_item`, the answer is that of the base folder for `search://`, of the tag
/// definition for `tag://{id}`, and of the `exists` of the provider inside an archive — each
/// measures real existence, not "that location itself always exists".
///
/// **Do not call it from the UI thread, because it involves a network round trip.** The
/// `try_exists` of a cloud FS becomes synchronous HTTP through `block_on_async` (the very
/// forbidden move that was eliminated in #1198 / #1206).
pub fn fs_path_presence(
    fs: &dyn crate::domain::file_system::FileSystem,
    path: &crate::domain::virtual_path::VirtualPath,
) -> PathPresence {
    match fs.try_exists(&path.fs_boundary_path()) {
        Ok(true) => PathPresence::Present,
        Ok(false) => PathPresence::Missing,
        Err(e) => presence_from_app_error(&e),
    }
}

/// Whether [`path_presence`] returns `Present`. `Unknown` (undeterminable) is also treated as
/// the existing side.
///
/// For uses other than "fold if it has vanished" — such as the cut-off of restored paths at
/// startup — use this.
pub fn path_probably_exists(path: &std::path::Path) -> bool {
    !path_presence(path).is_missing()
}

/// Formats `(free, total)` into the "Free 120.5 GB / 465.8 GB" form (#680 / #881).
///
/// The single source for sharing the wording between the disk segment of the status bar and the
/// drive bar (drop-down items and tooltips).
pub fn format_disk_free_total(free: u64, total: u64) -> String {
    crate::fl!(
        "status-disk",
        free = format_size(free),
        total = format_size(total)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::SearchQuery;
    use std::path::PathBuf;

    #[test]
    fn duration_parts_rounds_seconds_up_to_five() {
        use std::time::Duration;
        // Round up in steps of 5 seconds to avoid a display that decreases one second at a time.
        // 0 seconds is never shown.
        assert_eq!(
            duration_parts(Duration::from_millis(1)),
            DurationParts::Seconds(5)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(5)),
            DurationParts::Seconds(5)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(6)),
            DurationParts::Seconds(10)
        );
        // 59 seconds rounds up to 60, but it is moved to the minutes notation rather than "about
        // 60 seconds".
        assert_eq!(
            duration_parts(Duration::from_secs(59)),
            DurationParts::Minutes(1)
        );
    }

    #[test]
    fn duration_parts_carries_rounded_seconds_into_minutes() {
        use std::time::Duration;
        // Never show "3 minutes 60 seconds". 58 seconds rounds up to 60, so carry 1 minute.
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60 + 58)),
            DurationParts::Minutes(4)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60)),
            DurationParts::Minutes(3)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3 * 60 + 11)),
            DurationParts::MinutesSeconds(3, 15)
        );
    }

    #[test]
    fn duration_parts_switches_to_hours_at_one_hour() {
        use std::time::Duration;
        // 3599 seconds rounds up to 3600, so it becomes the hours notation rather than "about 60
        // minutes".
        assert_eq!(
            duration_parts(Duration::from_secs(3599)),
            DurationParts::HoursMinutes(1, 0)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(3600)),
            DurationParts::HoursMinutes(1, 0)
        );
        assert_eq!(
            duration_parts(Duration::from_secs(2 * 3600 + 25 * 60 + 40)),
            DurationParts::HoursMinutes(2, 25)
        );
    }

    #[test]
    fn speed_bytes_rejects_non_finite_and_negative() {
        // The ETA at speed 0 is dropped on the estimator side, but the display side also does not
        // let NaN/∞ through.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
            let rate = TransferRate {
                bytes_per_sec: bad,
                eta: None,
            };
            assert_eq!(speed_bytes(&rate), 0, "{bad}");
        }
        let rate = TransferRate {
            bytes_per_sec: 1536.7,
            eta: None,
        };
        assert_eq!(speed_bytes(&rate), 1536);
    }

    /// The dispatch on the cloud / connection file system side (#1310). `Missing` is only
    /// [`AppError::PathNotFound`] = only when each FS asserts "certainly does not exist".
    #[test]
    fn presence_from_app_error_reports_missing_only_for_path_not_found() {
        use crate::domain::error::AppError;
        assert_eq!(
            presence_from_app_error(&AppError::PathNotFound("gdrive://id3".into())),
            PathPresence::Missing
        );
    }

    /// Lapsed authentication, a communication cut and errors on the service side are **the
    /// existing side**. If these fall to `Missing`, the moment a token expires or the signal
    /// drops, the user is thrown out of the displayed folder on their own.
    #[test]
    fn presence_from_app_error_keeps_auth_and_network_failures_unknown() {
        use crate::domain::error::AppError;
        let errors = [
            AppError::Unauthorized,
            AppError::AuthenticationError("expired".into()),
            AppError::AuthorizationScopeInsufficient("Google Drive".into()),
            AppError::GoogleDriveError("get_drive_file: HTTP 500".into()),
            AppError::DropboxError("timed out".into()),
            AppError::Io(std::io::Error::other("connection reset")),
            AppError::PermissionDenied("gdrive://id3".into()),
            AppError::DeviceStorageUnavailable("Phone".into()),
        ];
        for e in &errors {
            assert_eq!(presence_from_app_error(e), PathPresence::Unknown, "{e:?}");
            assert!(!presence_from_app_error(e).is_missing(), "{e:?}");
        }
    }

    /// The wrapper "it was grabbed without going through resolution" (#1802) is a description of
    /// the target, not a reason. If it is not stripped before dispatching, **the same failure
    /// goes to a different branch only when it comes via a tab** — both can happen: the side
    /// where `PathNotFound` turns into "undeterminable" and the fallback to an ancestor stops
    /// working, and the side where not being signed in turns into "vanished" and the user is
    /// thrown out of the displayed folder.
    #[test]
    fn presence_from_app_error_looks_through_the_unresolved_wrapper() {
        use crate::domain::error::AppError;
        use std::sync::Arc;

        assert_eq!(
            presence_from_app_error(&AppError::Unresolved(Arc::new(AppError::PathNotFound(
                "gdrive://id3".into()
            )))),
            PathPresence::Missing
        );
        assert_eq!(
            presence_from_app_error(&AppError::Unresolved(Arc::new(AppError::DropboxError(
                "Dropbox is not configured or not logged in".into()
            )))),
            PathPresence::Unknown
        );
    }

    /// The smallest FS whose `try_exists` and `get_item` answers can be swapped separately
    /// (#2164). It has both in order to pin down that only one of them is looked at.
    struct SplitFs {
        try_exists: fn() -> Result<bool, crate::domain::error::AppError>,
        get_item: fn() -> Result<FileItem, crate::domain::error::AppError>,
    }
    impl crate::domain::file_system::FileSystem for SplitFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn crate::domain::file_system::ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), crate::domain::error::AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &std::path::Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &std::path::Path) -> Result<bool, crate::domain::error::AppError> {
            (self.try_exists)()
        }
        fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
            Ok(vec![])
        }
        fn get_item(
            &self,
            _: &std::path::Path,
        ) -> Result<FileItem, crate::domain::error::AppError> {
            (self.get_item)()
        }
    }

    fn some_item() -> Result<FileItem, crate::domain::error::AppError> {
        Ok(FileItem::new(
            "x".to_string(),
            PathBuf::from("x"),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }

    /// The decision is the answer of `try_exists`, not the success or failure of `get_item`
    /// (#2164). The `get_item` of `search://` succeeds unconditionally, and a missing entry
    /// inside an archive becomes an `ArchiveError` — a mutation that reverts to looking at
    /// `get_item` makes the former `Present` and the latter `Unknown`, and fails here.
    #[test]
    fn fs_path_presence_follows_try_exists_not_get_item() {
        use crate::domain::error::AppError;
        let path = VirtualPath::from_string("gdrive://root/gone");

        let item_ok_but_gone = SplitFs {
            try_exists: || Ok(false),
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&item_ok_but_gone, &path),
            PathPresence::Missing
        );

        let item_fails_but_present = SplitFs {
            try_exists: || Ok(true),
            get_item: || Err(AppError::ArchiveError("Path not found in archive".into())),
        };
        assert_eq!(
            fs_path_presence(&item_fails_but_present, &path),
            PathPresence::Present
        );
    }

    /// An `Err` of `try_exists` is "unknown" = the existing side (#2164). It fails on both a
    /// mutation that folds `Err` into `Missing` and a mutation that reverts to `exists()` (the
    /// compatibility form that folds `Err` into `false`).
    #[test]
    fn fs_path_presence_keeps_try_exists_failures_unknown() {
        use crate::domain::error::AppError;
        let path = VirtualPath::from_string("gdrive://root/gone");
        let failures: [fn() -> Result<bool, AppError>; 4] = [
            || Err(AppError::Io(std::io::Error::from_raw_os_error(59))),
            || Err(AppError::Unauthorized),
            || Err(AppError::DropboxError("timed out".into())),
            || Err(AppError::ArchiveError("read failed".into())),
        ];
        for try_exists in failures {
            let fs = SplitFs {
                try_exists,
                get_item: some_item,
            };
            let presence = fs_path_presence(&fs, &path);
            assert_eq!(presence, PathPresence::Unknown, "{:?}", try_exists());
            assert!(!presence.is_missing(), "{:?}", try_exists());
        }
    }

    /// The wrapper that `try_exists` returns as an `Err` together with the reason
    /// (`UnresolvedFileSystem`, #2163) is also stripped and dispatched, the same as
    /// `presence_from_app_error` (#1802). A mutation that drops the stripping fails in the first
    /// half (the one derived from `PathNotFound` turns into `Unknown`).
    #[test]
    fn fs_path_presence_looks_through_the_unresolved_wrapper() {
        use crate::domain::error::AppError;
        use std::sync::Arc;
        let path = VirtualPath::from_string("gdrive://root/gone");

        let gone_behind_wrapper = SplitFs {
            try_exists: || {
                Err(AppError::Unresolved(Arc::new(AppError::PathNotFound(
                    "gdrive://id3".into(),
                ))))
            },
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&gone_behind_wrapper, &path),
            PathPresence::Missing
        );

        let logged_out_behind_wrapper = SplitFs {
            try_exists: || {
                Err(AppError::Unresolved(Arc::new(AppError::DropboxError(
                    "Dropbox is not configured or not logged in".into(),
                ))))
            },
            get_item: some_item,
        };
        assert_eq!(
            fs_path_presence(&logged_out_behind_wrapper, &path),
            PathPresence::Unknown
        );
    }

    /// A real folder beyond `MAX_PATH` (260) must not be misjudged as "vanished" (a PR#1204
    /// review finding).
    ///
    /// Passing it to `GetFileAttributesW` in the ordinary form returns `ERROR_PATH_NOT_FOUND` for
    /// a real 327-character directory (measured). That is a code that is dispatched to
    /// `Missing`, so it would be a regression where **the user is thrown to an ancestor from a
    /// folder that is perfectly alive**.
    ///
    /// **This check is taken over by the environment.** On a machine with `LongPathsEnabled=1`,
    /// such as the development machine, it passes with the `longPathAware` of the manifest alone,
    /// so the gatekeeper of the conversion itself is placed in
    /// `win32_path::paths_longer_than_max_path_are_always_converted` (#1327).
    #[test]
    fn path_presence_handles_paths_longer_than_max_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut deep = tmp.path().to_path_buf();
        let seg = "s".repeat(40);
        // One level at a time, each step is within MAX_PATH, so the ordinary API can create it.
        while deep.to_string_lossy().len() < 320 {
            deep.push(&seg);
            std::fs::create_dir(&deep).expect("create_dir");
        }
        assert!(
            deep.to_string_lossy().len() > 260,
            "premise: beyond MAX_PATH"
        );

        assert_eq!(path_presence(&deep), PathPresence::Present);
        assert!(path_probably_exists(&deep));

        // Even at the same length, something that does not exist stays Missing (the conversion
        // has not made the decision lenient).
        let gone = deep.join("no-such-child");
        assert_eq!(path_presence(&gone), PathPresence::Missing);
    }

    /// Capacity can be queried even while a folder beyond `MAX_PATH` is open (#1327).
    ///
    /// The query target is **the current path itself**, not rounded to the drive root, so merely
    /// moving into a deep folder brings a long path here. In measurement the ordinary form
    /// returns `ERROR_PATH_NOT_FOUND`, and the failure is `None` = **the capacity display of the
    /// status bar silently disappears** (no error is shown).
    #[test]
    fn disk_free_total_answers_for_paths_longer_than_max_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let deep = crate::tests::long_paths::deep_dir(tmp.path());

        let deep_answer = disk_free_total(&deep);
        assert!(
            deep_answer.is_some(),
            "capacity can be queried for a long folder"
        );
        // It is the same volume, so the total capacity matches the shallow path (it is not
        // measuring something else).
        let shallow_answer =
            disk_free_total(tmp.path()).expect("a shallow path answers as it always did");
        assert_eq!(
            deep_answer.expect("deep").1,
            shallow_answer.1,
            "the total capacity of the same volume must match"
        );
    }

    #[test]
    fn path_presence_reports_real_paths() {
        // A real local directory is Present, and an obviously non-existent name is Missing.
        let tmp = std::env::temp_dir();
        assert_eq!(path_presence(&tmp), PathPresence::Present);
        assert!(path_probably_exists(&tmp));

        let missing = tmp.join("nextfiler-1198-does-not-exist");
        assert_eq!(path_presence(&missing), PathPresence::Missing);
        assert!(!path_probably_exists(&missing));
    }

    #[test]
    fn test_supports_apply_view_props_allows_real_directories() {
        // A real local folder, UNC and a real cloud folder are targets.
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"C:\Users\foo\Documents")
        )));
        assert!(supports_apply_view_props(&VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("abc".into(), "Folder".into())
            ],
        }));
    }

    /// A section pseudo root is not a target because SectionRootFileSystem can enumerate only the
    /// root and the scan breaks down (#485 review P1). The decision is registry-driven, so this
    /// sweeps **all registered sections** to confirm that none is missed (when `wsl://` was added
    /// in #658, an omission would not have been noticed if they had stayed individually
    /// enumerated).
    #[test]
    fn test_supports_apply_view_props_rejects_section_roots() {
        let sections = crate::application::navigator::section_specs();
        assert!(!sections.is_empty(), "no section is registered");
        for spec in sections {
            assert!(
                !supports_apply_view_props(&VirtualPath::from_physical(PathBuf::from(
                    spec.root_path
                ))),
                "section root={}",
                spec.root_path
            );
        }
    }

    /// The **real entity** of WSL (`\\wsl.localhost\Ubuntu`) is a real UNC directory, so it is
    /// included as a target. This confirms that the decision that rejects the section header
    /// `wsl://` does not drag in the real paths under it (#658).
    #[test]
    fn test_supports_apply_view_props_allows_wsl_distribution_paths() {
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"\\wsl.localhost\Ubuntu")
        )));
        assert!(supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\user")
        )));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_synthetic_roots() {
        // A synthetic root (a pseudo file system whose children switch to a real FS) is also not a
        // target (raised again in #485 review P1). OneDriveRootFileSystem /
        // SharePointRootFileSystem make everything except root/site a PathNotFound, so starting
        // from it stops the scan right below and replaces the real drives / libraries wholesale.
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH)
        )));
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH)
        )));
        // The sharepoint-site://{site_url} site node (prefix match).
        let site = format!(
            "{}https://contoso.sharepoint.com/sites/Team",
            crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX
        );
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(site)
        )));
        // The OneDrive sign-in placeholder.
        assert!(!supports_apply_view_props(&VirtualPath::from_physical(
            PathBuf::from(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_PERSONAL_PATH)
        )));
    }

    // ─── Selection summary (#680) ───────────────────────────────────────────

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn folder_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn parent_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// The size sums files only, and a folder is counted in the count but does not affect the
    /// size.
    #[test]
    fn test_summarize_selection_sums_files_only() {
        let items = [
            file_item("a.txt", 100),
            folder_item("dir"),
            file_item("b.bin", 924),
        ];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 3, "folders are counted in the selection total");
        assert_eq!(
            sel.size, 1024,
            "only file sizes are summed; folders add nothing"
        );
        assert!(sel.has_file);
    }

    /// A selection of only folders gives `has_file=false` (falls to the side that does not show
    /// the size).
    #[test]
    fn test_summarize_selection_folders_only_reports_no_file() {
        let items = [folder_item("a"), folder_item("b")];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 2);
        assert_eq!(sel.size, 0);
        assert!(!sel.has_file);
    }

    /// `..` (ParentDir) is included in neither the count nor the size.
    #[test]
    fn test_summarize_selection_excludes_parent_dir() {
        let items = [parent_item(), file_item("a.txt", 10)];
        let sel = summarize_selection(items.iter());
        assert_eq!(sel.count, 1);
        assert_eq!(sel.size, 10);
    }

    /// No selection gives an empty summary (falls to the side that does not show the segment).
    #[test]
    fn test_summarize_selection_empty() {
        let sel = summarize_selection([].iter());
        assert_eq!(sel, SelectionSummary::default());
    }

    #[test]
    fn test_format_size_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn test_local_disk_query_path_accepts_drive_letters() {
        // A path under a drive letter returns the physical path as it is (a target of the free
        // capacity query).
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(r"C:\Users\foo"))),
            Some(PathBuf::from(r"C:\Users\foo"))
        );
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(r"D:\"))),
            Some(PathBuf::from(r"D:\"))
        );
    }

    #[test]
    fn test_local_disk_query_path_rejects_unc_and_non_physical() {
        // UNC (\\server\share) is not a target of retrieval (acceptance criterion: not shown on
        // an unsupported FS).
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(
                r"\\server\share\dir"
            ))),
            None
        );
        // Cloud (non-Physical) is not a target.
        assert_eq!(
            local_disk_query_path(&VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            }),
            None
        );
        // A pseudo file system section header is Physical but has no drive letter, so it is not a
        // target.
        assert_eq!(
            local_disk_query_path(&VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH
            ))),
            None
        );
    }

    #[test]
    fn test_disk_free_total_reads_a_real_local_drive() {
        // `C:\` always exists on the development machine. The values
        // themselves depend on the environment, so only "it can be obtained" and the self-evident
        // invariants (total capacity > 0, free <= total capacity) are checked.
        let (free, total) = disk_free_total(std::path::Path::new("C:\\"))
            .expect("the capacity of C:\\ should be obtainable");
        assert!(total > 0, "total capacity is 0: free={free} total={total}");
        assert!(
            free <= total,
            "free exceeds the total capacity: free={free} total={total}"
        );
    }

    #[test]
    fn test_format_disk_free_total_interpolates_both_sizes() {
        crate::tests::i18n::init_i18n();

        // The word order and vocabulary change with the language of the runtime environment
        // (en/ja), so rather than the wording it checks that **both formatted sizes appear**.
        let text = format_disk_free_total(1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024);
        assert!(
            text.contains("1.0 GB"),
            "the free amount is missing: {text}"
        );
        assert!(
            text.contains("4.0 GB"),
            "the total capacity is missing: {text}"
        );
    }

    /// The "listing that is not a real folder" shared by sync, comparison marks and bulk
    /// application (#2289). The tests of `supports_apply_view_props` above look at the negation
    /// of this predicate, so here the forms they do not have — the tag aggregate and the real
    /// entities under it (a drive root, UNC) — and the representatives that newly take effect in
    /// sync and comparison (Pinned, the Recycle Bin) are also confirmed on this side, so that they
    /// remain even if the two predicates diverge in the future.
    #[test]
    fn test_is_non_folder_listing_covers_tag_views_but_not_real_children() {
        assert!(is_non_folder_listing(&VirtualPath::TagQuery {
            id: "red".to_string()
        }));
        assert!(is_non_folder_listing(&VirtualPath::from_string(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
        )));
        // The Recycle Bin is also on the refusing side for sync and comparison (a listing of items
        // whose original locations are scattered).
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()
        )));
        // A Shell that is not a file system (This PC, Control Panel) is refused, and a Shell that
        // resolves to a real folder (`shell:SendTo`) is accepted (#2298). It fails both on a form
        // that refuses every Shell and on a form that does not look at it.
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()
        )));
        assert!(is_non_folder_listing(&VirtualPath::Shell(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}".to_string()
        )));
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(send_to.is_shell());
        assert!(!is_non_folder_listing(&send_to));
        // A child of the "Drives" section (`C:\`) or a real folder is a real entity, not a
        // listing.
        assert!(!is_non_folder_listing(&VirtualPath::from_physical(
            PathBuf::from(r"C:\")
        )));
        assert!(!is_non_folder_listing(&VirtualPath::from_physical(
            PathBuf::from(r"\\server\share\dir")
        )));
    }

    #[test]
    fn test_supports_apply_view_props_rejects_search_and_recycle_bin() {
        // Search results (a temporary view) are not a target.
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\data"))),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!supports_apply_view_props(&search));
        // The Recycle Bin (the Shell's RecycleBin GUID) is not a target.
        let recycle = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        assert!(!supports_apply_view_props(&recycle));
    }

    /// Bulk application is not offered for This PC (whose children are real drives such as `C:\`
    /// and would scan all drives), and is offered for a Shell that resolves to a real folder
    /// (`shell:Personal`) (#2298).
    #[test]
    fn test_supports_apply_view_props_rejects_non_filesystem_shell_but_allows_real_shell_folders() {
        assert!(!supports_apply_view_props(&VirtualPath::Shell(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()
        )));
        assert!(supports_apply_view_props(&VirtualPath::from_string(
            "shell:Personal"
        )));
    }

    // ===== Row icons of section headers (#656 / #1318 / #1771) =====

    fn tag_root() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH,
        ))
    }

    fn cloud_root() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
        ))
    }

    /// Defines a red and a blue tag and returns a [`TagState`] with the color table of the light
    /// theme built.
    fn tag_state_with_red_and_blue() -> (
        crate::presentation::itemviews::tag_badges::TagState,
        crate::domain::tag::TagId,
        crate::domain::tag::TagId,
    ) {
        use crate::application::tag_manager::TagManager;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};

        let store = std::sync::Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        let state = TagState::new(store);
        state.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        (state, red, blue)
    }

    /// Tag rows bake **the same SVG in different colors**. Unless the form is "the same res_id
    /// and different colors", it ends up either holding SVGs for 7 colors or giving different
    /// tags the same picture (#1771).
    #[test]
    fn tag_rows_share_res_id_but_differ_in_tint() {
        let (tags, red, blue) = tag_state_with_red_and_blue();
        let a = section_listing_icon(&tag_root(), &format!("tag://{red}"), &tags)
            .expect("a tag row has an icon");
        let b = section_listing_icon(&tag_root(), &format!("tag://{blue}"), &tags)
            .expect("a tag row has an icon");
        assert_eq!(
            a.res_id,
            crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID
        );
        assert_eq!(
            a.res_id, b.res_id,
            "the price tag picture is shared as a single one"
        );
        assert!(a.tint.is_some() && b.tint.is_some());
        assert_ne!(a.tint, b.tint, "different tags are drawing the same color");
    }

    /// A cloud brand logo is **not flattened to a single color**. A path other than `tag://` has
    /// no color, so even through the same decision point no `tint` is attached.
    #[test]
    fn cloud_rows_have_no_tint() {
        let (tags, _red, _blue) = tag_state_with_red_and_blue();
        let icon = section_listing_icon(&cloud_root(), "gdrive://root", &tags)
            .expect("a cloud row has an icon");
        assert_eq!(icon.tint, None);
        assert_eq!(
            Some(icon.res_id),
            crate::application::navigator::service_svg_id("gdrive://root")
        );
    }

    /// A listing that is not a target (an ordinary folder) is `None` without even looking at the
    /// row.
    #[test]
    fn ordinary_listings_have_no_section_icon() {
        let (tags, red, _blue) = tag_state_with_red_and_blue();
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        assert_eq!(
            section_listing_icon(&current, &format!("tag://{red}"), &tags),
            None
        );
    }
}
