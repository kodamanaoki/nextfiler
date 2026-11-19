//! Generation of breadcrumb segments (#676) and of the items of the chevron flyout (#825).
//!
//! Lowers a `VirtualPath` into "a sequence of clickable hierarchy segments". The ordering of the
//! ancestors itself is decided by [`ancestor_chain`], which is shared with the tree view, and
//! this module sticks to the role of **giving them display labels**.
//!
//! Layer placement: label localization (`section_display_name` → Fluent i18n) is needed, so it
//! is placed in the presentation layer. The domain's [`VirtualPath::address_bar_path`] cannot
//! look up i18n and its section names are fixed in English, so it is not used on its own.

use crate::application::navigator::ancestor_chain;
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::FileItem;
use crate::domain::suspicious_name::display_safe;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::tag_aggregate_filesystem::tag_display_name;
use crate::presentation::utils::section_display_name;
use std::path::Path;

/// One segment of the breadcrumb.
#[derive(Debug, Clone, PartialEq)]
pub struct BreadcrumbSegment {
    /// The display label (already localized).
    pub label: String,
    /// The destination when clicked.
    pub target: VirtualPath,
}

/// Decides the display label of one segment.
///
/// The order of decision is "the fixed localized name of a section header → the friendly name of
/// a pseudo root → `file_name()` → `address_bar_path()`".
///
/// There are 2 reasons `file_name()` cannot be used on its own. Directly under a drive (`C:\`),
/// `PathBuf::file_name()` returns `None`, and for a pseudo root (`onedrive-root://`, etc.) an
/// internal representation such as `"onedrive-root:"` leaks. In both cases `address_bar_path()`
/// has the friendly name.
///
/// Bidirectional control characters are opened into the spelling `<U+202E>` (#1987). In the
/// breadcrumb the last segment is the very name of the folder you are in, and a name such as
/// `資料\u{202E}` would reverse even the arrangement inside the bar. The branches that go through
/// a localized name or `address_bar_path()` go through the same function — **once before a label
/// is shown on the screen, whatever route it was made through**, is the form that leaves no gap.
pub fn segment_label(segment: &VirtualPath) -> String {
    display_safe(&raw_segment_label(segment)).into_owned()
}

/// The decision rule of [`segment_label`] itself (before sanitization).
fn raw_segment_label(segment: &VirtualPath) -> String {
    // Section headers (pinned:// / drives:// / cloud://) and Home use the localized names of the
    // registry as the single source (#664).
    if let Some(name) = section_display_name(segment) {
        return name;
    }

    // The "Network" node at the end of the tree. It appears at the head of the chain as the
    // parent of `\\server` (#1489). So that the parsing name (`::{F02C…}`) does not come out as
    // the label as it is, the same name as the tree's is looked up.
    if matches!(segment, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
    {
        return crate::fl!("shell-network");
    }

    if let VirtualPath::Physical(p) = segment
        && p.to_string_lossy().contains("://")
    {
        // Pseudo roots (sharepoint-root:// / sharepoint-site://{url} / onedrive-root://).
        // address_bar_path formats them into a brand name / site name (display.rs).
        return segment.address_bar_path();
    }

    segment
        .file_name()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| segment.address_bar_path())
}

/// Re-applies the **tag name** to the segment of a tag aggregate (`tag://{id}`, #1318).
///
/// The only exception that [`segment_label`] alone cannot produce. The label decision order ends
/// at `address_bar_path()`, and what the tag's URL holds is a stable ID, so `tag://t1` would come
/// out as it is. The name cannot be known without looking up the definition table, and
/// [`segment_label`] is a pure function that looks only at the `VirtualPath`, so it is given from
/// outside.
///
/// What is shown is the **plain name** (`タグ > 作業中`). Bringing in the tab name `タグ: 作業中`
/// would give `タグ > タグ: 作業中` — the parent segment already shows the context as "Tags", so
/// the leaf need not repeat the context itself (it becomes the same notation as the node in the
/// tree). The name itself has [`tag_display_name`] as the single source.
pub fn apply_tag_labels(segments: &mut [BreadcrumbSegment], store: Option<&TagManager>) {
    for segment in segments {
        if let VirtualPath::TagQuery { id } = &segment.target {
            // Do not undo, by replacing, the sanitization (#1987) that [`segment_label`] has
            // already done. A tag name is a string that the user gave and that comes in via the
            // settings file, so putting it in raw only here would make it the only branch that
            // can reverse inside the bar (the `label` that `breadcrumb_bar::accessible` puts into
            // the assistive technology name is the same one).
            segment.label =
                display_safe(&tag_display_name(store, &TagId::new(id.clone()))).into_owned();
        }
    }
}

/// Everything to show in the address field from the current location (the result of
/// [`address_bar_view`]).
#[derive(Debug, Clone, PartialEq)]
pub struct AddressBarView {
    /// The sequence of breadcrumb segments (the side visible in normal times).
    pub segments: Vec<BreadcrumbSegment>,
    /// The text of the COMBOBOX (the side visible in edit mode).
    pub text: String,
}

/// Decides the sequence of breadcrumb segments and the text of the COMBOBOX **in the same one
/// place** (#2415).
///
/// The two were built separately, and for a Shell location (`shell:Desktop` / the Recycle Bin /
/// This PC) only the COMBOBOX went through `shell_name` (`ShellFileSystem::get_display_name`)
/// and became `デスクトップ`, while the breadcrumb visible in normal times showed the raw parsing
/// name `shell:Desktop` through [`segment_label`] → `file_name()`. Every entry point (argv / IPC
/// / Enter / restore) merges into this call, so the fix is in this one place.
///
/// - A Shell segment takes the name that `shell_name` could look up, passes it through
///   [`display_safe`], and puts it in. When it cannot be looked up (including empty), it stays as
///   [`segment_label`] — an empty label is never made (#1073). The destination is held by
///   `target` (the `VirtualPath`), so replacing it with a name does not change where it goes.
/// - The display name of the current location (the leaf) is looked up only once, and shared by
///   the last segment and the COMBOBOX. The caller (`refresh_address_drive_bar`) calls this
///   **before** the skip while the COMBOBOX is being edited — the breadcrumb is made to follow
///   even while editing, so the one lookup for the leaf is done even during editing. For a nesting
///   with a Shell among the ancestors (such as below Control Panel), one additional lookup is
///   done per Shell ancestor. An ancestor is a string cut at `\` by `VirtualPath::parent()`, so
///   if it cannot be looked up as a parsing name it falls to the conventional label with `None`.
/// - The decision order of the COMBOBOX text is as before: "the localized name of the section →
///   the display name of the Shell → `address_bar_path()`". This is the initial value for editing,
///   so it is not sanitized.
/// - The segment of a tag aggregate is re-applied with the tag name by [`apply_tag_labels`].
/// - A segment of a known folder of a real path (`C:\Users\<u>\Downloads`, etc.) takes the name
///   that `known_folder_name` (`known_folder_names::localized_name`) could look up (#2429). It is
///   the same table as the tab name (#2320), so the same place does not disagree as
///   `ダウンロード` in the tab and `Downloads` in the breadcrumb. Ancestors are also targets
///   (the `ダウンロード` of `Downloads\sub`). The COMBOBOX stays the real path that can be
///   edited.
pub fn address_bar_view(
    current: &VirtualPath,
    tags: Option<&TagManager>,
    shell_name: impl Fn(&str) -> Option<String>,
    known_folder_name: impl Fn(&Path) -> Option<String>,
) -> AddressBarView {
    let resolve = |parsing_name: &str| shell_name(parsing_name).filter(|n| !n.trim().is_empty());
    let leaf_shell_name = match current {
        VirtualPath::Shell(s) => resolve(s),
        _ => None,
    };

    let mut segments = build_segments(current);
    apply_tag_labels(&mut segments, tags);
    for segment in &mut segments {
        let name = match &segment.target {
            VirtualPath::Shell(_) if segment.target == *current => leaf_shell_name.clone(),
            VirtualPath::Shell(parsing_name) => resolve(parsing_name),
            VirtualPath::Physical(path) => known_folder_name(path).filter(|n| !n.trim().is_empty()),
            _ => None,
        };
        if let Some(name) = name {
            segment.label = display_safe(&name).into_owned();
        }
    }

    let text = section_display_name(current)
        .or(leaf_shell_name)
        .unwrap_or_else(|| current.address_bar_path());
    AddressBarView { segments, text }
}

/// Returns the sequence of breadcrumb segments of `current`, with **the topmost ancestor first
/// and `current` itself last**.
///
/// The return value always contains at least 1 element (at minimum `current` itself).
pub fn build_segments(current: &VirtualPath) -> Vec<BreadcrumbSegment> {
    segments_from_chain(ancestor_chain(current))
}

/// Labels an ancestor chain (topmost first) as breadcrumb segments.
///
/// A UNC share root that sits right below its own server segment is labeled by the **share name
/// alone** (`Network > SERVER > Share > tmp`, #3060). On its own the share root falls to the
/// spelling `\\SERVER\Share` of `address_bar_path()` (`file_name()` is `None`, #2107), which named
/// the server when the share was the first segment; since #1489 put the server level above it,
/// that spelling repeated the server. `file_name()` itself is not changed: the tab name, the jump
/// list and the other consumers have no server level next to them.
///
/// Under [`ancestor_chain`] the server always comes right before the share root and with the same
/// spelling (`parent()` cuts it from the share's own path), so the fallback below — a share root
/// with no server, or another server, before it keeps the UNC spelling — is defensive: it keeps
/// the label honest if the chain ever stops supplying the server level. The decision is about the
/// segments, not about what the bar shows: when the bar is too narrow and folds the server into
/// the leading `…`, the share still reads by its name alone (as in Explorer); the `…` flyout and
/// the edit text still name the server.
///
/// The share name is a string from the path, so it goes through [`display_safe`] like every
/// other label (#1987).
fn segments_from_chain(chain: Vec<VirtualPath>) -> Vec<BreadcrumbSegment> {
    let mut segments: Vec<BreadcrumbSegment> = Vec::with_capacity(chain.len());
    for target in chain {
        let label = segments
            .last()
            .and_then(|prev| share_name_below_its_server(&prev.target, &target))
            .map(|share| display_safe(&share).into_owned())
            .unwrap_or_else(|| segment_label(&target));
        segments.push(BreadcrumbSegment { label, target });
    }
    segments
}

/// The share name of `target` when it is exactly a UNC share root (WSL excluded) and `prev` is
/// the server that holds it. Server names are compared case-insensitively because SMB host names
/// are (a defensive choice: the chain itself always repeats the same spelling). A share name that
/// is empty or blank gives `None`, so the label never becomes invisible (#1073).
fn share_name_below_its_server(prev: &VirtualPath, target: &VirtualPath) -> Option<String> {
    let (VirtualPath::Physical(prev), VirtualPath::Physical(target)) = (prev, target) else {
        return None;
    };
    let (server, share) = crate::domain::virtual_path::unc_share_root(target)?;
    let prev_server = crate::domain::virtual_path::unc_server_root(prev)?;
    (prev_server.to_lowercase() == server.to_lowercase() && !share.trim().is_empty())
        .then_some(share)
}

/// The upper limit of the number of items lined up in the flyout (#825).
///
/// `TrackPopupMenu` opens with scroll arrows even for thousands of items, but the cost of
/// generation (`AppendMenuW` + an icon bitmap per item) and of drawing grows linearly, and the
/// amount also exceeds what the eye can follow. The excess is not silently dropped; a disabled
/// item shows the remaining count ([`FlyoutChildren::dropped`]).
pub const FLYOUT_ITEM_LIMIT: usize = 100;

/// One item of the flyout.
#[derive(Debug, Clone, PartialEq)]
pub struct FlyoutEntry {
    /// The display name shown in the menu.
    pub label: String,
    /// The destination when selected.
    pub target: VirtualPath,
}

/// The result of [`flyout_children`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlyoutChildren {
    /// The items to line up (up to the limit).
    pub entries: Vec<FlyoutEntry>,
    /// The count not lined up because of the limit. If 0, all of them are shown.
    pub dropped: usize,
}

/// Lowers the enumeration result of child folders (`dirs`) into flyout items under `parent`.
///
/// The `VirtualPath` of a child is built in the order **`id_based_child` → the `from_string`
/// fallback** (the same convention as `tree_controller::handle_tree_expansion_complete`). The
/// child `FileItem` of Google Drive / Box holds only a file_id in `path`, so building with
/// `from_string` alone would lose the display name of the segment and the breadcrumb would
/// expose the file_id.
///
/// `.` / `..` are dropped. The enumeration of an FS returns them **included** (the list pane
/// uses `..` as the route back up), and the exclusion is the receiving side's responsibility —
/// the tree's `handle_tree_expansion_complete` also drops them at the same position. If this is
/// forgotten, an item that goes back to the parent gets mixed into the "list of subfolders"
/// (confirmed on a real machine).
///
/// The order of `dirs` keeps the order that the caller (the enumeration job) decided. However,
/// only the items relabeled to a known folder name are re-inserted with that name as the sort key
/// — the enumeration job sorts by the real name (`Downloads`), so left as it is, the visible
/// `ダウンロード` would be mixed in at the position of D and could not be found by eye (#2429).
/// The keys of the items that were not relabeled stay the enumerated names, so their order
/// relative to each other does not change. Cutting at the limit is done after lining up.
///
/// A known folder of a real path shows the name of `known_folder_name` (#2429. The same name as
/// the breadcrumb of the destination chosen). However, only when the name the enumeration gave is
/// the same as the real folder name — if it differs, it is a name the user gave, such as a pinned
/// alias, so that is kept.
pub fn flyout_children(
    parent: &VirtualPath,
    dirs: &[FileItem],
    limit: usize,
    known_folder_name: impl Fn(&Path) -> Option<String>,
) -> FlyoutChildren {
    let listed: Vec<&FileItem> = dirs
        .iter()
        .filter(|dir| dir.name != "." && dir.name != "..")
        .collect();
    // Items that were not relabeled (key = the enumerated name) are lined up in the enumeration
    // order, and relabeled items are inserted afterwards.
    let mut keyed: Vec<(String, FlyoutEntry)> = Vec::with_capacity(listed.len());
    let mut relabeled: Vec<(String, FlyoutEntry)> = Vec::new();
    for dir in &listed {
        let raw = dir.path.to_string_lossy();
        let target = parent
            .id_based_child(&raw, &dir.name)
            .unwrap_or_else(|| VirtualPath::from_string(&raw));
        // The priority order of display names is "the known folder name (when the enumerated name
        // is the real name) → the name the enumeration gave → the segment rule". The enumerated
        // name is not ranked below the known folder name because there are names that cannot be
        // restored from the path, such as a drive's "C:\" or a pinned alias. Only when it is empty
        // does it fall to the segment rule.
        let known = match &target {
            VirtualPath::Physical(path)
                if target.file_name().as_deref() == Some(dir.name.as_str()) =>
            {
                known_folder_name(path).filter(|n| !n.trim().is_empty())
            }
            _ => None,
        };
        if let Some(name) = known {
            let label = display_safe(&name).into_owned();
            relabeled.push((name, FlyoutEntry { label, target }));
            continue;
        }
        let label = if dir.name.trim().is_empty() {
            segment_label(&target)
        } else {
            // The name the enumeration gave has this as its only display outlet, so it is
            // sanitized here (#1987).
            display_safe(&dir.name).into_owned()
        };
        keyed.push((dir.name.clone(), FlyoutEntry { label, target }));
    }
    // A relabeled item is inserted, with its new name as the key, at the position given by the
    // same comparison as the enumeration job (`a.name.cmp(&b.name)` in `jobs.rs`).
    for (name, entry) in relabeled {
        let at = keyed
            .iter()
            .position(|(key, _)| *key > name)
            .unwrap_or(keyed.len());
        keyed.insert(at, (name, entry));
    }
    let entries: Vec<FlyoutEntry> = keyed
        .into_iter()
        .take(limit)
        .map(|(_, entry)| entry)
        .collect();
    FlyoutChildren {
        // The dropped count counts only "the number not lined up because of the limit" (`.` /
        // `..` were never items to begin with).
        dropped: listed.len().saturating_sub(entries.len()),
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WSL is shown as "WSL > Ubuntu > home" (#658). The share root has `None` for
    /// `Path::file_name()`, so without the friendly name the tail would fall to the raw display
    /// of `\\wsl.localhost\Ubuntu`.
    ///
    /// The leading section name is **not written as a key string** (#1663). `i18n::LOADER` is
    /// one for the whole process, so if a test that calls `i18n::init` runs first within the same
    /// test binary, `fl!` returns the translated text (`WSL`). Writing the key directly as the
    /// expectation would rarely fail depending on test order, so whether it is the resolved
    /// result is checked with [`i18n::resolved_like`] (the expectation is looked up twice, before
    /// and after the production, so it holds even across the moment of initialization). The last
    /// 2 do not go through i18n, so they are compared as they are.
    #[test]
    fn wsl_segments_use_distribution_name() {
        let path = VirtualPath::from_string(r"\\wsl.localhost\Ubuntu\home");
        crate::infrastructure::i18n::resolved_like("tree-section-wsl", || {
            let segments = build_segments(&path);
            let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels.len(), 3, "WSL > Ubuntu > home: {labels:?}");
            assert_eq!(labels[1..], ["Ubuntu", "home"]);
            segments[0].label.clone()
        })
        .expect("the first is the localized name of the WSL section");
    }

    #[test]
    fn local_path_segments_are_clickable_ancestors() {
        let path = VirtualPath::from_string(r"C:\Users\test\Documents");
        let segments = build_segments(&path);

        // drives:// > C:\ > Users > test > Documents
        assert_eq!(segments.len(), 5);
        assert_eq!(segments.last().unwrap().label, "Documents");
        assert_eq!(segments.last().unwrap().target, path);
        // An intermediate segment is the folder name only (not the full path)
        assert_eq!(segments[2].label, "Users");
        assert_eq!(
            segments[2].target,
            VirtualPath::from_string(r"C:\Users"),
            "the click target of an intermediate segment is that level itself"
        );
    }

    #[test]
    fn drive_root_falls_back_to_address_bar_path() {
        // C:\ returns None from file_name(), so it falls back to address_bar_path
        let segments = build_segments(&VirtualPath::from_string(r"C:\"));
        let drive = segments.last().unwrap();
        assert_eq!(drive.label, r"C:\");
        assert!(!drive.label.is_empty());
    }

    /// #2107 / #1489 / #3060: The breadcrumb of an ordinary UNC share root has no "Drives"
    /// section. The first is the Network node, the next is the server (`\\server`), and the share
    /// root below it is labeled by the share name alone — the server segment right before it
    /// already names the server (it read `\\server\share` until #3060). The label of the Network
    /// node itself is the localized name (`shell-network`), and the parsing name is not shown.
    #[test]
    fn unc_share_segment_shows_only_the_share_name_below_the_server() {
        let path = VirtualPath::from_string(r"\\server\share\folder");
        let segments = build_segments(&path);

        let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels.len(),
            4,
            "Network > server > share > folder: {labels:?}"
        );
        assert!(
            !labels[0].starts_with("::{"),
            "the label of the Network node is still the parsing name: {:?}",
            labels[0]
        );
        assert!(!labels[0].is_empty());
        assert_eq!(
            labels[1..],
            ["server", "share", "folder"],
            "there is no \"Drives\" section, and the share does not repeat the server"
        );
        assert_eq!(
            segments[0].target,
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string()),
        );
        assert_eq!(segments[1].target, VirtualPath::from_string(r"\\server"));
        assert_eq!(
            segments[2].target,
            VirtualPath::from_string(r"\\server\share\"),
            "the click target of the share segment is the share root itself (with a trailing \\, the Path::parent() form)"
        );
        assert_eq!(segments.last().unwrap().target, path);
    }

    /// #3060: When the share root is the current location itself (the last segment), it is still
    /// labeled by the share name — in both the bare and the trailing-separator spelling.
    #[test]
    fn unc_share_root_itself_is_labeled_by_share_name() {
        for input in [r"\\server\share", r"\\server\share\"] {
            let segments = build_segments(&VirtualPath::from_string(input));
            let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels[1..], ["server", "share"], "input={input}");
        }
    }

    /// #3060: The test is by `Prefix` kind, not by the string `\\`, so the slash spelling and the
    /// verbatim `\\?\UNC\` spelling get the share name too.
    #[test]
    fn verbatim_and_slash_unc_share_labels() {
        for input in ["//server/share/x", r"\\?\UNC\server\share\x"] {
            let segments = build_segments(&VirtualPath::from_string(input));
            let labels: Vec<&str> = segments.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels[1..], ["server", "share", "x"], "input={input}");
        }
    }

    /// #3060: The share name replaces the UNC spelling only right below **its own** server. A
    /// share root with no server before it, or after another server, keeps `\\server\share`
    /// (the label that identifies the server). The server name is compared case-insensitively.
    #[test]
    fn share_without_its_server_before_it_keeps_unc_label() {
        let share = VirtualPath::from_string(r"\\server\share");
        let alone = segments_from_chain(vec![share.clone()]);
        assert_eq!(alone[0].label, r"\\server\share");

        let other = segments_from_chain(vec![VirtualPath::from_string(r"\\other"), share.clone()]);
        assert_eq!(other[1].label, r"\\server\share");

        let upper = segments_from_chain(vec![VirtualPath::from_string(r"\\SERVER"), share]);
        assert_eq!(upper[1].label, "share");
    }

    #[test]
    fn section_root_label_uses_localized_registry_name() {
        // A section header uses the registry name, not the English fixed value of address_bar_path
        let path = VirtualPath::from_string("drives://");
        let segments = build_segments(&path);

        assert_eq!(segments.len(), 1);
        assert_eq!(
            segments[0].label,
            section_display_name(&path).expect("the section name can be looked up")
        );
    }

    #[test]
    fn google_drive_segments_show_display_names_not_file_ids() {
        let root = VirtualPath::from_string("gdrive://root");
        let child = root
            .id_based_child("gdrive://abc123", "作業フォルダー")
            .expect("gdrive child");

        let segments = build_segments(&child);
        let last = segments.last().unwrap();

        assert_eq!(
            last.label, "作業フォルダー",
            "show the display name, not the file_id"
        );
        assert!(
            !last.label.contains("abc123"),
            "the file_id leaks into the display: {}",
            last.label
        );
        assert_eq!(last.target, child);
    }

    #[test]
    fn box_segments_show_display_names_not_file_ids() {
        let root = VirtualPath::from_string("box://0");
        let child = root.id_based_child("box://999", "案件").expect("box child");

        let last = build_segments(&child).last().unwrap().clone();
        assert_eq!(last.label, "案件");
        assert!(!last.label.contains("999"));
    }

    #[test]
    fn pseudo_cloud_roots_use_friendly_names() {
        // onedrive-root:// must not leak as an internal representation such as "onedrive-root:"
        let path = VirtualPath::from_string(
            crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
        );
        let segments = build_segments(&path);
        let last = segments.last().unwrap();

        assert_eq!(last.label, "OneDrive");
        assert!(!last.label.contains("://"));
        assert!(!last.label.contains("onedrive-root"));
    }

    // ===== Generation of the chevron flyout items (#825) =====

    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn dir(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// The flyout in an environment where the table of known folders is empty (the same as an
    /// English environment).
    fn flyout_children_no_known(
        parent: &VirtualPath,
        dirs: &[FileItem],
        limit: usize,
    ) -> FlyoutChildren {
        flyout_children(parent, dirs, limit, |_| None)
    }

    /// #1987: Bidirectional control characters are opened in the labels of the bar and the item
    /// names of the flyout.
    ///
    /// The breadcrumb is a surface where the segments are lined up side by side in one bar, so if
    /// one is reversed it drags the neighboring segments in and the arrangement breaks. The
    /// destination is held by `target` (the `VirtualPath`), not by the label, so opening does not
    /// change where it goes — that is checked as well.
    #[test]
    fn bidi_controls_are_opened_in_labels_but_not_in_targets() {
        let path = VirtualPath::from_string("C:\\Users\\資料\u{202E}");
        assert_eq!(segment_label(&path), "資料<U+202E>");

        let parent = VirtualPath::from_string(r"C:\Users");
        let dirs = [dir("資料\u{202E}", "C:\\Users\\資料\u{202E}")];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);
        assert_eq!(children.entries[0].label, "資料<U+202E>");
        assert_eq!(
            children.entries[0].target, path,
            "even the destination was opened"
        );

        // #3060: the share-name label below the server is its own outlet, and is opened too.
        let unc = VirtualPath::from_string("\\\\server\\資料\u{202E}\\x");
        let segments = build_segments(&unc);
        assert_eq!(segments[2].label, "資料<U+202E>");
        assert_eq!(
            segments[2].target,
            VirtualPath::from_string("\\\\server\\資料\u{202E}\\"),
            "the destination of the share segment was opened"
        );
    }

    #[test]
    fn flyout_children_build_clickable_local_targets() {
        let parent = VirtualPath::from_string(r"C:\Users");
        let dirs = [
            dir("test", r"C:\Users\test"),
            dir("Public", r"C:\Users\Public"),
        ];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(children.dropped, 0);
        // The order stays as the enumeration decided (the job arranges it by name).
        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["test", "Public"]
        );
        assert_eq!(
            children.entries[0].target,
            VirtualPath::from_string(r"C:\Users\test")
        );
    }

    #[test]
    fn flyout_children_of_google_drive_keep_display_names() {
        // The child FileItem of GD/Box holds only a file_id in path. Building with `from_string`
        // alone would lose the display name of the destination segment, and the breadcrumb of the
        // place moved to would expose the file_id.
        let parent = VirtualPath::from_string("gdrive://root");
        let dirs = [dir("作業フォルダー", "gdrive://abc123")];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        let entry = &children.entries[0];
        assert_eq!(entry.label, "作業フォルダー");
        assert_eq!(
            entry.target,
            parent
                .id_based_child("gdrive://abc123", "作業フォルダー")
                .expect("gdrive child")
        );
        // The file_id does not come out even in the breadcrumb rebuilt from the destination.
        let last = build_segments(&entry.target).last().unwrap().clone();
        assert_eq!(last.label, "作業フォルダー");
        assert!(!last.label.contains("abc123"));
    }

    #[test]
    fn flyout_children_of_box_keep_display_names() {
        let parent = VirtualPath::from_string("box://0");
        let dirs = [dir("案件", "box://999")];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(children.entries[0].label, "案件");
        assert_eq!(
            children.entries[0].target,
            parent
                .id_based_child("box://999", "案件")
                .expect("box child")
        );
    }

    #[test]
    fn flyout_children_report_what_the_cap_dropped() {
        // If what was cut at the limit were silently dropped, it would be misread as "everything
        // is shown". The count is returned and the caller shows it with a disabled item.
        let parent = VirtualPath::from_string(r"C:\many");
        let dirs: Vec<FileItem> = (0..10)
            .map(|i| dir(&format!("d{i}"), &format!(r"C:\many\d{i}")))
            .collect();
        let children = flyout_children_no_known(&parent, &dirs, 4);

        assert_eq!(children.entries.len(), 4);
        assert_eq!(children.dropped, 6);
        assert_eq!(children.entries.last().unwrap().label, "d3");
    }

    #[test]
    fn flyout_children_drop_the_dot_entries() {
        // The enumeration of an FS returns `..` included (the list pane uses it as the route back
        // up). If dropping it is forgotten, an item that goes back to the parent gets mixed into
        // the "list of subfolders" (a defect confirmed on a real machine).
        let parent = VirtualPath::from_string(r"C:\Windows\System32");
        let dirs = [
            dir("..", r"C:\Windows"),
            dir(".", r"C:\Windows\System32"),
            dir("drivers", r"C:\Windows\System32\drivers"),
        ];
        let children = flyout_children_no_known(&parent, &dirs, FLYOUT_ITEM_LIMIT);

        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["drivers"]
        );
        // What was never an item is not counted in "the count dropped by the limit".
        assert_eq!(children.dropped, 0);
    }

    #[test]
    fn the_cap_counts_only_real_children() {
        // `..` must neither eat into the limit nor throw off the display of the remaining count.
        let parent = VirtualPath::from_string(r"C:\many");
        let mut dirs = vec![dir("..", r"C:\")];
        dirs.extend((0..5).map(|i| dir(&format!("d{i}"), &format!(r"C:\many\d{i}"))));
        let children = flyout_children_no_known(&parent, &dirs, 2);

        assert_eq!(
            children
                .entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            vec!["d0", "d1"]
        );
        assert_eq!(children.dropped, 3);
    }

    #[test]
    fn flyout_children_of_an_empty_folder_are_empty_not_a_placeholder() {
        // "No subfolders" is wording on the display side. Here 0 items is returned as it is.
        let children = flyout_children_no_known(
            &VirtualPath::from_string(r"C:\leaf"),
            &[],
            FLYOUT_ITEM_LIMIT,
        );
        assert!(children.entries.is_empty());
        assert_eq!(children.dropped, 0);
    }

    #[test]
    fn a_nameless_child_falls_back_to_the_segment_label() {
        // Even if a pseudo file system returns an item with no name, an empty label (an item that
        // can be pressed but not seen) is not made.
        let parent = VirtualPath::from_string("drives://");
        let children = flyout_children_no_known(&parent, &[dir("  ", r"C:\")], FLYOUT_ITEM_LIMIT);
        assert_eq!(children.entries[0].label, r"C:\");
    }

    #[test]
    fn every_segment_has_a_non_empty_label() {
        // For no scheme is an empty label (an invisible segment that cannot be clicked) made
        let cases = [
            VirtualPath::from_string(r"C:\Users\test"),
            VirtualPath::from_string("drives://"),
            VirtualPath::from_string("cloud://"),
            VirtualPath::from_string("pinned://"),
            VirtualPath::from_string("gdrive://root"),
            VirtualPath::from_string("box://0"),
            VirtualPath::from_string(r"\\server\share\folder"),
            // A blank share name keeps the UNC spelling instead of an invisible label (#3060).
            VirtualPath::from_string("\\\\server\\ \\folder"),
        ];

        for case in cases {
            for segment in build_segments(&case) {
                assert!(
                    !segment.label.trim().is_empty(),
                    "a segment with an empty label: case={case:?}"
                );
            }
        }
    }

    /// The breadcrumb of a tag aggregate (#1318) shows the **tag name**.
    ///
    /// [`segment_label`] alone gives the raw URL `tag://t1` (because the label decision order
    /// ends at `address_bar_path()`, and what the tag's URL holds is a stable ID). It disagrees
    /// with the tab showing `タグ: 作業中`, so [`apply_tag_labels`] re-applies it from the
    /// definition table.
    ///
    /// What is shown is the **plain name**, not the tab name `タグ: 作業中` (the parent is already
    /// "Tags", so the leaf does not repeat the context). The expectation is built from the same
    /// resolution route ([`tag_display_name`]).
    #[test]
    fn tag_segments_show_the_tag_name_instead_of_the_raw_url() {
        use crate::domain::tag::TagColor;

        let store = TagManager::new();
        let tag = store.create("作業中", TagColor::Red).id;
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: tag.as_str().to_string(),
        });

        // Before re-applying, it is the raw URL. If this changes, review the premise of this
        // test as a whole.
        let raw = segments.last().expect("the last is itself").label.clone();
        assert_eq!(raw, format!("tag://{tag}"));

        apply_tag_labels(&mut segments, Some(&store));
        assert_eq!(
            segments.last().unwrap().label,
            tag_display_name(Some(&store), &tag)
        );
        // The header (`tag://`) is a `Physical` pseudo root, so it is not a target of re-applying.
        assert_eq!(segments.len(), 2, "header + aggregate: {segments:?}");
        assert!(matches!(segments[0].target, VirtualPath::Physical(_)));
    }

    /// #1987: The re-applied tag name is also sanitized.
    ///
    /// [`apply_tag_labels`] is the only route that **replaces** the result that
    /// [`segment_label`] has already produced, so if this were left raw, only this segment could
    /// reverse inside the bar (a tag name is a string that the user gave and that comes in via
    /// the settings file).
    #[test]
    fn tag_segments_open_bidi_controls_too() {
        use crate::domain::tag::TagColor;

        let store = TagManager::new();
        let tag = store.create("作業中\u{202E}", TagColor::Red).id;
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: tag.as_str().to_string(),
        });
        apply_tag_labels(&mut segments, Some(&store));

        let label = &segments.last().unwrap().label;
        assert!(label.contains("<U+202E>"), "{label}");
        assert!(
            !label.contains('\u{202E}'),
            "the control character remains: {label}"
        );
    }

    /// Even in a configuration with no store (the tag feature is not wired), it is not left as the
    /// raw URL. If the definition cannot be looked up, it falls to the ID (never to an empty
    /// string, #487).
    #[test]
    fn tag_segments_fall_back_to_the_id_without_a_store() {
        let mut segments = build_segments(&VirtualPath::TagQuery {
            id: "t9".to_string(),
        });
        apply_tag_labels(&mut segments, None);
        assert_eq!(
            segments.last().unwrap().label,
            tag_display_name(None, &TagId::new("t9"))
        );
    }

    // ===== The whole address field (breadcrumb + COMBOBOX, #2415) =====

    /// Treats a table of parsing name → display name as `shell_name` (a stand-in for
    /// `ShellFileSystem::get_display_name`).
    fn shell_names(
        table: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        move |parsing_name| {
            table
                .iter()
                .find(|(k, _)| *k == parsing_name)
                .map(|(_, v)| v.to_string())
        }
    }

    /// The breadcrumb of `shell:Desktop` shows the display name rather than the raw parsing name,
    /// and matches the COMBOBOX.
    ///
    /// Before the fix, only the breadcrumb showed the `file_name()` of [`segment_label`] =
    /// `shell:Desktop`, and only the COMBOBOX (hidden in normal times) showed `デスクトップ`.
    #[test]
    fn shell_segments_show_the_resolved_display_name() {
        let path = VirtualPath::from_string("shell:Desktop");
        // Premise: the label before re-applying is the raw parsing name. If this changes, review
        // the premise of this test as a whole.
        assert_eq!(segment_label(&path), "shell:Desktop");

        let view = address_bar_view(
            &path,
            None,
            shell_names(&[("shell:Desktop", "デスクトップ")]),
            no_known_folder_lookup,
        );
        assert_eq!(view.segments.len(), 1, "{:?}", view.segments);
        assert_eq!(view.segments[0].label, "デスクトップ");
        assert_eq!(
            view.segments[0].target, path,
            "the destination stays the original location, not the name"
        );
        assert_eq!(view.text, "デスクトップ");
    }

    /// For a nested Shell (such as below Control Panel), the ancestor segments also become display
    /// names, and the last label and the COMBOBOX show the same name. It fails on a regression
    /// that resolves only one of them.
    #[test]
    fn breadcrumb_and_combo_agree_for_shell_locations() {
        const CP: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
        const ALL: &str = r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0";
        let path = VirtualPath::from_string(ALL);
        let view = address_bar_view(
            &path,
            None,
            shell_names(&[
                (CP, "コントロール パネル"),
                (ALL, "すべてのコントロール パネル項目"),
            ]),
            no_known_folder_lookup,
        );

        let labels: Vec<&str> = view.segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            ["コントロール パネル", "すべてのコントロール パネル項目"]
        );
        assert_eq!(view.segments[0].target, VirtualPath::from_string(CP));
        assert_eq!(view.segments.last().unwrap().label, view.text);
    }

    /// When the display name cannot be looked up (`None` / empty), it falls to the conventional
    /// label. An empty label would make `DrawTextW` be called with an empty slice (#1073), so it
    /// is not made. The COMBOBOX also falls to `address_bar_path()`.
    #[test]
    fn unresolvable_shell_segment_falls_back_to_raw_label() {
        let path = VirtualPath::from_string("shell:Desktop");
        for names in [&[][..], &[("shell:Desktop", "  ")][..]] {
            let view = address_bar_view(&path, None, shell_names(names), no_known_folder_lookup);
            assert_eq!(view.segments[0].label, "shell:Desktop");
            assert_eq!(view.text, path.address_bar_path());
        }
    }

    /// The re-applied display name is also sanitized (#1987). The sanitization that
    /// [`segment_label`] has already done is not undone by replacing. The COMBOBOX is the initial
    /// value for editing, so it stays raw.
    #[test]
    fn resolved_shell_name_is_display_safe() {
        let path = VirtualPath::from_string("shell:Desktop");
        let view = address_bar_view(
            &path,
            None,
            shell_names(&[("shell:Desktop", "机\u{202E}")]),
            no_known_folder_lookup,
        );
        assert_eq!(view.segments[0].label, "机<U+202E>");
        assert_eq!(view.text, "机\u{202E}");
    }

    /// Anything other than Shell does not look up `shell_name`, and unless it is a known folder
    /// the result is the same as the conventional [`build_segments`] + [`apply_tag_labels`] (no
    /// regression).
    #[test]
    fn non_shell_locations_are_unchanged() {
        let local = VirtualPath::from_string(r"C:\Users\test");
        let view = address_bar_view(
            &local,
            None,
            |_| panic!("the display name was looked up for a non-Shell"),
            |_| None,
        );
        assert_eq!(view.segments, build_segments(&local));
        assert_eq!(view.text, local.address_bar_path());

        let tag = VirtualPath::TagQuery {
            id: "t9".to_string(),
        };
        let mut expected = build_segments(&tag);
        apply_tag_labels(&mut expected, None);
        let view = address_bar_view(&tag, None, |_| None, |_| None);
        assert_eq!(view.segments, expected);
    }

    // ===== Localized names of known folders (#2429) =====

    /// The table of known folders is not looked up for a Shell location (anything other than
    /// Physical is not a target).
    fn no_known_folder_lookup(path: &Path) -> Option<String> {
        panic!(
            "the name of a known folder was looked up for a non-Physical: {}",
            path.display()
        )
    }

    /// A stand-in for `known_folder_names::localized_name`. Only `C:\Users\u\Downloads` is a
    /// known folder.
    fn known_folders(name: &'static str) -> impl Fn(&Path) -> Option<String> {
        move |path| (path == Path::new(r"C:\Users\u\Downloads")).then(|| name.to_string())
    }

    /// The last segment that is the known folder itself is the localized name (the same as the tab
    /// name). The COMBOBOX stays the real path that can be edited, and the destination stays the
    /// real path too.
    #[test]
    fn known_folder_segment_uses_localized_name() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウンロード"));
        let last = view.segments.last().unwrap();
        assert_eq!(last.label, "ダウンロード");
        assert_eq!(
            last.target, path,
            "the destination stays the real path, not the name"
        );
        assert_eq!(view.text, path.address_bar_path());
        assert_eq!(view.text, r"C:\Users\u\Downloads");
        // An ancestor that is not a known folder stays the real folder name.
        assert_eq!(view.segments[view.segments.len() - 2].label, "u");
    }

    /// Under a known folder, the ancestor segment becomes the localized name and the leaf stays
    /// the real name. It fails on an implementation that replaces only the leaf.
    #[test]
    fn known_folder_ancestor_segment_uses_localized_name() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads\sub");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウンロード"));
        let labels: Vec<&str> = view.segments.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels[labels.len() - 2..], ["ダウンロード", "sub"]);
        assert_eq!(
            view.segments[labels.len() - 2].target,
            VirtualPath::from_string(r"C:\Users\u\Downloads")
        );
        assert_eq!(view.text, r"C:\Users\u\Downloads\sub");
    }

    /// The applied known folder name is also sanitized (#1987). An empty name does not replace
    /// (#1073).
    #[test]
    fn known_folder_label_is_display_safe_and_never_empty() {
        let path = VirtualPath::from_string(r"C:\Users\u\Downloads");
        let view = address_bar_view(&path, None, |_| None, known_folders("ダウン\u{202E}"));
        assert_eq!(view.segments.last().unwrap().label, "ダウン<U+202E>");

        let view = address_bar_view(&path, None, |_| None, known_folders("  "));
        assert_eq!(view.segments.last().unwrap().label, "Downloads");
    }

    /// A known folder among the flyout's children also gets the localized name (the same name as
    /// the breadcrumb of the destination chosen). A sibling that is not a known folder stays the
    /// enumerated name.
    #[test]
    fn flyout_child_known_folder_uses_localized_name() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [
            dir("Downloads", r"C:\Users\u\Downloads"),
            dir("work", r"C:\Users\u\work"),
        ];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        let labels: Vec<&str> = children.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["work", "ダウンロード"]);
        assert_eq!(
            children.entries[1].target,
            VirtualPath::from_string(r"C:\Users\u\Downloads")
        );
    }

    /// A relabeled item is re-sorted to the position of its visible name (the enumeration job
    /// sorts by the real name, so left as it is `ダウンロード` would be mixed in at the position of
    /// D). The order among items that were not relabeled stays as enumerated — an input that was
    /// not sorted (`b`, `a`) is not disturbed either. The limit is applied after sorting.
    #[test]
    fn flyout_relabeled_child_moves_to_its_displayed_name_position() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [
            dir("Desktop", r"C:\Users\u\Desktop"),
            dir("Downloads", r"C:\Users\u\Downloads"),
            dir("b", r"C:\Users\u\b"),
            dir("a", r"C:\Users\u\a"),
        ];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        let labels: Vec<&str> = children.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Desktop", "b", "a", "ダウンロード"]);

        let capped = flyout_children(&parent, &dirs, 2, known_folders("ダウンロード"));
        let labels: Vec<&str> = capped.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Desktop", "b"]);
        assert_eq!(capped.dropped, 2);
    }

    /// The known folder name applied to the flyout is also sanitized (#1987), and an empty name
    /// does not relabel (#1073).
    #[test]
    fn flyout_known_folder_label_is_display_safe_and_never_empty() {
        let parent = VirtualPath::from_string(r"C:\Users\u");
        let dirs = [dir("Downloads", r"C:\Users\u\Downloads")];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウン\u{202E}"),
        );
        assert_eq!(children.entries[0].label, "ダウン<U+202E>");

        let children = flyout_children(&parent, &dirs, FLYOUT_ITEM_LIMIT, known_folders("  "));
        assert_eq!(children.entries[0].label, "Downloads");
    }

    /// A child to which the enumeration gave a name different from the real folder name (such as a
    /// pinned alias) keeps the name the user gave. It fails on an implementation that overwrites
    /// it with the known folder name.
    #[test]
    fn flyout_child_keeps_custom_alias() {
        let parent = VirtualPath::from_string("pinned://");
        let dirs = [dir("DL", r"C:\Users\u\Downloads")];
        let children = flyout_children(
            &parent,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            known_folders("ダウンロード"),
        );
        assert_eq!(children.entries[0].label, "DL");
    }
}
