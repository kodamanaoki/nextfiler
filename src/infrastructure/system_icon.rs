//! Resolves the icon index of the system image list from the Win32 shell API.
//!
//! Returns the `iIcon` (the index into the system image list) of a file or virtual path by using
//! `SHGetFileInfoW` / `SHParseDisplayName`. It has no UI parts and only connects to OS functions,
//! so it is placed in infrastructure rather than presentation. The concrete implementation of
//! visible-range role resolution, [`DefaultRoleResolver`], also lives here as a Win32 backend that
//! implements the application's [`RoleResolver`] trait.

use crate::application::icon_tuning::IconTuning;
use crate::application::item_model::IconRef;
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileType, ItemSubkind};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_OVERLAYINDEX, SHGFI_PIDL,
    SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    SHParseDisplayName,
};
use windows::core::PCWSTR;

/// Splits `SHFILEINFOW::iIcon` when `SHGFI_OVERLAYINDEX` was given (#898).
///
/// The shell packs "the base icon index (low 24 bits)" and "the overlay index (high 8 bits)" into
/// one `iIcon`. `CUSTOM_ICON_BASE` (`1 << 24`) on the view side overlaps the high side, so it must
/// always be split here before being carried around.
fn split_overlay(raw: i32) -> IconRef {
    IconRef {
        index: raw & 0x00FF_FFFF,
        overlay: ((raw >> 24) & 0xFF) as u8,
    }
}

/// The `SHGetFileInfoW` flags for obtaining both the index and the overlay (#898).
///
/// **`SHGFI_OVERLAYINDEX` does not work unless it is used together with `SHGFI_ICON`.** Measured
/// (2026-07-29, on a `.lnk`): with `SHGFI_SYSICONINDEX | SHGFI_OVERLAYINDEX` alone, `iIcon` was
/// `0x00000032` (overlay 0), but adding `SHGFI_ICON` gave `0x02000032` (overlay 2 = the link
/// arrow). The MSDN statement "requires that SHGFI_ICON be set as well" is correct.
///
/// As a cost a real `HICON` is also created, so the caller must always `DestroyIcon` it
/// ([`icon_ref_from`] does that). This acquisition runs in the role resolution job = a background
/// thread.
const ICON_QUERY_FLAGS: windows::Win32::UI::Shell::SHGFI_FLAGS =
    windows::Win32::UI::Shell::SHGFI_FLAGS(
        SHGFI_SYSICONINDEX.0 | SHGFI_SMALLICON.0 | SHGFI_OVERLAYINDEX.0 | SHGFI_ICON.0,
    );

/// Builds an [`IconRef`] from a `SHFILEINFOW` filled with [`ICON_QUERY_FLAGS`], and releases the
/// byproduct `HICON`. If `hIcon` were not discarded, an icon handle would leak on every role
/// resolution.
unsafe fn icon_ref_from(shfi: &SHFILEINFOW) -> IconRef {
    if !shfi.hIcon.is_invalid() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(shfi.hIcon);
        }
    }
    split_overlay(shfi.iIcon)
}

/// Acquires an icon when no real file exists, as with a cloud file system (SharePoint/OneDrive).
///
/// With the `SHGFI_USEFILEATTRIBUTES` flag, it returns the index into the system image list from
/// only the file name's extension and the file attributes, without accessing the file system.
/// The real entity is not looked at, so a shell overlay (#898) cannot be attached, and
/// `SHGFI_OVERLAYINDEX` is not given either.
pub fn get_file_icon_index_virtual(file_type: &FileType, name: &str) -> i32 {
    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;

        let (path_hstring, attr) = if file_type.is_dir() {
            (
                windows::core::HSTRING::from("folder"),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_DIRECTORY.0),
            )
        } else {
            (
                windows::core::HSTRING::from(name),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            )
        };

        SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            attr,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );

        shfi.iIcon
    }
}

/// The provisional icon (folder/file) right after listing. It is used from `pane_controller` /
/// `tree_controller` as a placeholder until visible-range role resolution completes.
/// `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` is called only once at startup and the result is kept.
pub fn placeholder_icon_index(file_type: &FileType) -> i32 {
    use std::sync::OnceLock;
    static FOLDER: OnceLock<i32> = OnceLock::new();
    static FILE: OnceLock<i32> = OnceLock::new();
    if file_type.is_dir() {
        *FOLDER.get_or_init(|| get_file_icon_index_virtual(&FileType::Directory, ""))
    } else {
        *FILE.get_or_init(|| get_file_icon_index_virtual(&FileType::File, ""))
    }
}

/// A file name whose extension no handler registers: the reference for "the generic file icon"
/// in [`extension_has_own_icon`].
const UNREGISTERED_PROBE_NAME: &str = "x.nextfiler-unregistered-probe";

/// Whether `ext` (with the leading dot, e.g. `".gdoc"`) has an icon of its own on this machine.
///
/// An unregistered extension answers with the generic file icon, so "differs from an extension
/// that no handler registers" means a handler (e.g. Drive for desktop) registered one. #3067 uses
/// the same detection to take over when Drive for desktop is absent. The answer is cached per
/// extension for the process lifetime: one `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` per
/// extension, touching no file — so installing or removing Drive for desktop while the app runs
/// is picked up only after a restart.
pub fn extension_has_own_icon(ext: &'static str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<&'static str, bool>>> = OnceLock::new();
    // Debug builds can pretend Drive for desktop is absent, to see the Drive API icons of #3067
    // on a machine that has it (its registration cannot be undone without touching HKLM).
    #[cfg(debug_assertions)]
    if std::env::var_os("NEXTFILER_DEBUG_GOOGLE_ICONS_UNREGISTERED").is_some() {
        return false;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&known) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(ext) {
        return known;
    }
    // The reference is an extension nothing registers. Not `placeholder_icon_index`: the empty
    // name resolves to a different icon (measured: 79 vs the generic 0). Not an extension-less
    // name either: a machine that associates `HKCR\.` with an icon would answer differently for
    // it, and every Google extension would then read as registered.
    let own = get_file_icon_index_virtual(&FileType::File, &format!("x{ext}"))
        != get_file_icon_index_virtual(&FileType::File, UNREGISTERED_PROBE_NAME);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ext, own);
    own
}

/// The pure core of [`icon_lookup_name`]: appends the Google-native extension only when
/// `registered` says it has its own icon, otherwise the name is passed unchanged (so the display
/// does not change without Drive for desktop).
pub fn icon_lookup_name_with<'a>(
    name: &'a str,
    subkind: Option<ItemSubkind>,
    registered: impl Fn(&'static str) -> bool,
) -> std::borrow::Cow<'a, str> {
    match subkind.and_then(ItemSubkind::google_icon_extension) {
        Some(ext) if registered(ext) => std::borrow::Cow::Owned(format!("{name}{ext}")),
        _ => std::borrow::Cow::Borrowed(name),
    }
}

/// The name handed to the icon lookup for an item (#3066). Only the lookup string changes; display,
/// export and copy names are untouched.
pub fn icon_lookup_name(name: &str, subkind: Option<ItemSubkind>) -> std::borrow::Cow<'_, str> {
    icon_lookup_name_with(name, subkind, extension_has_own_icon)
}

/// Acquires the icon reference of an existing path. `SHGFI_OVERLAYINDEX` is specified as well, to
/// also take out the index of the overlay the shell attaches (the shortcut arrow, a sync state
/// badge, etc.) (#898).
///
/// **It is not exposed outside the module (#1374).** Passing a real path to the shell = the only
/// entry point that can take seconds over a network, so callers from outside must call
/// [`resolve_icon`], which always goes through the tuning decision. If it were made `pub` again,
/// each time an acquisition route is added, routes where "the simplified mode does not take effect"
/// would silently increase (a guard per entry point recurs when an entry point is added, #1274).
fn get_file_icon(path: &Path) -> IconRef {
    let (_, shfi) = shell_file_info(path, FILE_FLAGS_AND_ATTRIBUTES(0), ICON_QUERY_FLAGS);
    // SAFETY: `shfi` was filled by `SHGetFileInfoW` with `ICON_QUERY_FLAGS`.
    unsafe { icon_ref_from(&shfi) }
}

/// How `SHGetFileInfoW` is given the target: as a path string or as a PIDL.
#[derive(Debug, PartialEq, Eq)]
enum IconQueryRoute {
    Pidl,
    Path,
}

/// Decides the route of [`shell_file_info`] (#3064).
///
/// A shell parsing name (`::{GUID}`) has no file system entity, so it always takes the PIDL. The
/// real path of a registered Cloud Files sync root also takes the PIDL: measured, the path route
/// returns the generic folder icon when the root has no desktop.ini (Nutstore, Box), while the PIDL
/// route returns the registered app icon. Subfolders of a root and every other path were identical
/// on both routes and the PIDL route is slower, so they stay on the path route. The comparison is
/// case-insensitive and ignores a trailing separator; any other spelling of a root (a `\\?\`
/// prefix, `/` separators, an 8.3 short name) does not match and keeps the path route, i.e. the
/// generic folder icon as before. The callers pass the spelling the listing produced, which is
/// the one SyncRootManager registers.
fn icon_query_route(path_str: &str, sync_roots: &[PathBuf]) -> IconQueryRoute {
    if VirtualPath::is_shell_parsing_name(path_str) {
        return IconQueryRoute::Pidl;
    }
    let norm = |s: &str| s.trim_end_matches(['\\', '/']).to_lowercase();
    let target = norm(path_str);
    if !target.is_empty()
        && sync_roots
            .iter()
            .any(|root| norm(&root.to_string_lossy()) == target)
    {
        IconQueryRoute::Pidl
    } else {
        IconQueryRoute::Path
    }
}

/// How long the registered sync roots are kept before being read again.
const SYNC_ROOT_CACHE_TTL: Duration = Duration::from_secs(10);

/// The registered sync roots of SyncRootManager, cached for [`SYNC_ROOT_CACHE_TTL`] so the registry
/// is not walked on every icon fetch (#3064).
struct SyncRootCache {
    loaded: Option<(Instant, Vec<PathBuf>)>,
}

impl SyncRootCache {
    const fn new() -> Self {
        Self { loaded: None }
    }

    /// Returns the cached roots, calling `load` only when nothing is cached or the cache is at
    /// least the TTL old at `now`.
    fn get_with(&mut self, now: Instant, load: impl FnOnce() -> Vec<PathBuf>) -> &[PathBuf] {
        let fresh = matches!(&self.loaded,
            Some((at, _)) if now.saturating_duration_since(*at) < SYNC_ROOT_CACHE_TTL);
        if !fresh {
            self.loaded = Some((now, load()));
        }
        self.loaded
            .as_ref()
            .map_or(&[], |(_, roots)| roots.as_slice())
    }
}

/// Runs `f` on the current user's SyncRootManager roots, without copying them. Only this source:
/// the other detectors of `synced_folders_filesystem` do not ride on Cloud Files and were not
/// measured.
fn with_registered_sync_roots<R>(f: impl FnOnce(&[PathBuf]) -> R) -> R {
    static CACHE: Mutex<SyncRootCache> = Mutex::new(SyncRootCache::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    f(cache.get_with(
        Instant::now(),
        crate::infrastructure::synced_folders_filesystem::sync_manager_root_paths,
    ))
}

/// Calls `SHGetFileInfoW` for a real path or shell parsing name, through the route chosen by
/// [`icon_query_route`] (#3064). Returns the raw return value and the filled struct; the caller
/// owns any `hIcon` in it.
///
/// If the PIDL cannot be parsed, a sync root falls back to the path route and a `::{GUID}` returns
/// a failed (zeroed) result, as before.
///
/// **This is not a way around [`resolve_icon`] (#1374).** It does not consult the icon tuning, so
/// besides [`get_file_icon`] (reached only through [`resolve_icon`]) it is used only where the
/// caller has already kept network paths away from the shell: the tab icon (`get_tab_icon`, which
/// sends a network path to a generic icon first) and the preview's icon of a local file. Any new
/// icon fetch for list or tree rows goes through [`resolve_icon`].
pub(crate) fn shell_file_info(
    path: &Path,
    attrs: FILE_FLAGS_AND_ATTRIBUTES,
    flags: SHGFI_FLAGS,
) -> (usize, SHFILEINFOW) {
    let path_str = path.to_string_lossy().to_string();
    let path_hstring = windows::core::HSTRING::from(&path_str);
    let mut shfi = SHFILEINFOW::default();
    let size = std::mem::size_of::<SHFILEINFOW>() as u32;
    // A `::{GUID}` takes the PIDL whatever the roots are, so the registry is not looked at for it.
    let route = if VirtualPath::is_shell_parsing_name(&path_str) {
        IconQueryRoute::Pidl
    } else {
        with_registered_sync_roots(|roots| icon_query_route(&path_str, roots))
    };
    // SAFETY: the strings and the PIDL are valid for the duration of each call, and the PIDL is
    // freed with `CoTaskMemFree` after it.
    unsafe {
        if route == IconQueryRoute::Pidl {
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(path_hstring.as_ptr()), None, &mut pidl, 0, None).is_ok()
                && !pidl.is_null()
            {
                let result = SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    attrs,
                    Some(&mut shfi),
                    size,
                    SHGFI_PIDL | flags,
                );
                windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
                return (result, shfi);
            }
            if VirtualPath::is_shell_parsing_name(&path_str) {
                return (0, shfi);
            }
        }
        let result = SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            attrs,
            Some(&mut shfi),
            size,
            flags,
        );
        (result, shfi)
    }
}

/// Resolves one icon. **Every icon acquisition for list and tree rows goes through here** (#1374),
/// with one exception: the remote band of [`resolve_role_icon`] (#3067) takes the icon of a
/// Google-native kind from Drive's icon host instead. The tab and preview icons call
/// [`shell_file_info`] directly, having kept network paths away themselves.
///
/// `is_virtual` comes from the nature of the path: "a real path cannot / must not be passed to the
/// shell" (cloud URL, WSL share root, inside an archive; decided by [`resolves_as_virtual`]), and
/// `tuning` comes from the user's settings: "it is faster not to pass it". The former is
/// unconditional when true, and the latter is decided by [`IconTuning::simplifies`]. Either way it
/// falls to the same simplified icon ([`get_file_icon_index_virtual`]).
///
/// The time a normal acquisition took is passed to [`IconTuning::note_elapsed`] here. **It is
/// passed for calls from the UI thread too** — that one item has already been waited for, but the
/// **next one** on the same volume can be stopped (without waiting for the background worker to
/// learn).
///
/// [`resolves_as_virtual`]: crate::presentation::windows::window_state::roles_controller::resolves_as_virtual
pub fn resolve_icon(
    path: &Path,
    file_type: FileType,
    name: &str,
    is_virtual: bool,
    tuning: &IconTuning,
) -> IconRef {
    if is_virtual || tuning.simplifies(path, file_type, name) {
        return IconRef::plain(get_file_icon_index_virtual(&file_type, name));
    }
    let started = std::time::Instant::now();
    let icon = get_file_icon(path);
    tuning.note_elapsed(path, started.elapsed());
    icon
}

/// The icon of a resolution request ([`RoleItem`]) for [`RoleKind::Icon`]. The thumbnail
/// resolver's icon fallback stays on [`resolve_icon`]: the view discards an icon answering a
/// thumbnail request, so a fetch there would only hold the thumbnail lane.
///
/// A Google-native row whose extension no handler registers (`remote_icon_mime`, #3067) takes its
/// kind icon from Drive's icon host, which may fetch over the network once per kind. This runs on
/// the resolver's worker thread, never on the UI thread. When that icon cannot be had (offline, a
/// failed fetch), the row falls back to [`resolve_icon`], i.e. the generic icon as before.
pub fn resolve_role_icon(item: &RoleItem, tuning: &IconTuning) -> IconRef {
    resolve_role_icon_with(item, tuning, |mime| {
        crate::infrastructure::google_drive_icons::shared().slot_for_mime(mime)
    })
}

/// [`resolve_role_icon`] with the remote icon lookup passed in, so a test needs no network.
fn resolve_role_icon_with(
    item: &RoleItem,
    tuning: &IconTuning,
    remote_slot: impl FnOnce(&str) -> Option<u32>,
) -> IconRef {
    if let Some(slot) = item.remote_icon_mime.and_then(remote_slot) {
        return IconRef::remote(slot);
    }
    resolve_icon(
        &item.path,
        item.file_type,
        &item.name,
        item.is_virtual,
        tuning,
    )
}

/// The default [`RoleResolver`]. A Win32 backend that resolves the icon index using
/// `SHGetFileInfoW`. It is called from `RoleResolveJob`, and the notification to the UI thread goes
/// through another route (`RoleResolvedNotifier`). When `RoleKind::Thumbnail` etc. are added in the
/// future, they too will be implemented in this module as connections to the Win32/shell API
/// (consistent with the thumbnail foundation of #534).
///
/// The tuning of icon acquisition (#1374) is held by the resolver. Unlike per-view settings (the
/// icon size tier, #883) it is one for the whole app, so it may be carried here rather than in each
/// [`RoleItem`].
#[derive(Default)]
pub struct DefaultRoleResolver {
    tuning: IconTuning,
}

impl DefaultRoleResolver {
    pub fn new(tuning: IconTuning) -> Self {
        Self { tuning }
    }
}

impl RoleResolver for DefaultRoleResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        let icon = resolve_role_icon(item, &self.tuning);
        match kind {
            RoleKind::Icon => Ok(RoleValue::Icon(icon)),
            // The default resolver is dedicated to the icon index. Thumbnail generation is handled
            // by the Phase 2 `ThumbnailResolver` (`IShellItemImageFactory`), and submission chooses
            // the resolver by kind (#534). The thumbnail gate of #534 is OFF by default, so a
            // Thumbnail does not normally come here, but if one does arrive it falls back to the
            // icon.
            RoleKind::Thumbnail => Ok(RoleValue::Icon(icon)),
            // The cloud sync state (#1105) is handled by `SyncStatusResolver`. It does not come
            // here given the selection wiring, but if one does arrive it is returned as "no state"
            // rather than an icon (an unrelated value is not put in the column).
            RoleKind::SyncStatus => Ok(RoleValue::SyncStatus(None)),
            // The Zone.Identifier zone (#1373) is handled by `ZoneIdResolver`. It does not come
            // here given the selection wiring, but if one does arrive it is returned as "no state".
            RoleKind::ZoneId => Ok(RoleValue::ZoneId(None)),
            // The metadata (#1385) is handled by `MetadataResolver`. If it comes here, "no value".
            RoleKind::Metadata => Ok(RoleValue::Metadata(None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_query_route_uses_pidl_for_registered_sync_root() {
        let roots = [
            PathBuf::from(r"C:\Users\a\Nutstore\1"),
            PathBuf::from(r"C:\Users\a\Box"),
        ];
        for p in [
            r"C:\Users\a\Nutstore\1",
            r"c:\users\A\nutstore\1\",
            r"C:\Users\a\Box",
        ] {
            assert_eq!(icon_query_route(p, &roots), IconQueryRoute::Pidl, "{p}");
        }
        for p in [
            r"C:\Users\a\Nutstore\1\ABC",
            r"C:\Users\a\Nutstore",
            r"C:\Windows",
            r"C:\Users\a\Box2",
        ] {
            assert_eq!(icon_query_route(p, &roots), IconQueryRoute::Path, "{p}");
        }
    }

    #[test]
    fn icon_query_route_keeps_shell_parsing_name_on_pidl() {
        assert_eq!(
            icon_query_route("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", &[]),
            IconQueryRoute::Pidl
        );
    }

    #[test]
    fn sync_root_cache_reloads_only_after_ttl() {
        let mut cache = SyncRootCache::new();
        let t0 = Instant::now();
        let loads = std::cell::Cell::new(0);
        let get = |cache: &mut SyncRootCache, now: Instant| {
            cache
                .get_with(now, || {
                    loads.set(loads.get() + 1);
                    vec![PathBuf::from(r"C:\Box")]
                })
                .len()
        };
        assert_eq!(get(&mut cache, t0), 1);
        get(&mut cache, t0 + Duration::from_secs(1));
        assert_eq!(loads.get(), 1, "within the TTL the cache is reused");
        get(&mut cache, t0 + SYNC_ROOT_CACHE_TTL);
        assert_eq!(loads.get(), 2, "at the TTL the roots are read again");
    }

    /// The value the view uses as the marker of the custom (SVG) image list. If the raw `iIcon`
    /// were carried around without splitting, this value and overlay index 1 could not be told
    /// apart (#898).
    const CUSTOM_ICON_BASE: i32 = 1 << 24;

    #[test]
    fn icon_lookup_name_appends_only_registered_extension() {
        use crate::domain::google_export::{GoogleAppKind, GoogleNativeKind};
        let doc = Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document));
        let form = Some(ItemSubkind::GoogleApp(GoogleAppKind::Form));
        assert_eq!(icon_lookup_name_with("メモ", doc, |_| true), "メモ.gdoc");
        assert_eq!(
            icon_lookup_name_with("アンケート", form, |_| true),
            "アンケート.gform"
        );
        let unregistered = icon_lookup_name_with("photo.png", doc, |_| false);
        assert!(matches!(
            unregistered,
            std::borrow::Cow::Borrowed("photo.png")
        ));
        assert_eq!(
            icon_lookup_name_with("a", Some(ItemSubkind::Bookmark), |_| true),
            "a"
        );
        assert_eq!(icon_lookup_name_with("a", None, |_| true), "a");
    }

    fn role_item(remote_icon_mime: Option<&'static str>) -> RoleItem {
        RoleItem {
            index: 0,
            path: std::path::PathBuf::from("gdrive://DOC"),
            file_type: FileType::File,
            name: "memo".to_string(),
            is_virtual: true,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime,
        }
    }

    /// A row with a remote MIME takes the remote slot; when the slot cannot be had, or the row has
    /// no remote MIME (then the lookup must not even be asked), it falls back to the shell's icon.
    #[test]
    fn resolve_role_icon_uses_remote_slot_then_shell_fallback() {
        let tuning = IconTuning::default();
        let doc = "application/vnd.google-apps.document";
        let remote = resolve_role_icon_with(&role_item(Some(doc)), &tuning, |mime| {
            assert_eq!(mime, doc);
            Some(4)
        });
        assert_eq!(remote, IconRef::remote(4));

        let shell = IconRef::plain(get_file_icon_index_virtual(&FileType::File, "memo"));
        let failed = resolve_role_icon_with(&role_item(Some(doc)), &tuning, |_| None);
        assert_eq!(failed, shell);
        let plain = resolve_role_icon_with(&role_item(None), &tuning, |_| {
            panic!("a row without a remote MIME must not look one up")
        });
        assert_eq!(plain, shell);
    }

    #[test]
    fn extension_has_own_icon_tells_registered_from_unregistered() {
        assert!(!extension_has_own_icon(".zzqq9"));
        assert!(extension_has_own_icon(".txt"));
    }

    #[test]
    fn split_overlay_keeps_plain_index_untouched() {
        // With no overlay (the high 8 bits are 0), the index is kept as it is and overlay is 0.
        assert_eq!(split_overlay(0), IconRef::plain(0));
        assert_eq!(split_overlay(12), IconRef::plain(12));
        assert_eq!(split_overlay(0x00FF_FFFF), IconRef::plain(0x00FF_FFFF));
    }

    #[test]
    fn split_overlay_extracts_upper_eight_bits() {
        // An overlay such as the shortcut arrow comes back in the high 8 bits.
        assert_eq!(
            split_overlay(12 | (2 << 24)),
            IconRef {
                index: 12,
                overlay: 2
            }
        );
        // Overlay indexes are 1..=15, but it does not break even when the whole high 8 bits are
        // received.
        assert_eq!(
            split_overlay(7 | (15 << 24)),
            IconRef {
                index: 7,
                overlay: 15
            }
        );
    }

    #[test]
    fn split_overlay_disambiguates_custom_icon_base() {
        // With the raw `iIcon`, "overlay index 1" would have the same value as the custom icon
        // marker (`CUSTOM_ICON_BASE`), and drawing would pull from a different image list. The two
        // can be told apart only after splitting.
        let raw = CUSTOM_ICON_BASE; // = 0 | (1 << 24)
        assert_eq!(
            split_overlay(raw),
            IconRef {
                index: 0,
                overlay: 1
            }
        );
        assert!(split_overlay(raw).index < CUSTOM_ICON_BASE);
    }
}
