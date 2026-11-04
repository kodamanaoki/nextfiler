#![warn(clippy::undocumented_unsafe_blocks)]

use crate::domain::error::ErrorDetail;
use crate::domain::{
    error::AppError,
    file_system::{
        DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, RestoreOutcome,
        SearchableFileSystem, ShellActionFileSystem,
    },
    virtual_path::{NETWORK_SHELL_PARSING_NAME, SearchQuery, is_recycle_bin_root_parsing_name},
};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_DateCreated, PKEY_DateModified, PKEY_FileAttributes, PKEY_Size,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToFileTime;
use windows::Win32::System::SystemServices::{
    SFGAO_COMPRESSED, SFGAO_ENCRYPTED, SFGAO_FILESYSTEM, SFGAO_FLAGS, SFGAO_FOLDER, SFGAO_HIDDEN,
    SFGAO_SYSTEM,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_FASTPROPERTIESONLY, IPropertyStore};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFObject, IEnumShellItems, IShellFolder, IShellFolder2, IShellItem,
    IShellItem2, SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORUI,
};
use windows::core::{Interface, PCWSTR};

/// The mask passed to `IShellItem::GetAttributes`. It requests **only the bits this FS actually
/// consumes**.
///
/// Requesting all bits (`0xFFFFFFFF`) is forbidden. Query bits that invalidate the shell's cache,
/// such as `SFGAO_VALIDATE`, and bits that are expensive to resolve, such as
/// `SFGAO_HASSUBFOLDER`, get mixed in, and because `GetAttributes` **returns only the bits included
/// in the mask**, widening the mask is itself a route by which "bits we do not use creep into
/// `attributes`" (#1564).
const SFGAO_QUERY_MASK: u32 = SFGAO_ATTRIBUTE_MASK | SFGAO_CLASSIFY_ONLY_MASK;

/// The bits that [`sfgao_to_file_attributes`] maps to `FILE_ATTRIBUTE_*`. The equation is pinned by
/// `the_attribute_mask_covers_exactly_the_bits_the_conversion_consumes`.
const SFGAO_ATTRIBUTE_MASK: u32 =
    SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0 | SFGAO_ENCRYPTED.0 | SFGAO_COMPRESSED.0;

/// **A bit used only for classification and never mapped into
/// [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes)** (#1580).
///
/// `SFGAO_FILESYSTEM` is a namespace-side fact that "the real item lives on the file system", and
/// there is no corresponding `FILE_ATTRIBUTE_*`. It is used for the cut-off of
/// [`page_like_namespace_folder`].
const SFGAO_CLASSIFY_ONLY_MASK: u32 = SFGAO_FILESYSTEM.0;

/// Maps the shell's `SFGAO_*` to `FILE_ATTRIBUTE_*`, the contract of
/// [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes) (#1564).
///
/// **The bit values of the two collide.** `SFGAO_CANMOVE == 0x2` has the same value as
/// `FILE_ATTRIBUTE_HIDDEN == 0x2`, and every item in the Recycle Bin is "movable", i.e. `0x2` is
/// set. Putting SFGAO into `attributes` as is makes `FileItem::is_hidden()` true for every item,
/// and the hidden-file filter (#835) makes the whole list disappear. This was the cause of the
/// Recycle Bin always having 0 items.
///
/// **Even if they look like the same name and meaning, those whose meaning differs are not
/// mapped.** What was decided not to map:
///
/// - `SFGAO_LINK` (a `.lnk` shortcut) is not `FILE_ATTRIBUTE_REPARSE_POINT`. Mapping it makes the
///   reparse guard (#1402) of the recursive walk misfire.
/// - `SFGAO_READONLY` is not `FILE_ATTRIBUTE_READONLY`. In the shell's contract, `SFGAO_READONLY`
///   on a folder is a namespace-side capability meaning "a new item cannot be created inside it",
///   and Microsoft's documentation also states explicitly that the two must not be confused.
///   Mapping it would show "Read-only" in the attributes field
///   (`PreviewController::attributes_text`) even for items whose real item is not read-only. The
///   real file attributes are taken from [`ShellItemProperties::real_attributes`]
///   (`PKEY_FileAttributes`) and merged by [`merge_attributes`] (#1571).
fn sfgao_to_file_attributes(sfgao: u32) -> u32 {
    const PAIRS: [(
        SFGAO_FLAGS,
        windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
    ); 5] = [
        (SFGAO_FOLDER, FILE_ATTRIBUTE_DIRECTORY),
        (SFGAO_HIDDEN, FILE_ATTRIBUTE_HIDDEN),
        (SFGAO_SYSTEM, FILE_ATTRIBUTE_SYSTEM),
        (SFGAO_ENCRYPTED, FILE_ATTRIBUTE_ENCRYPTED),
        (SFGAO_COMPRESSED, FILE_ATTRIBUTE_COMPRESSED),
    ];

    PAIRS.iter().fold(0, |attrs, (src, dest)| {
        if sfgao & src.0 != 0 {
            attrs | dest.0
        } else {
            attrs
        }
    })
}

/// The failure value of `GetFileAttributesW`. This value also shows up as is in
/// `PKEY_FileAttributes` (measured: a DVD drive with no media, and an unreachable NAS drive). All
/// bits are set, so putting it into
/// [`FileItem::attributes`](crate::domain::file_system::FileItem::attributes) makes hidden,
/// reparse and directory treatment hold at once — an accident of the same shape as #1564.
const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;

/// **Attribute bits for which the namespace side's (SFGAO) answer, not the real attribute, is
/// authoritative** (#1571).
///
/// What `PKEY_FileAttributes` returns is the attribute of the real item itself, which is a
/// different matter from how the shell treats the item in a list. The root of a volume is the
/// decisive counterexample: the real attribute of `C:` is **`0x16` (HIDDEN|SYSTEM|DIRECTORY)**
/// (measured). Mapping this would make the drives vanish from This PC entirely when hidden files
/// are not shown (#835). Explorer does not hide the drives of This PC either.
///
/// `DIRECTORY` is included for the same reason: even for a namespace item with no real item, if the
/// shell says it is a "folder", we record it as such. **This is not "can NextFiler go inside"** —
/// that is decided by [`classify_shell_item`], and some items are not a list even when
/// `SFGAO_FOLDER` is set (#1580). It does no real harm that the two disagree, because there is no
/// consumer that reads `DIRECTORY` of `attributes` (only `HIDDEN` / `REPARSE_POINT` and the display
/// of the attributes dialog and the attributes field are read).
///
/// The bits put here are not taken from the PKEY, so **the SFGAO side must always be able to
/// supply them**. That equation is pinned by `namespace_owned_bits_are_all_supplied_by_sfgao`.
const NAMESPACE_OWNED_ATTRIBUTES: u32 =
    FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;

/// The value properties read from a shell item (#1571). If they cannot be obtained they stay at
/// the defaults (size 0 / no date / no real attributes), which is the same behavior as at the time
/// of #1564.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ShellItemProperties {
    size: u64,
    last_modified: Option<SystemTime>,
    /// The creation time (#1500). Taken from `PKEY_DateCreated`.
    ///
    /// **`GetValue` is called one more time but the difference is not measurable.** Best-of-5 of
    /// `list_directory` on a folder of 547 items was 19.34ms with 4 properties and 19.30ms with 3
    /// properties (the version that does not read this value), and the run-to-run variation of the
    /// same 4-property version was 19.3–21.4ms (measured 2026-08-17). Opening the store still
    /// happens once, and the dominant term lies in opening the store.
    created: Option<SystemTime>,
    /// The raw value of `PKEY_FileAttributes` (including [`INVALID_FILE_ATTRIBUTES`]). **Do not
    /// filter here** — the decision of what to put into `attributes` is gathered in the one place
    /// [`merge_attributes`]. Filtering earlier would hide the decision inside a function that
    /// touches COM and put it out of reach of pure-function tests.
    real_attributes: Option<u32>,
}

/// Merges the attributes derived from SFGAO with the real attributes (#1571). **This function
/// alone decides what goes into `FileItem::attributes`.**
///
/// What is taken from the real attributes is the bits other than [`NAMESPACE_OWNED_ATTRIBUTES`] —
/// `READONLY`, `ARCHIVE`, `REPARSE_POINT` and the like, which the shell's `SFGAO_*` cannot express,
/// come in here for the first time. [`INVALID_FILE_ATTRIBUTES`] is treated as if there was no
/// value.
fn merge_attributes(sfgao: u32, real_attributes: Option<u32>) -> u32 {
    let from_namespace = sfgao_to_file_attributes(sfgao);
    match real_attributes {
        Some(real) if real != INVALID_FILE_ATTRIBUTES => {
            from_namespace | (real & !NAMESPACE_OWNED_ATTRIBUTES)
        }
        _ => from_namespace,
    }
}

/// The reparse tag of an item whose real attributes have REPARSE_POINT set (#2407). 0 otherwise.
///
/// The shell's property store has no tag. `tag == 0` falls to the conservative side = the skipping
/// side in the recursive-walk judgment ([`FileItem::is_opaque_reparse_point`] /
/// [`FileItem::is_link_reparse_point`]), so without it a deduplicated file (`0x80000013`) drops out
/// of the total of the **folder size** (files are skipped by `is_link_reparse_point`). ShellFS
/// enumerates a real folder when a job descends, with the tab's FS as is, a folder selected on
/// `shell:Desktop` (the namespace root, which is not rewritten to Physical), the Recycle Bin, or a
/// search based at the Recycle Bin. Duplicate search and copy on the same route also come to enter
/// the candidates by tag, but ShellFS has no `open_read`, so they fail at the stage of reading the
/// contents (#2408).
///
/// The lookup is a local single-item fetch (one `FindFirstFileW`). **It also runs in `get_item`,
/// which is called from the UI thread**, so it is limited to the rows for which
/// [`needs_reparse_tag_lookup`] is true (with REPARSE, real path). If the lookup fails, 0 (the
/// conservative side).
fn reparse_tag_of(path: &Path, attributes: u32) -> u32 {
    if !needs_reparse_tag_lookup(path, attributes) {
        return 0;
    }
    crate::infrastructure::local_filesystem::query::get_item(path)
        .map(|item| item.reparse_tag)
        .unwrap_or(0)
}

/// Whether the row is worth looking up with [`reparse_tag_of`] (#2407). **It does not touch I/O.**
///
/// A row whose real attributes lack REPARSE_POINT (most of a list; the Recycle Bin can have
/// thousands of rows) and a namespace item whose parsing name is not an absolute path (`::{…}`) are
/// not looked up. Removing this cut-off would leave the lookup result at 0 and indistinguishable by
/// value, so it is pinned directly by `only_reparse_rows_with_a_real_path_are_looked_up`.
fn needs_reparse_tag_lookup(path: &Path, attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && path.is_absolute()
}

/// The cut-off for whether [`page_like_namespace_folder`] is worth measuring (#1580). **It does not
/// touch COM.**
///
/// Items with `SFGAO_FILESYSTEM` set — real folders, drives, the contents of the Recycle Bin — are
/// dropped here, so the great majority of a list steps on no additional COM call at all.
fn needs_page_like_probe(sfgao: u32) -> bool {
    sfgao & SFGAO_FOLDER.0 != 0 && sfgao & SFGAO_FILESYSTEM.0 == 0
}

/// Whether a Shell parsing name (`::{…}` / `shell:…`) points to a **real item on the file system**
/// (#2298).
///
/// This PC, Control Panel, Network and libraries lack `SFGAO_FILESYSTEM` and are false; those that
/// resolve to a real folder, such as `shell:Downloads` / `shell:SendTo`, are true. **A parsing name
/// that cannot be resolved is false** (the caller refuses it as "not a real folder").
///
/// It is called synchronously from the UI thread (menu variants, command entry). Resolution was
/// measured (2026-09-27) at 0.1–26ms. It holds its own [`ComScope`] so that it can be called from a
/// thread without COM initialization (a test) (on the UI thread, `S_FALSE` just increments and
/// decrements the reference count by 1).
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_is_filesystem(parsing_name: &str) -> bool {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM is already initialized by the `ComScope` right above (it can be used as is even
    //         on a thread already initialized in a different mode).
    let Some(item) = (unsafe { parse_shell_item(parsing_name) }) else {
        return false;
    };
    // SAFETY: item is a valid IShellItem COM object that was parsed successfully.
    unsafe {
        item.GetAttributes(SFGAO_FILESYSTEM)
            .is_ok_and(|attrs| attrs.0 & SFGAO_FILESYSTEM.0 != 0)
    }
}

/// Parses `parsing_name` to get an `IShellItem` (the common helper of
/// [`shell_location_is_filesystem`] and [`shell_location_filesystem_path`]). `None` if it cannot
/// be resolved.
///
/// # Safety
/// The caller must have initialized COM (`ComScope`).
unsafe fn parse_shell_item(parsing_name: &str) -> Option<IShellItem> {
    let wide: Vec<u16> = parsing_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a null-terminated UTF-16 string that stays alive during the call. By the
    //         caller's contract COM is initialized.
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok() }
}

/// If the place that a Shell parsing name (`::{…}` / `shell:…`) points to **corresponds to a real
/// folder on the file system**, returns its absolute path (#2299).
///
/// A place without `SFGAO_FILESYSTEM` (This PC, Control Panel, etc.) is `None`. Even with it, **a
/// place where `IShellItem::GetParent` fails (the root of the namespace) is `None`** —
/// `shell:Desktop` returns the real path `C:\Users\<u>\Desktop`, but it has no parent and its list
/// has This PC, the Recycle Bin and so on in it (measured 2026-09-28, 113 items vs 74 items in the
/// real folder), so it must not be normalized. `shell:ThisPCDesktopFolder` (parent = desktop) has
/// a parent, so it passes here.
///
/// Only the root is excluded, and "does the list match the real folder" is not examined.
/// `shell:Fonts` (153 items by family in the Shell vs 402 files in the real folder) and
/// `shell:History`, and the CLSID-joined form under This PC (`::{20D04FE0-…}\::{374DE290-…}` =
/// Downloads), also return a real path (measured 2026-09-28). An item of a library
/// (`…\Documents.library-ms`) lacks the FILESYSTEM bit, so it is `None`.
///
/// It holds its own [`ComScope`] so that it can be called from a thread without COM initialization.
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_filesystem_path(parsing_name: &str) -> Option<PathBuf> {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM is already initialized by the `ComScope` right above.
    let item = unsafe { parse_shell_item(parsing_name) }?;
    // SAFETY: item is a valid IShellItem COM object that was parsed successfully.
    let attrs = unsafe { item.GetAttributes(SFGAO_FILESYSTEM) }.ok()?;
    if attrs.0 & SFGAO_FILESYSTEM.0 == 0 {
        return None;
    }
    // SAFETY: item is a valid IShellItem. The return value is not used; only success or failure is
    //         looked at (judging whether there is a parent).
    unsafe { item.GetParent() }.ok()?;
    // SAFETY: item is a valid IShellItem. The PWSTR returned by GetDisplayName is allocated with
    //         CoTaskMemAlloc and released by [`pwstr_to_os_string`].
    let display = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    // SAFETY: A PWSTR exactly as per the contract of the GetDisplayName above.
    let path = PathBuf::from(unsafe { pwstr_to_os_string(display) });
    if path.is_absolute() { Some(path) } else { None }
}

/// If an alias in the `shell:` form points to a namespace place (the Recycle Bin, This PC, etc.),
/// returns the shell's own parsing name (the `::{CLSID}` form) (#2416).
///
/// `shell:RecycleBinFolder` opens the Recycle Bin list, but as a string a **check that compares by
/// parsing name**, such as [`is_recycle_bin_root_parsing_name`], is false, and restore, deletion
/// inside the Recycle Bin, and search based at the Recycle Bin did not work. Aligning to the
/// canonical form at the merge point of navigation avoids multiplying the checks per alias, and the
/// identity also lines up with the other consumers keyed by path (view settings, tree selection).
///
/// It returns a value only when all of the following hold (otherwise `None` = open as is):
///
/// - The input starts with `shell:`. A route that arrives as `::{…}` (tree, menu, jump list) is
///   already in canonical form, so COM is not pulled.
/// - `SIGDN_DESKTOPABSOLUTEPARSING` starts with `::{`. `shell:Desktop` returns a real path
///   (`C:\Users\<u>\Desktop`), so it is out of scope and is opened as the namespace root with
///   ShellFS as is (the same reason [`shell_location_filesystem_path`] excludes the root).
/// - It differs from the input.
///
/// Measured (2026-10-03): `shell:RecycleBinFolder` / `shell:recyclebinfolder` /
/// `shell:::{645FF040-…}` → `::{645FF040-5081-101B-9F08-00AA002F954E}`, `shell:MyComputerFolder` →
/// `::{20D04FE0-…}`, `shell:Libraries` → `::{031E4825-…}`, `shell:ControlPanelFolder` →
/// `::{26EE0668-…}\0`.
///
/// It holds its own [`ComScope`] so that it can be called from a thread without COM initialization.
///
/// [`ComScope`]: crate::infrastructure::com_scope::ComScope
pub fn shell_location_namespace_parsing_name(parsing_name: &str) -> Option<String> {
    if !parsing_name.starts_with("shell:") {
        return None;
    }
    let _com = crate::infrastructure::com_scope::ComScope::new();
    // SAFETY: COM is already initialized by the `ComScope` right above.
    let item = unsafe { parse_shell_item(parsing_name) }?;
    // SAFETY: item is a valid IShellItem. The PWSTR returned by GetDisplayName is allocated with
    //         CoTaskMemAlloc and released by [`pwstr_to_os_string`].
    let display = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.ok()?;
    // SAFETY: A PWSTR exactly as per the contract of the GetDisplayName above.
    let canonical = unsafe { pwstr_to_os_string(display) }.into_string().ok()?;
    (canonical.starts_with("::{") && canonical != parsing_name).then_some(canonical)
}

/// Whether this is a namespace folder that has `SFGAO_FOLDER` set but **has no contents to show as
/// a list** (a Control Panel applet; #1580).
///
/// # Why it cannot be decided by attributes
///
/// Measured (development machine, 2026-08-15; values from querying all 32 bits other than
/// `SFGAO_VALIDATE`):
///
/// | Item | SFGAO | Enumeration |
/// | --- | --- | --- |
/// | Power Options | `0xA0000004` | 0 items |
/// | Programs and Features | `0xA0000004` | 167 items |
///
/// **All bits of the two match.** They cannot be told apart even by the combination of
/// `SFGAO_BROWSABLE` / `FILESYSTEM` / `STORAGE`, nor by the registration of a default verb
/// (`HKCR\CLSID\{...}\Shell\Open\Command`; none for any of them in measurement). Explorer does not
/// run these, and **navigates and draws the applet's own view inside the frame** — that is, there
/// is no "Explorer rule" to imitate, and since NextFiler cannot host another place's view, opening
/// with the default verb is closer to the user's intent; that is the judgment here.
///
/// # What it is decided by
///
/// **"The detail columns are only the name column" and "the enumeration is 0 items".** Measured:
///
/// | Item | Columns | Enumeration |
/// | --- | ---: | ---: |
/// | Power Options / AutoPlay / Default Programs / Credential Manager | 1 | 0 |
/// | Control Panel (root) | 1 | 9 |
/// | Programs and Features / Devices and Printers / Windows Tools / This PC | 18 / 6 / 3 / 9 | >0 |
/// | Recycle Bin / Libraries / a real folder (both empty and non-empty) | 64 or more | both 0 and >0 |
///
/// The column count alone drags in the root of Control Panel (1 column but 9 items), and the
/// enumeration count alone drags in **an empty real folder and an empty Recycle Bin**. They are
/// told apart only when both are imposed.
///
/// The column headings are static information of the folder implementation, obtained by passing
/// `pidl = NULL` to `GetDetailsOf`, and do not depend on what is inside (64 columns even for an
/// empty real folder). So it **does not misfire on an empty Recycle Bin** — the Recycle Bin has
/// columns even when empty, and drops out first on the query for the 2nd column.
///
/// # Why the columns are looked at first (a requirement, not performance)
///
/// Enumeration is **very slow** in some namespaces. Measured (development machine, 2026-08-15):
///
/// | Item | Column query | Enumeration |
/// | --- | ---: | ---: |
/// | Network (`::{F02C1A0D-…}`) | 3.0ms | **2.24 seconds** (the result is 0 items) |
/// | Gallery | 19.5ms | 108.7ms |
/// | Recycle Bin | 0.03ms | 3.7ms |
///
/// [`FileSystem::get_item`] is also called from the UI thread (the #1571 / #881 family). Network is
/// a **non-file-system folder, and on this machine its enumeration is 0 items**, so an
/// implementation that measures the enumeration first would freeze the UI for 2 seconds or more and
/// also **be treated as a page and open Explorer** — two regressions at once. Looking at the
/// columns first and short-circuiting prevents both, so this order is not an optimization but a
/// requirement. The order is pinned by `the_listing_is_not_measured_once_columns_settle_it`.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn page_like_namespace_folder(item: &IShellItem) -> bool {
    // SAFETY: The caller's contract (a valid IShellItem, COM initialized).
    let has_columns = unsafe { has_details_columns(item) };
    // **The order is the requirement** (see "Why the columns are looked at first" above). If the
    // columns decide it, the enumeration is not measured.
    has_columns_and_listing_mean_a_page(has_columns, || {
        // SAFETY: The caller's contract (a valid IShellItem, COM initialized).
        unsafe { lists_nothing(item) }
    })
}

/// Synthesizes the answer from the two observations (#1580). **It does not touch COM, so only this
/// can be pinned by a truth table** — even if each part is measured to be correct with real COM,
/// getting the synthesis wrong makes it meaningless (put the gatekeeper at the unit that works).
///
/// | Columns | Enumeration | Example | Answer |
/// | --- | --- | --- | --- |
/// | none | 0 items | Power Options | page |
/// | none | 1 or more | Control Panel (root) | folder |
/// | yes | 0 items | an empty Recycle Bin, an empty library, an empty real folder | folder |
/// | yes | 1 or more | Programs and Features, This PC | folder |
fn has_columns_and_listing_mean_a_page(
    has_columns: bool,
    lists_nothing: impl FnOnce() -> bool,
) -> bool {
    !has_columns && lists_nothing()
}

/// Whether it has detail columns that are not the name (#1580). **It does not depend on what is
/// inside** — what `GetDetailsOf` is asked with `pidl = NULL` is the column heading, which
/// is static information of the folder implementation.
///
/// This is the ground for "does not misfire on an empty Recycle Bin". Even when empty, the Recycle
/// Bin returns `true` here and drops out first. Column counts measured (development machine,
/// 2026-08-15): Recycle Bin, libraries, real folders 64 or more / Programs and Features 18 /
/// This PC 9 / Control Panel applets 1.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn has_details_columns(item: &IShellItem) -> bool {
    // SAFETY: The caller's contract.
    let Ok(folder) = (unsafe { item.BindToHandler::<_, IShellFolder>(None, &BHID_SFObject) })
    else {
        // Cannot measure. **When it cannot be judged, fall to the side where it can be navigated**
        // — do not change from the current behavior (a directory if `SFGAO_FOLDER`).
        return true;
    };
    let Ok(folder2) = folder.cast::<IShellFolder2>() else {
        return true;
    };

    let mut details = Default::default();
    // SAFETY: A valid IShellFolder2. Asks for column 1 (the 2nd), and if it exists, it has
    //         something to show as a list.
    unsafe { folder2.GetDetailsOf(std::ptr::null(), 1, &mut details) }.is_ok()
}

/// Whether **the same enumeration route as `list_directory`** returns not even one item (#1580).
/// Because it is measured by the same route, an item judged "empty" here is always empty when
/// navigated into.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn lists_nothing(item: &IShellItem) -> bool {
    // SAFETY: The caller's contract.
    let Ok(children) = (unsafe { item.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) })
    else {
        // Cannot bind to the enumeration handler (the `0x80070490` side of #1572). It does not
        // become a list.
        return true;
    };
    let mut buf = [None; 1];
    let mut fetched = 0;
    // SAFETY: A valid IEnumShellItems. Looks only at whether one item can be obtained (does not
    //         count them all).
    !(unsafe { children.Next(&mut buf, Some(&mut fetched)) }.is_ok() && fetched == 1)
}

/// Decides the `FileType` of a shell item (#1564 / #1580). **The decision is in this one function**
/// — if `list_directory` and `get_item` gave different answers, the behavior would differ between
/// stepping in from a list and typing directly into the address bar.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn classify_shell_item(item: &IShellItem, sfgao: u32) -> FileType {
    if sfgao & SFGAO_FOLDER.0 == 0 {
        // Non-folders go to the execution route (`.lnk`, Internet Options, etc.).
        return FileType::ShellNamespace;
    }
    // SAFETY: The caller's contract. Only items that passed the cut-off make further COM calls.
    if needs_page_like_probe(sfgao) && unsafe { page_like_namespace_folder(item) } {
        return FileType::ShellNamespace;
    }
    FileType::Directory
}

/// Reads the value properties of a shell item (size, modified time, real file attributes) with a
/// single property store (#1571).
///
/// # Why it has to be [`GPS_FASTPROPERTIESONLY`]
///
/// For an item with no value, `GPS_DEFAULT` **goes to query the real item**. Measured on the
/// development machine's This PC (3 items), a single unreachable NAS drive blocked for **513ms**
/// (the same 3 items took 0ms with `GPS_FASTPROPERTIESONLY`). Enumeration runs on a worker thread,
/// but [`FileSystem::get_item`] is also called from the UI thread, so a route that steps on a slow
/// handler must not be made here (the #881 family).
///
/// # Why the property store is opened only once
///
/// `IShellItem2::GetUInt64` / `GetFileTime` / `GetUInt32` open the store internally for each
/// property. Measured on 547 Recycle Bin items, opening the store once and calling `GetValue` 3
/// times took 44ms, and the individual getters 64ms. In addition, the individual getters cannot
/// choose flags, so the delay above cannot be avoided.
///
/// **What determines the cost is not the number of `GetValue` calls but the number of times the
/// store is opened** (for the measurement when the 4th was added in #1500, see
/// [`ShellItemProperties::created`]). When adding a property, put it inside this function.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn read_item_properties(item: &IShellItem) -> ShellItemProperties {
    // SAFETY: By the caller's contract `item` is a valid COM object and COM is initialized.
    //         `cast` / `GetPropertyStore` return failures as a `Result`, so even a namespace with
    //         no values (Control Panel, etc.) just falls to the defaults. `PROPVARIANT` is released
    //         by RAII.
    unsafe {
        let Ok(item2) = item.cast::<IShellItem2>() else {
            return ShellItemProperties::default();
        };
        let Ok(store) = item2.GetPropertyStore::<IPropertyStore>(GPS_FASTPROPERTIESONLY) else {
            return ShellItemProperties::default();
        };

        let value = |key: &windows::Win32::Foundation::PROPERTYKEY| {
            store.GetValue(key).ok().filter(|v| !v.is_empty())
        };

        let size = value(&PKEY_Size)
            .and_then(|v| u64::try_from(&v).ok())
            .unwrap_or(0);

        let last_modified = value(&PKEY_DateModified)
            .and_then(|v| PropVariantToFileTime(&v, PSTF_UTC).ok())
            .and_then(filetime_to_system_time);

        let created = value(&PKEY_DateCreated)
            .and_then(|v| PropVariantToFileTime(&v, PSTF_UTC).ok())
            .and_then(filetime_to_system_time);

        let real_attributes = value(&PKEY_FileAttributes).and_then(|v| u32::try_from(&v).ok());

        ShellItemProperties {
            size,
            last_modified,
            created,
            real_attributes,
        }
    }
}

/// The supplier of the known server names added to the "Network" folder (#2561).
type NetworkHostsSupplier = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

pub struct ShellFileSystem {
    network_hosts: Option<NetworkHostsSupplier>,
}

impl Default for ShellFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellFileSystem {
    pub fn new() -> Self {
        Self {
            network_hosts: None,
        }
    }

    /// Adds the known servers returned by `supplier` as `\\HOST` rows to the enumeration result of
    /// the shell's "Network" folder (#2561). It is not called when enumerating other places.
    pub fn with_network_hosts(supplier: NetworkHostsSupplier) -> Self {
        Self {
            network_hosts: Some(supplier),
        }
    }

    /// Adds the known servers to the enumeration result `items` of `path` if it is the Network
    /// folder (#2561). A seam that does not use COM; `list_directory` passes through here right
    /// after the shell enumeration.
    fn supplement_listing(&self, path: &Path, items: Vec<FileItem>) -> Vec<FileItem> {
        match self.network_hosts.as_ref() {
            Some(supplier) if is_network_node(path) => {
                crate::infrastructure::known_network_hosts::merge_network_hosts(items, &supplier())
            }
            _ => items,
        }
    }
}

/// Whether `path` is the shell's "Network" folder itself.
fn is_network_node(path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        s.trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(NETWORK_SHELL_PARSING_NAME)
    })
}

/// Reads a PWSTR that a Shell API allocated with CoTaskMemAlloc as UTF-16 code units and
/// releases it with CoTaskMemFree. **No conversion is done here.**
///
/// # Why it does not return a `String` (#1789)
///
/// A Windows file name is a sequence of UTF-16 code units and **need not be valid UTF-16** (#1563).
/// This used to go as far as `String::from_utf16_lossy`, so **every display name** of `SIGDN_*`
/// uniformly collapsed a lone surrogate into `U+FFFD`. A display name may collapse, but the parsing
/// name (`SIGDN_DESKTOPABSOLUTEPARSING`) becomes
/// [`FileItem::path`](crate::domain::file_system::FileItem::path) — **the basis of the list's
/// identity**, so collapsing it points at a nonexistent path, and two items that differ only
/// in a lone surrogate become the same row.
///
/// So the **conversion for each purpose is left to the caller**, and this takes on only "read and
/// release". Display names go through [`pwstr_to_string`], parsing names through
/// [`pwstr_to_os_string`].
///
/// # Safety
/// - `pwstr` must be a pointer to a null-terminated UTF-16 string, allocated with CoTaskMemAlloc,
///   returned by a Shell API (GetDisplayName, etc.).
/// - If `pwstr` is null, an empty sequence is returned and nothing is released.
/// - After the call `pwstr` is released, so the same pointer must not be reused.
unsafe fn pwstr_to_wide(pwstr: windows::core::PWSTR) -> Vec<u16> {
    if pwstr.is_null() {
        return Vec::new();
    }
    let mut len = 0;
    // SAFETY: It has been confirmed that pwstr is non-null. It points to a null-terminated UTF-16
    //         array allocated by the Shell API with CoTaskMemAlloc, and pointer addition is within
    //         the valid range up to the null terminator.
    unsafe {
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: pwstr.0 points to a valid UTF-16 array of len elements.
    let units = unsafe { std::slice::from_raw_parts(pwstr.0, len) }.to_vec();
    // SAFETY: pwstr is a pointer allocated with CoTaskMemAlloc, so release it with CoTaskMemFree.
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _)) };
    units
}

/// A **display-only** read (lossy). Used for strings shown in name columns, dialogs and logs.
///
/// This must not be used for identity checks or for paths handed to an API (#1789) — for those use
/// [`pwstr_to_os_string`].
///
/// # Safety
/// The same as [`pwstr_to_wide`].
unsafe fn pwstr_to_string(pwstr: windows::core::PWSTR) -> String {
    // SAFETY: The caller guarantees the contract of pwstr.
    String::from_utf16_lossy(&unsafe { pwstr_to_wide(pwstr) })
}

/// A **lossless** read. The parsing name that goes into
/// [`FileItem::path`](crate::domain::file_system::FileItem::path) uses this one (#1789).
///
/// # Safety
/// The same as [`pwstr_to_wide`].
unsafe fn pwstr_to_os_string(pwstr: windows::core::PWSTR) -> std::ffi::OsString {
    use std::os::windows::ffi::OsStringExt;

    // SAFETY: The caller guarantees the contract of pwstr.
    std::ffi::OsString::from_wide(&unsafe { pwstr_to_wide(pwstr) })
}

impl FileSystem for ShellFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // `list_directory` now returns the parsing name losslessly (#1789), so the receiving side
        // also widens it directly from `OsStr`. Going through `String` would turn the lone
        // surrogate of a row path that came back here into `U+FFFD` and go resolve a place that
        // does not exist.
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // The lossy form used only for logs and error display (not used for identity).
        let path_str = path.to_string_lossy();

        // SAFETY: `wide_path` is a null-terminated UTF-16 string. The Shell APIs
        //         (SHCreateItemFromParsingName, BindToHandler, Next, GetDisplayName) must be called
        //         on a COM-initialized thread. Enumeration runs on a job worker thread, but that is
        //         STA-initialized by `ComScope` (`JobManager` acquires it on each thread). When
        //         called directly from the UI thread it is also initialized at startup. The PWSTR
        //         returned by each GetDisplayName is passed to pwstr_to_string, which handles it
        //         safely all the way to the release.
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    log::debug!("Failed to parse shell path {path_str}: {e}");
                    AppError::PathNotFound(path_str.to_string())
                })?;

            // Some items cannot be bound to an enumeration handler (#1572). **Switching to
            // `BHID_SFObject` → `IShellFolder::EnumObjects` does not change the result** — across
            // more than 120 items under the desktop, whether each route works and the counts
            // matched exactly, and there was not a single namespace that passes on only one of them
            // (measured 2026-08-12). So we have no second route and decide here that it is
            // unsupported.
            //
            // A raw COM message is no next move for the user, so it is not wrapped in `Io`;
            // it becomes a `ShellEnumUnsupported` (toast) carrying only the display name. The
            // HRESULT is left in the log for diagnosis.
            let enum_items: IEnumShellItems =
                item.BindToHandler(None, &BHID_EnumItems).map_err(|e| {
                    log::warn!(
                        "BindToHandler(BHID_EnumItems) failed for {}: {} (0x{:08X})",
                        path_str,
                        e.message(),
                        e.code().0
                    );
                    AppError::ShellEnumUnsupported(
                        self.get_display_name_of_item(&item)
                            .unwrap_or_else(|| path_str.to_string()),
                    )
                })?;

            let mut items = Vec::new();
            let mut child_item = [None; 1];
            let mut fetched = 0;

            while enum_items.Next(&mut child_item, Some(&mut fetched)).is_ok() && fetched == 1 {
                if let Some(ref child) = child_item[0] {
                    // For a Recycle Bin item `SIGDN_NORMALDISPLAY` returns **the full path before
                    // deletion** (measured). What we want in the name column is only the file name,
                    // so `SIGDN_PARENTRELATIVEFORUI` is used. In other namespaces such as This PC,
                    // the two were confirmed by measurement to be the same string
                    // (`Local Disk (C:)`). To prepare for a namespace that does not return it, fall
                    // back to `SIGDN_NORMALDISPLAY`.
                    //
                    // SAFETY: When GetDisplayName succeeds, the returned PWSTR is a null-terminated
                    //         UTF-16 string allocated with CoTaskMemAlloc. On failure it is null().
                    //         pwstr_to_string takes care of the null check, conversion and release.
                    let name = pwstr_to_string(
                        child
                            .GetDisplayName(SIGDN_PARENTRELATIVEFORUI)
                            .or_else(|_| child.GetDisplayName(SIGDN_NORMALDISPLAY))
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    // The parsing name becomes `FileItem::path` = **the basis of the list's
                    // identity**, so it is received losslessly as an `OsString` (#1789). Unlike the
                    // display name `name`, making this lossy would make an item with a lone
                    // surrogate (#1563) point at a path that does not exist, and two items that
                    // differ only in the surrogate would collapse into the same row.
                    //
                    // SAFETY: The same conditions as `name` above (SIGDN_DESKTOPABSOLUTEPARSING for
                    //         the parsing name).
                    let parsing_name = pwstr_to_os_string(
                        child
                            .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                            .unwrap_or(windows::core::PWSTR::null()),
                    );

                    let mut sfgao = SFGAO_FLAGS(0);
                    if let Ok(attrs) = child.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                        sfgao = attrs;
                    }

                    // SAFETY: `child` is a valid IShellItem returned by the enumeration (inside the
                    //         outer unsafe block).
                    let file_type = classify_shell_item(child, sfgao.0);

                    // Size, modified time, creation time (#1500), real file attributes (#1571). A
                    // namespace with no values falls to the defaults (0 / None / None / no real
                    // attributes).
                    let props = read_item_properties(child);

                    // The contract of `FileItem::attributes` is FILE_ATTRIBUTE_*, so convert it.
                    // Putting SFGAO in raw would make `SFGAO_CANMOVE` (0x2) treated as hidden
                    // (#1564).
                    let attributes = merge_attributes(sfgao.0, props.real_attributes);
                    let path = PathBuf::from(parsing_name);
                    let reparse_tag = reparse_tag_of(&path, attributes);
                    items.push(
                        FileItem::new(
                            name,
                            path,
                            file_type,
                            props.size,
                            props.last_modified,
                            attributes,
                        )
                        .with_created(props.created)
                        .with_reparse_tag(reparse_tag),
                    );
                }
            }

            sink.push_batch(self.supplement_listing(path, items));
            Ok(())
        }
    }

    fn exists(&self, path: &Path) -> bool {
        // Do not go through `String` (#1789 / #1563).
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // SAFETY: `wide_path` is a null-terminated UTF-16 string.
        //         SHCreateItemFromParsingName must be called on a COM-initialized thread, and this
        //         app's main thread is initialized with CoInitializeEx at startup.
        unsafe {
            let res: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None);
            res.is_ok()
        }
    }

    fn filesystem_location(&self, path: &Path) -> Option<PathBuf> {
        shell_location_filesystem_path(path.to_str()?)
    }

    fn namespace_parsing_name(&self, path: &Path) -> Option<PathBuf> {
        shell_location_namespace_parsing_name(path.to_str()?).map(PathBuf::from)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        Some(self)
    }

    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // Do not go through `String` (#1789 / #1563).
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());

        // SAFETY: `wide_path` is a null-terminated UTF-16 string.
        //         SHCreateItemFromParsingName must be called on a COM-initialized thread, and this
        //         app's main thread is initialized with CoInitializeEx at startup.
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
                .map_err(|e| {
                    log::debug!("Failed to parse shell path {}: {e}", path.display());
                    AppError::PathNotFound(path.to_string_lossy().to_string())
                })?;

            let name = self.get_display_name_of_item(&item).unwrap_or_default();

            let mut sfgao = SFGAO_FLAGS(0);
            if let Ok(attrs) = item.GetAttributes(SFGAO_FLAGS(SFGAO_QUERY_MASK)) {
                sfgao = attrs;
            }

            // SAFETY: `item` is a valid IShellItem that was parsed successfully (inside the outer
            //         unsafe block).
            let file_type = classify_shell_item(&item, sfgao.0);

            let props = read_item_properties(&item);

            // Convert to FILE_ATTRIBUTE_* for the same reason as `list_directory` (#1564 / #1571).
            let attributes = merge_attributes(sfgao.0, props.real_attributes);
            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                file_type,
                props.size,
                props.last_modified,
                attributes,
            )
            .with_created(props.created)
            .with_reparse_tag(reparse_tag_of(path, attributes)))
        }
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        // Do not go through `String` (#1789 / #1563). The display name returned may be lossy, but
        // the **key used to look it up** pulls a different item unless it is lossless.
        let wide_path = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        // SAFETY: `wide_path` is a null-terminated UTF-16 string.
        //         SHCreateItemFromParsingName must be called on a COM-initialized thread, and this
        //         app's main thread is initialized with CoInitializeEx at startup.
        unsafe {
            let item: IShellItem =
                match SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) {
                    Ok(item) => item,
                    Err(_) => return None,
                };
            self.get_display_name_of_item(&item)
        }
    }
}

impl ShellFileSystem {
    /// Gets the display name from an IShellItem and converts it to a String.
    ///
    /// # Safety
    /// `item` must be a valid IShellItem COM object.
    /// COM must be initialized.
    unsafe fn get_display_name_of_item(&self, item: &IShellItem) -> Option<String> {
        // SAFETY: item is a valid IShellItem COM object. The PWSTR returned by GetDisplayName is a
        //         null-terminated UTF-16 string allocated with CoTaskMemAlloc (null() on failure).
        let pswz_name = unsafe {
            item.GetDisplayName(SIGDN_NORMALDISPLAY)
                .unwrap_or(windows::core::PWSTR::null())
        };
        if pswz_name.is_null() {
            return None;
        }
        // SAFETY: It has been confirmed that pswz_name is non-null. It is a null-terminated UTF-16
        //         string allocated with CoTaskMemAlloc, so pass it to pwstr_to_string to convert,
        //         release it safely.
        Some(unsafe { pwstr_to_string(pswz_name) })
    }

    fn shell_execute(
        &self,
        path: &Path,
        verb: Option<windows::core::PCWSTR>,
        window: Option<isize>,
        show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    ) -> Result<(), AppError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::core::PCWSTR;

        // Do not go through `String` (#1789 / #1563). For the same reason that `show_properties`
        // already does so on the `local_filesystem::shell_action` side, both the parsing name and
        // the real path are passed with the lone surrogate preserved.
        let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
        let hwnd = window.map(|w| HWND(w as *mut _));

        // SAFETY: `path_wide` is a null-terminated UTF-16 string. When verb is Some, it is also a
        //         static null-terminated string generated by the `windows::core::w!()` macro.
        //         ShellExecuteW must be called on a COM-initialized thread, and this app's main
        //         thread is initialized with CoInitializeEx at startup.
        unsafe {
            let result = ShellExecuteW(
                hwnd,
                verb.unwrap_or(PCWSTR::null()),
                PCWSTR(path_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                show_cmd,
            );

            if result.0 as usize <= 32 {
                return Err(AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-shell-failed",
                        format!("ShellExecuteW failed with error code: {:?}", result.0),
                    )
                    .into_io(std::io::ErrorKind::Other),
                ));
            }
        }
        Ok(())
    }
}

/// Search based at the Recycle Bin (#1586).
///
/// This FS takes on **only the Recycle Bin**; the other shell namespaces (This PC / Network /
/// Control Panel) remain, as before, "Cannot search from this location". The Recycle Bin is
/// treated specially because it is **the only place where the original name can be seen only
/// through the shell** — the real item has an obscure name like `C:\$Recycle.Bin\…\$R0AK2OO.txt`,
/// and scanning with the local FS cannot find the target file by name (the measurement table in
/// #1564).
///
/// # Why it enumerates flat instead of recursing
///
/// **The unit that can be restored is only an item directly under the Recycle Bin** (the `undelete`
/// verb is an operation on one deleted entry and does not exist for the files in it). Descending
/// into a deleted folder would line up items that "appear in the list but cannot be restored" and
/// recreate the "can be pressed but bears no fruit" state that #1326 eliminated. The Recycle Bin
/// search of Explorer is flat as well.
impl SearchableFileSystem for ShellFileSystem {
    /// True only when the base is **the Recycle Bin itself** and **the conditions are ones that a
    /// flat enumeration alone can answer**.
    ///
    /// What is under it (`::{645FF040-…}\DeletedFolder`) is not taken on. **This form is currently
    /// created from nowhere and the shell does not resolve it either** (measured in #1604;
    /// `the_shell_does_not_resolve_a_path_below_the_bin`), but the reason it is not taken on is not
    /// about the form but that **the unit that can be restored is only directly under the Recycle
    /// Bin** — it is the direct entry that has the `undelete` verb, and the contents of a deleted
    /// folder cannot be restored individually. Even if the shell comes to return parsing names
    /// below it in the future, letting it through here would line up items that "appear in the list
    /// but cannot be restored" (a review finding on PR#1603). The check is gathered into
    /// [`is_recycle_bin_root_parsing_name`].
    ///
    /// The conditions not taken on, and why:
    ///
    /// - `content:` — a shell item has no read route (`open_read`).
    /// - `empty:folders` — "effectively empty" cannot be decided without looking at the recursive
    ///   structure below.
    ///
    /// `after:` (`modified_since`) is **now taken on as of #1571**. At the time of #1564
    /// `last_modified` was always `None`, and
    /// [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher) drops every item as "an item
    /// whose modified time cannot be obtained cannot be confirmed to satisfy the condition", so
    /// taking it on gave **silently 0 items**. Now a value comes in from `PKEY_DateModified`
    /// ([`read_item_properties`]), so the very ground for refusing it is gone.
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        // It is fine to keep going through `String` here (#1789). The only counterpart to match is
        // the ASCII parsing name (`::{645FF040-…}`), so a path containing a lone surrogate does not
        // match whether it collapses or not = the answer does not change. This is a **check of
        // form**, not an identity check.
        if !is_recycle_bin_root_parsing_name(&base.to_string_lossy()) {
            return false;
        }
        query.content.is_empty() && !query.empty_folders
    }

    /// Enumerates the Recycle Bin one level only and streams it to the sink.
    ///
    /// The contract is that the caller (the `FilteringSink` of `SearchFileSystem`) checks the
    /// conditions with [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher), so this hands
    /// them on as is without narrowing. It returns in one batch, the same as `list_directory`
    /// (measured 0.3 seconds for over 3300 items, #1564).
    fn search(
        &self,
        base: &Path,
        _query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.list_directory(base, sink, cancel)
    }
}

impl ShellActionFileSystem for ShellFileSystem {
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            None,
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    }

    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        self.shell_execute(
            path,
            Some(windows::core::w!("edit")),
            window,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
        )
    }

    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        // The `properties` verb cannot be started with `ShellExecuteW` (`SE_ERR_NOASSOC`, #1514).
        // The implementation is shared with the local FS. That side resolves the parsing name to a
        // PIDL and then opens it with `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST`, so the path form
        // here (the parsing name of `SIGDN_DESKTOPABSOLUTEPARSING`) can be passed as is.
        crate::infrastructure::local_filesystem::shell_action::show_properties(path, window)
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        // The implementation is a pure path-based process shared with the local FS (the undelete
        // verb of IContextMenu, #563).
        crate::infrastructure::local_filesystem::shell_action::restore_items(paths, window)
    }

    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        // The target is the Recycle Bin itself and does not depend on where this FS currently has
        // open (#1326).
        crate::infrastructure::local_filesystem::shell_action::restore_all_items(window)
    }

    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        crate::infrastructure::local_filesystem::shell_action::empty_recycle_bin(window)
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // The implementation is a pure path-based process shared with the local FS (the delete verb
        // of IContextMenu, #1600).
        crate::infrastructure::local_filesystem::shell_action::delete_recycle_bin_items(
            paths, window,
        )
    }
}

/// Tests that hit the real shell namespace (#1572).
///
/// The enumeration route of this FS (`SHCreateItemFromParsingName` → `BindToHandler` → `Next`) had
/// not been stepped on by a single test. That is why, in both #1564 and #1572, no one could tell
/// what was happening until the API was hit directly on a real machine. What is exercised here is
/// the COM implementation, so only **a namespace every Windows has** (This PC) and **failures
/// that do not depend on the namespace** (a plain file, a nonexistent CLSID) are targeted.
#[cfg(test)]
mod live_shell_tests {
    use super::*;
    use crate::domain::file_system::collect_directory;
    use crate::infrastructure::com_scope::ComScope;

    /// This PC (`::{20D04FE0-...}`). There is no Windows without any drive, so it always returns at
    /// least one item.
    const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

    /// The string that was claimed to be "not enumerable" when #1572 was filed. A **CLSID that does
    /// not exist in the shell**, for which `SHCreateItemFromParsingName` fails with `E_INVALIDARG`
    /// (i.e. it ends before the enumeration handler). The real Control Panel is
    /// `::{26EE0668-A00A-44D7-9371-BEB064C98683}`, which can be enumerated normally with 9 items.
    /// If a parsing name that does not exist gets mixed into the test fixtures, this mix-up recurs
    /// (→ the fixture comment in `filesystem_router.rs`).
    const NONEXISTENT_CLSID: &str = "::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}";

    #[test]
    fn shell_fs_does_not_supplement_other_locations() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _com = ComScope::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let fs = ShellFileSystem::with_network_hosts(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            vec!["nas".to_string()]
        }));
        let items = collect_directory(&fs, Path::new(THIS_PC)).expect("This PC can be enumerated");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the supplier was called for something other than Network"
        );
        assert!(
            items
                .iter()
                .all(|i| !i.path.to_string_lossy().starts_with(r"\\")),
            "a supplemented row got mixed in"
        );
    }

    #[test]
    fn this_pc_enumerates_at_least_one_drive() {
        let _com = ComScope::new();
        let items = collect_directory(&ShellFileSystem::new(), Path::new(THIS_PC))
            .expect("This PC can be enumerated");
        assert!(
            !items.is_empty(),
            "no child of This PC (a drive) is returned"
        );
    }

    #[test]
    fn plain_file_is_reported_as_not_enumerable() {
        let _com = ComScope::new();
        // A plain file can be parsed as an `IShellItem` but cannot be bound to an enumeration
        // handler (measured 0x80004005). It is treated as unsupported, not as an `Io` carrying a
        // raw COM message.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("not_a_folder.txt");
        std::fs::write(&file, b"x").expect("write");

        let err = collect_directory(&ShellFileSystem::new(), &file)
            .expect_err("a file cannot be enumerated");
        assert!(
            matches!(err, AppError::ShellEnumUnsupported(_)),
            "it is treated as unsupported (what was obtained is {err:?})"
        );
        // What goes into the message is the display name. The parsing name (full path) is not put
        // out as is.
        //
        // The extension must not be pinned. `SIGDN_NORMALDISPLAY` follows Explorer's "Hide
        // extensions for known file types" setting, so a known extension (`.txt`) is dropped
        // depending on the environment (hidden by default, shown on this development machine).
        // Pinning it would make the test split on that setting.
        let AppError::ShellEnumUnsupported(name) = err else {
            unreachable!()
        };
        assert!(
            name.starts_with("not_a_folder") && !name.contains('\\'),
            "the display name is carried (what was obtained is {name:?})"
        );
    }

    /// Confirms that the size, modified time and real file attributes are carried by the real API
    /// (#1571).
    ///
    /// The base is **not the Recycle Bin** because if it is empty the test goes green without
    /// verifying a single item (CI is `windows-latest`, so it is always empty). With a temporary
    /// folder we can decide the contents ourselves. The values of the Recycle Bin itself are
    /// confirmed by in-app verification.
    #[test]
    fn listing_carries_size_modified_and_real_attributes() {
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("sized.bin");
        std::fs::write(&file, vec![0_u8; 4096]).expect("write");
        // Read-only is an attribute decided never to be mapped from `SFGAO_READONLY` (#1565). If it
        // is set here, the value came from the real attribute (`PKEY_FileAttributes`).
        let mut perms = std::fs::metadata(&file).expect("metadata").permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).expect("set readonly");

        let items = collect_directory(&ShellFileSystem::new(), dir.path())
            .expect("a normal folder can be enumerated via the shell too");
        // The display name follows Explorer's "Hide extensions for known file types" setting, so
        // extension must not be pinned (the same reason as
        // `plain_file_is_reported_as_not_enumerable`).
        let item = items
            .iter()
            .find(|i| i.name.starts_with("sized"))
            .unwrap_or_else(|| panic!("the placed file was not returned: {items:?}"));

        assert_eq!(item.size, 4096, "the size is carried");
        let modified = item.last_modified.expect("the modified time is carried");
        let age = SystemTime::now()
            .duration_since(modified)
            .expect("the modified time is before now");
        assert!(
            age.as_secs() < 600,
            "it is the time of the file just written"
        );

        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        assert_eq!(
            item.attributes & FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_READONLY,
            "the real attribute (read-only) is carried"
        );
        assert!(!item.is_hidden(), "it is not hidden");
        assert_ne!(item.attributes, INVALID_FILE_ATTRIBUTES);

        // `get_item` goes through the same route (fixing only the enumeration side would leave it
        // half-fixed).
        let single = ShellFileSystem::new().get_item(&file).expect("get_item");
        assert_eq!(single.size, item.size);
        assert_eq!(single.last_modified, item.last_modified);
        assert_eq!(single.attributes, item.attributes);

        // Put it back so that the TempDir cleanup does not fail because of read-only.
        let mut perms = std::fs::metadata(&file).expect("metadata").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&file, perms).expect("clear readonly");
    }

    /// The enumeration of a real folder carries the reparse tag (#2407). In both the list and
    /// `get_item`.
    ///
    /// The property store has no tag, so without it `tag == 0` falls to the conservative side (the
    /// skipping side) in the walk's judgment, and a deduplicated file drops out of the folder size
    /// of a folder selected on `shell:Desktop` or the Recycle Bin. It also checks that link-type
    /// tags (AF_UNIX) and junctions still remain on the skipping side as before, with the real tag
    /// carried (a mix-up that makes every tag transparent fails here). Reading a file with a
    /// synthetic tag gives 1920, so the contents are not read.
    ///
    /// Fails when: [`reparse_tag_of`] is removed, or called for only one of the list / the single
    /// item.
    #[test]
    fn listing_carries_the_reparse_tag_of_real_items() {
        use crate::tests::links::{make_junction, set_reparse_tag};
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let dedup = dir.path().join("dedup.bin");
        let unix = dir.path().join("afunix.bin");
        let target = dir.path().join("target");
        let junction = dir.path().join("junction");
        std::fs::write(&dedup, b"x").expect("dedup file");
        std::fs::write(&unix, b"x").expect("afunix file");
        std::fs::create_dir(&target).expect("target dir");
        set_reparse_tag(&dedup, 0x8000_0013);
        set_reparse_tag(&unix, 0x8000_0023);
        make_junction(&junction, &target);

        let fs = ShellFileSystem::new();
        let items = collect_directory(&fs, dir.path())
            .expect("a temporary folder can be enumerated via the shell too");
        // The display name follows the extension display setting, so look it up by prefix (the same
        // reason as the test above).
        let find = |prefix: &str| {
            items
                .iter()
                .find(|i| i.name.starts_with(prefix))
                .unwrap_or_else(|| panic!("{prefix} is not in the list: {items:?}"))
                .clone()
        };
        let check = |d: &FileItem, u: &FileItem, j: &FileItem, via: &str| {
            assert!(
                d.is_reparse_point(),
                "{via}: REPARSE_POINT of the real attribute is carried"
            );
            assert_eq!(d.reparse_tag, 0x8000_0013, "{via}");
            assert!(
                !d.is_opaque_reparse_point(),
                "{via}: deduplication is carried by the walk"
            );
            assert_eq!(u.reparse_tag, 0x8000_0023, "{via}");
            assert!(u.is_opaque_reparse_point(), "{via}: AF_UNIX is skipped");
            assert_eq!(j.reparse_tag, 0xA000_0003, "{via}");
            assert!(
                j.is_link_reparse_point(),
                "{via}: do not descend into a junction"
            );
        };
        check(
            &find("dedup"),
            &find("afunix"),
            &find("junction"),
            "list_directory",
        );
        let get = |p: &Path| fs.get_item(p).expect("get_item");
        check(&get(&dedup), &get(&unix), &get(&junction), "get_item");
    }

    /// The creation time (#1500) comes from `PKEY_DateCreated` and is **not a copy of the modified
    /// time**.
    ///
    /// The value is checked against `std::fs::Metadata::created()`, a route separate from the
    /// shell's property store. The key point is that **the modified time is rewritten to 10 years
    /// ago to separate the two**, and a mix-up filling `props.created` with `props.last_modified`
    /// fails here. Just creating and writing puts the creation time and modified time in the same
    /// second, so even with the mix-up the values match and **the mutation passes green**
    /// (measured).
    ///
    /// The reason the base is a temporary folder is the same as in the test above (the Recycle Bin
    /// is always empty in CI).
    #[test]
    fn listing_carries_the_creation_time_from_the_property_store() {
        let _com = ComScope::new();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("created.bin");
        std::fs::write(&file, b"x").expect("write");

        // Shift only the modified time far into the past (do not touch the creation time).
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(10 * 365 * 24 * 60 * 60);
        crate::infrastructure::local_filesystem::crud::update_timestamps(
            &file,
            None,
            Some(long_ago),
            None,
            None,
        )
        .expect("rewriting the modified time");

        let truth = std::fs::metadata(&file)
            .expect("metadata")
            .created()
            .expect("NTFS has a creation time");

        let items = collect_directory(&ShellFileSystem::new(), dir.path()).expect("enumeration");
        let item = items
            .iter()
            .find(|i| i.name.starts_with("created"))
            .unwrap_or_else(|| panic!("the placed file was not returned: {items:?}"));

        // The property store may round to second precision, so the check uses a 2-second window
        // (with a 10-year gap, that is narrow enough to tell whether it is a copy of the modified
        // time).
        let shell_created = item.created.expect("the creation time is carried");
        let diff = shell_created
            .duration_since(truth)
            .or_else(|_| truth.duration_since(shell_created))
            .expect("the difference in one direction or the other can be taken");
        assert!(
            diff.as_secs() <= 2,
            "the creation time deviates from the answer of the other API: {diff:?}"
        );
        assert_ne!(
            item.created, item.last_modified,
            "the creation time is a copy of the modified time"
        );

        // `get_item` goes through the same route (fixing only the enumeration side would leave it
        // half-fixed).
        let single = ShellFileSystem::new().get_item(&file).expect("get_item");
        assert_eq!(single.created, item.created);
    }

    /// **The drives of This PC must not carry the real attributes** (#1571). The real attribute of
    /// `C:` is `0x16` (HIDDEN|SYSTEM|DIRECTORY), and a DVD drive with no media and an unreachable
    /// NAS return `0xFFFFFFFF` (both measured 2026-08-13). Passing them through would make the
    /// drives vanish from This PC when hidden files are not shown.
    #[test]
    fn drives_never_carry_hidden_or_the_failure_value() {
        let _com = ComScope::new();
        let items = collect_directory(&ShellFileSystem::new(), Path::new(THIS_PC))
            .expect("This PC can be enumerated");
        assert!(
            !items.is_empty(),
            "no child of This PC (a drive) is returned"
        );
        for item in &items {
            assert!(!item.is_hidden(), "{:?} is treated as hidden", item.name);
            assert_ne!(
                item.attributes, INVALID_FILE_ATTRIBUTES,
                "{:?} carries the failure value of GetFileAttributesW",
                item.name
            );
        }
    }

    /// The bit that separates the Shell (This PC) that the compare mark / bulk apply refuses from
    /// the Shell (`shell:Personal` = Documents) that it accepts (#2298). A parsing name that cannot
    /// be resolved falls to the "not a real item" side.
    #[test]
    fn filesystem_bit_splits_namespaces_from_real_folders() {
        assert!(!shell_location_is_filesystem(THIS_PC));
        assert!(!shell_location_is_filesystem(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}"
        ));
        assert!(shell_location_is_filesystem("shell:Personal"));
        assert!(!shell_location_is_filesystem(NONEXISTENT_CLSID));
    }

    /// Only places that resolve to a real folder return an absolute path (#2299). `shell:Desktop`
    /// has `SFGAO_FILESYSTEM` set but is the root of the namespace (`GetParent` fails), so it is
    /// excluded — removing this would normalize even places whose list does not match the real
    /// folder (where This PC, the Recycle Bin and so on are lined up) to Physical.
    #[test]
    fn filesystem_location_resolves_known_folders_but_not_the_desktop_root() {
        let resolved =
            shell_location_filesystem_path("shell:Downloads").expect("Downloads is a real folder");
        assert!(resolved.is_absolute());
        assert!(
            resolved.is_dir(),
            "{resolved:?} should be an existing directory"
        );

        assert!(
            shell_location_filesystem_path("shell:Desktop").is_none(),
            "the desktop is the root of the namespace, so it must not be normalized"
        );
        assert!(shell_location_filesystem_path(THIS_PC).is_none());
        assert!(shell_location_filesystem_path(RECYCLE_BIN).is_none());
        assert!(shell_location_filesystem_path("shell:Libraries").is_none());
        assert!(shell_location_filesystem_path(NONEXISTENT_CLSID).is_none());
        assert!(
            shell_location_filesystem_path(
                r"::{031E4825-7B94-4DC3-B131-E946B44C8DD5}\Documents.library-ms"
            )
            .is_none(),
            "a library item is a composition of several real folders and lacks the FILESYSTEM bit"
        );

        // Only the root is excluded. Places whose list shape differs from the Shell, and the
        // CLSID-joined form under This PC, also resolve to a real path. `WINDIR` is `C:\WINDOWS`
        // and the Shell is `C:\Windows`, so the spellings split; compare with case folded.
        let fonts = shell_location_filesystem_path("shell:Fonts")
            .expect("Fonts is normalized to the real folder (a per-file list)");
        let windir = std::env::var("WINDIR").expect("WINDIR");
        assert!(
            fonts
                .to_string_lossy()
                .eq_ignore_ascii_case(&format!(r"{windir}\Fonts")),
            "{fonts:?}"
        );
        assert_eq!(
            shell_location_filesystem_path(
                r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{374DE290-123F-4565-9164-39C4925E467B}"
            ),
            Some(resolved.clone()),
            "Downloads under This PC is the same real path as shell:Downloads"
        );

        // The same answer comes via ShellFileSystem::filesystem_location (through the FileSystem
        // trait) too.
        let fs = ShellFileSystem::new();
        assert_eq!(
            fs.filesystem_location(Path::new("shell:Downloads")),
            shell_location_filesystem_path("shell:Downloads")
        );
    }

    /// If a `shell:` alias points to a namespace place, it is mapped to the `::{CLSID}` form
    /// (#2416). Unless the alias of the Recycle Bin **matches** the Recycle Bin's parsing name,
    /// restore, deletion and search that ride on `is_recycle_bin` do not work.
    #[test]
    fn namespace_parsing_name_maps_shell_aliases_to_the_clsid_form() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

        for alias in [
            "shell:RecycleBinFolder",
            "shell:recyclebinfolder",
            "shell:::{645FF040-5081-101B-9F08-00AA002F954E}",
        ] {
            let canonical = shell_location_namespace_parsing_name(alias);
            assert!(
                canonical
                    .as_deref()
                    .is_some_and(is_recycle_bin_root_parsing_name),
                "{alias} should map to the Recycle Bin's parsing name (what was obtained is {canonical:?})"
            );
        }
        assert!(
            shell_location_namespace_parsing_name("shell:MyComputerFolder")
                .is_some_and(|s| s.eq_ignore_ascii_case(THIS_PC)),
        );

        // Places that return a real path (the namespace root, a real folder) are out of scope.
        assert_eq!(shell_location_namespace_parsing_name("shell:Desktop"), None);
        assert_eq!(
            shell_location_namespace_parsing_name("shell:Downloads"),
            None
        );
        // An input already in canonical form stays as is without pulling COM (it lacks a leading
        // `shell:`).
        assert_eq!(
            shell_location_namespace_parsing_name(RECYCLE_BIN_PARSING_NAME),
            None
        );
        assert_eq!(
            shell_location_namespace_parsing_name("shell:NoSuchKnownFolder2416"),
            None
        );

        // The same answer comes through the FileSystem trait too.
        let fs = ShellFileSystem::new();
        assert_eq!(
            fs.namespace_parsing_name(Path::new("shell:RecycleBinFolder")),
            shell_location_namespace_parsing_name("shell:RecycleBinFolder").map(PathBuf::from)
        );
    }

    #[test]
    fn nonexistent_clsid_fails_at_parse_not_at_enumeration() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let path = Path::new(NONEXISTENT_CLSID);

        assert!(
            !fs.exists(path),
            "exists() is false for a nonexistent CLSID"
        );
        let err = collect_directory(&fs, path).expect_err("cannot be enumerated");
        // It ends at the resolution of the parsing name, not at a bind failure of the enumeration
        // handler (`ShellEnumUnsupported`). The triage at the time #1572 was filed ("parsing
        // succeeds but only the bind fails") is refuted here.
        assert!(
            matches!(err, AppError::PathNotFound(_)),
            "it fails at the resolution of the parsing name (what was obtained is {err:?})"
        );
    }

    /// Control Panel (category view). The 9 categories can be enumerated (#1572).
    const CONTROL_PANEL: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
    /// The Recycle Bin. It has columns, so **even when empty** it is not treated as a page (#1580).
    const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
    /// The "Power Options" applet. `SFGAO_FOLDER` is set but the enumeration succeeds with 0 items
    /// (#1580).
    const POWER_OPTIONS_APPLET: &str =
        "::{26EE0668-A00A-44D7-9371-BEB064C98683}\\2\\::{025A5937-A6BE-4686-A844-36FE4BEC8B6D}";
    /// "Programs and Features". **SFGAO differs from the applet by not a single bit**, yet it
    /// returns 167 items (#1580).
    const PROGRAMS_AND_FEATURES: &str =
        "::{26EE0668-A00A-44D7-9371-BEB064C98683}\\8\\::{7B81BE6A-CE2B-4676-A29E-EB907A5126C5}";

    /// An applet that has no contents as a list is routed to the execution route, not navigation
    /// (#1580).
    ///
    /// The parsing name under a category (`\2\::{025A5937-...}`) cannot be resolved in some Windows
    /// editions, so it is verified **only in environments where it could be resolved**. The
    /// development machine always steps on it.
    #[test]
    fn a_control_panel_applet_is_not_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let path = Path::new(POWER_OPTIONS_APPLET);
        if !fs.exists(path) {
            eprintln!("skip: {POWER_OPTIONS_APPLET} cannot be resolved in this environment");
            return;
        }

        let item = fs
            .get_item(path)
            .expect("if it resolves, get_item passes too");
        assert_eq!(
            item.file_type,
            FileType::ShellNamespace,
            "treating an applet as a directory opens an empty folder"
        );

        // The answer must not split between the list route (`list_directory`) and the direct-typing
        // route (`get_item`).
        let parent = Path::new("::{26EE0668-A00A-44D7-9371-BEB064C98683}\\2");
        let listed = collect_directory(&fs, parent).expect("the category can be enumerated");
        let same = listed
            .iter()
            .find(|i| i.path == path)
            .expect("it is among the children of the category");
        assert_eq!(same.file_type, FileType::ShellNamespace);
    }

    /// Namespace folders that have contents are not dragged in (#1580).
    ///
    /// "Programs and Features" **matches the applet exactly in SFGAO** — that this is green is the
    /// evidence that the judgment is made on material other than attributes.
    #[test]
    fn namespace_folders_with_contents_stay_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();

        for parsing in [CONTROL_PANEL, RECYCLE_BIN, THIS_PC, PROGRAMS_AND_FEATURES] {
            let path = Path::new(parsing);
            if !fs.exists(path) {
                eprintln!("skip: {parsing} cannot be resolved in this environment");
                continue;
            }
            let item = fs
                .get_item(path)
                .expect("if it resolves, get_item passes too");
            assert_eq!(
                item.file_type,
                FileType::Directory,
                "{parsing} must be navigable"
            );
        }
    }

    /// **Does not drag in an empty real folder** (#1580). Judging by "enumerates to 0 items"
    /// alone is bound to break.
    #[test]
    fn an_empty_real_folder_stays_navigable() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let dir = tempfile::TempDir::new().expect("temp dir");

        let item = fs
            .get_item(dir.path())
            .expect("a real folder can be resolved");
        assert_eq!(item.file_type, FileType::Directory);
        assert!(
            collect_directory(&fs, dir.path())
                .expect("can be enumerated")
                .is_empty(),
            "this verification is meaningful only when the contents are empty"
        );
    }

    /// **Confirms the ground for "does not misfire on an empty Recycle Bin" without emptying the
    /// Recycle Bin** (#1580).
    ///
    /// Of the two parts of the judgment, the only one that does not depend on a count is the
    /// presence of columns. As long as this is `true`, the Recycle Bin stays a directory even when
    /// its contents become 0 items. Trying to verify with the count side (`lists_nothing`) **cannot
    /// be stepped on without emptying the Recycle Bin** — so it pokes only the static side, without
    /// setting up a premise that cannot be deleted on a real machine.
    #[test]
    fn containers_that_can_legitimately_be_empty_keep_their_columns() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();

        for parsing in [RECYCLE_BIN, CONTROL_PANEL, THIS_PC] {
            let path = Path::new(parsing);
            if !fs.exists(path) {
                eprintln!("skip: {parsing} cannot be resolved in this environment");
                continue;
            }
            let wide: Vec<u16> = parsing.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: Null-terminated UTF-16. COM is already initialized by `ComScope`.
            let item: IShellItem =
                unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
                    .expect("can be resolved");

            // SAFETY: A valid IShellItem that was parsed successfully.
            let has_columns = unsafe { has_details_columns(&item) };
            if parsing == CONTROL_PANEL {
                // The root of Control Panel has **only 1 name column** (measured). Judging by
                // columns alone would drag it in — this is the very counterexample for why it must
                // be used together with the count.
                assert!(!has_columns, "Control Panel should have only 1 name column");
            } else {
                assert!(
                    has_columns,
                    "{parsing} has columns, so it can be opened as a list even when empty"
                );
            }
        }
    }

    /// "Network" (`::{F02C1A0D-…}`) is a **non-file-system folder whose enumeration can be 0
    /// items** (measured: 0 items and 2.24 seconds on this development machine) — if the judgment
    /// of #1580 breaks, it is here.
    ///
    /// It has columns, so it is settled at the `has_details_columns` stage and does not step on the
    /// slow enumeration. **This one item pins both "no regression" and "does not stop the UI".**
    #[test]
    fn the_network_node_is_settled_by_its_columns() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let network = Path::new("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}");
        if !fs.exists(network) {
            eprintln!("skip: \"Network\" cannot be resolved in this environment");
            return;
        }
        let wide: Vec<u16> = network
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Null-terminated UTF-16. COM is already initialized by `ComScope`.
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
            .expect("can be resolved");

        // SAFETY: A valid IShellItem that was parsed successfully. COM is already initialized by
        //         `ComScope`.
        let has_columns = unsafe { has_details_columns(&item) };
        assert!(
            has_columns,
            "unless the columns settle it, the slow enumeration is stepped on the UI thread and it is treated as a page"
        );

        let started = std::time::Instant::now();
        let item = fs.get_item(network).expect("can be resolved");
        let elapsed = started.elapsed();
        assert_eq!(
            item.file_type,
            FileType::Directory,
            "Network can be navigated"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "get_item took {elapsed:?} (suspected of stepping on the enumeration)"
        );
    }

    /// The applet side has no columns (#1580). Paired with the test above.
    #[test]
    fn a_control_panel_applet_has_no_columns_to_show() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        if !fs.exists(Path::new(POWER_OPTIONS_APPLET)) {
            eprintln!("skip: {POWER_OPTIONS_APPLET} cannot be resolved in this environment");
            return;
        }
        let wide: Vec<u16> = POWER_OPTIONS_APPLET
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Null-terminated UTF-16. COM is already initialized by `ComScope`.
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
            .expect("can be resolved");

        // SAFETY: A valid IShellItem that was parsed successfully.
        assert!(!unsafe { has_details_columns(&item) });
        // SAFETY: Same as above. The enumeration is also 0 items — only when the two line up is it
        //         treated as a page.
        assert!(unsafe { lists_nothing(&item) });
    }

    /// The added COM calls do not make the enumeration heavy (the same reason that the enumeration
    /// cost was measured in #1571).
    ///
    /// The upper bound is for looking at the **order of magnitude**. "All Control Panel Items" is
    /// mostly applets, and corresponds to the worst case where the judgment steps on
    /// `BindToHandler` twice.
    #[test]
    fn classification_does_not_make_listing_slow() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        let all_items = Path::new("::{26EE0668-A00A-44D7-9371-BEB064C98683}\\0");
        if !fs.exists(all_items) {
            eprintln!("skip: \"All Control Panel Items\" cannot be resolved in this environment");
            return;
        }

        let started = std::time::Instant::now();
        let items = collect_directory(&fs, all_items).expect("can be enumerated");
        let elapsed = started.elapsed();
        eprintln!(
            "enumeration and classification of {} items took {elapsed:?}",
            items.len()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "enumerating {} items took {elapsed:?}",
            items.len()
        );
    }

    /// **A row names only its own item** (#1789). A contract that does not hold if the parsing name
    /// is built lossily.
    ///
    /// # Why 3 items are looked at in one enumeration
    ///
    /// What we want to judge is not "it is not collapsed" but **identity**, so as the lesson of
    /// #1563 says, it cannot be measured unless **two or more are handled at the same time** — with
    /// only one, it passes as "both sides go through the same lossy conversion and so match".
    /// Two items that differ only in a lone surrogate are sent, and it checks that **each row is
    /// exactly one and matches itself**. The one item with an ordinary name is a control, to pin
    /// that making it lossless did not change the spelling of an ordinary row.
    ///
    /// The enumeration is done once. Enumerating the Recycle Bin is expensive **in proportion to
    /// the contents of the user's Recycle Bin** (8170 items in #1571; the price section of
    /// `crate::tests::recycle_bin`), so splitting the test into 3 would step on the same
    /// enumeration 3 times.
    ///
    /// # Why the lone surrogate is placed in the **extension**
    ///
    /// The `$R` name of the Recycle Bin inherits **only the extension** from the original name. If
    /// placed in the body of the name, it does not remain in the `$R` path, and this route cannot
    /// be measured (the same way of making the material as #1785).
    #[test]
    fn a_recycle_bin_row_names_exactly_its_own_item() {
        use crate::infrastructure::local_filesystem::LocalFileSystem;
        use crate::infrastructure::path_identity::same_path;
        use crate::tests::recycle_bin::{self, Recycled};
        use std::os::windows::ffi::OsStringExt;

        /// The lone surrogate placed at the start of the extension. The 2 items are made from **the
        /// difference of these two alone**.
        const LONE: [u16; 2] = [0xD83D, 0xD83C];

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();

        let mut sources = Vec::new();
        for (i, unit) in LONE.iter().enumerate() {
            let mut wide: Vec<u16> = format!("nextfiler_row_identity_{i}.")
                .encode_utf16()
                .collect();
            wide.push(*unit);
            wide.extend("txt".encode_utf16());
            let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
            std::fs::write(&file, b"x").expect("write");
            sources.push(file);
        }
        // The control. Check in the same enumeration that the row with an ordinary name is not
        // changed by making it lossless.
        let plain = dir.path().join("nextfiler_row_identity_plain.txt");
        std::fs::write(&plain, b"x").expect("write");
        sources.push(plain);

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), &sources);
        result.expect("can be sent to the Recycle Bin");
        let trash_paths = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            sources.len(),
            "missed capture of a path inside the Recycle Bin"
        );

        // Premise: the `$R` name inherits the extension. If this breaks, #1789 is no longer being
        // measured from here on.
        for (src, trashed) in sources.iter().zip(&trash_paths) {
            assert_eq!(
                src.extension(),
                trashed.extension(),
                "the $R name does not inherit the extension ({trashed:?}) — this test is not measuring #1789"
            );
        }

        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN))
            .expect("can enumerate the Recycle Bin");

        for (src, trashed) in sources.iter().zip(&trash_paths) {
            let hits: Vec<&FileItem> = rows
                .iter()
                .filter(|r| same_path(&r.path, trashed))
                .collect();
            assert_eq!(
                hits.len(),
                1,
                "{} has {} rows (the row's path does not match the real item down to the spelling / collapsed into several rows): real item={:?}",
                src.display(),
                hits.len(),
                trashed
            );
            // Whether it collapsed is judged by the **code-unit sequence**. `to_string_lossy()`
            // maps even a lone surrogate that is still raw to `U+FFFD`, so judging by that **reads
            // a correct row as "collapsed"** (this mix-up was actually stepped on). Only an
            // inserted replacement character appears as the code unit `0xFFFD`.
            assert!(
                !crate::infrastructure::path_identity::wide(&hits[0].path).contains(&0xFFFD),
                "the row's path contains a replacement character (the upstream builds it lossily): {:?}",
                hits[0].path
            );
        }

        // **This FS itself can receive the row paths it returned** (#1789).
        //
        // Making it lossless alone would turn into "the row is correct but cannot be opened".
        // `exists` / `get_item` / `get_display_name` / `shell_execute` are the sides that receive a
        // row's path as is (tree following, properties, open), so here too they must widen directly
        // from `OsStr`.
        let fs = ShellFileSystem::new();
        let raw_row = &trash_paths[0];
        assert!(
            fs.exists(raw_row),
            "cannot resolve the row path it returned itself: {raw_row:?}"
        );
        let item = fs
            .get_item(raw_row)
            .unwrap_or_else(|e| panic!("no item from the row's path ({raw_row:?}): {e:?}"));
        assert!(
            same_path(&item.path, raw_row),
            "get_item returned a different spelling: {:?}",
            item.path
        );
        assert!(
            fs.get_display_name(raw_row).is_some(),
            "cannot look up the display name from the row's path: {raw_row:?}"
        );

        // The control. **A collapsed spelling cannot be resolved** — which is exactly why the two
        // above must not go through `String`. Without this one line, the mutation that puts the
        // widening back to lossy goes undetected (measured).
        let folded = PathBuf::from(raw_row.to_string_lossy().into_owned());
        assert_ne!(
            crate::infrastructure::path_identity::wide(&folded),
            crate::infrastructure::path_identity::wide(raw_row),
            "premise: a collapsed spelling could be built"
        );
        assert!(
            !fs.exists(&folded),
            "the collapsed spelling can be resolved — this control is not measuring #1789: {folded:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_network_node_matches_only_the_network_parsing_name() {
        assert!(is_network_node(Path::new(NETWORK_SHELL_PARSING_NAME)));
        assert!(is_network_node(Path::new(&format!(
            r"{NETWORK_SHELL_PARSING_NAME}\"
        ))));
        assert!(!is_network_node(Path::new(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
        )));
        assert!(!is_network_node(Path::new(r"\\NAS")));
    }

    fn fs_supplying(hosts: &'static [&'static str]) -> ShellFileSystem {
        ShellFileSystem::with_network_hosts(Arc::new(move || {
            hosts.iter().map(|h| h.to_string()).collect()
        }))
    }

    fn shell_row(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.into(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// The wiring of the supplementing side (#2561). Even if this comes off, the standalone tests
    /// of `merge_network_hosts` stay green.
    #[test]
    fn network_listing_is_supplemented_with_known_hosts() {
        let fs = fs_supplying(&["nas"]);
        for node in [
            NETWORK_SHELL_PARSING_NAME.to_string(),
            format!(r"{NETWORK_SHELL_PARSING_NAME}\"),
        ] {
            let items = fs.supplement_listing(Path::new(&node), vec![shell_row("PC1", r"\\PC1")]);
            let paths: Vec<_> = items.iter().map(|i| i.path.clone()).collect();
            assert_eq!(
                paths,
                vec![PathBuf::from(r"\\PC1"), PathBuf::from(r"\\nas")],
                "{node}"
            );
        }
    }

    #[test]
    fn other_listings_and_unsupplied_fs_are_left_as_is() {
        let rows = || vec![shell_row("C:", r"C:\")];
        let supplied = fs_supplying(&["nas"]);
        let this_pc = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        assert_eq!(
            supplied
                .supplement_listing(Path::new(this_pc), rows())
                .len(),
            1
        );
        let plain = ShellFileSystem::new();
        assert_eq!(
            plain
                .supplement_listing(Path::new(NETWORK_SHELL_PARSING_NAME), rows())
                .len(),
            1
        );
    }

    /// Puts the result of `sfgao_to_file_attributes` on a `FileItem` and passes it through the
    /// hidden judgment. Made so that it can be compared with the behavior from the time SFGAO was
    /// put on raw without the conversion.
    fn item_with(sfgao: u32) -> FileItem {
        FileItem::new(
            "x".into(),
            PathBuf::from("x"),
            FileType::ShellNamespace,
            0,
            None,
            sfgao_to_file_attributes(sfgao),
        )
    }

    /// The measured SFGAO values obtained by actually enumerating the development machine's Recycle
    /// Bin (3323 items) and This PC. They are raw values with `0xFFFFFFFF` passed to
    /// `GetAttributes`, so they include the worst case before the mask was narrowed.
    mod measured {
        /// A folder in the Recycle Bin:
        /// FILESYSTEM|FOLDER|FILESYSANCESTOR|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FOLDER: u32 = 0x7000_0062;
        /// A file inside the Recycle Bin: FILESYSTEM|STREAM|HASPROPSHEET|CANDELETE|CANMOVE
        pub const RECYCLED_FILE: u32 = 0x4040_0062;
        /// The Recycle Bin itself: FOLDER|DROPTARGET|HASPROPSHEET|CANRENAME|CANLINK
        pub const RECYCLE_BIN_ROOT: u32 = 0x2000_0154;
        /// The C: drive under This PC
        pub const DRIVE_C: u32 = 0xF080_015D;
    }

    #[test]
    fn recycle_bin_items_are_not_hidden() {
        // The heart of #1564. SFGAO_CANMOVE (0x2) has the same value as FILE_ATTRIBUTE_HIDDEN
        // (0x2), so putting raw SFGAO on made all the measured 3323 items judged hidden and the
        // list had 0 items.
        for (label, sfgao) in [
            ("folder in the Recycle Bin", measured::RECYCLED_FOLDER),
            ("file in the Recycle Bin", measured::RECYCLED_FILE),
            ("the Recycle Bin itself", measured::RECYCLE_BIN_ROOT),
            ("C: drive", measured::DRIVE_C),
        ] {
            assert!(
                !item_with(sfgao).is_hidden(),
                "{label} (SFGAO=0x{sfgao:08X}) is not hidden"
            );
        }
        // The 2 shapes lined up in the list are indeed treated as hidden with the raw value (the
        // reproduction condition of the symptom). The Recycle Bin itself has CANLINK (0x4) rather
        // than CANMOVE, so what it turns into is the system attribute.
        const {
            assert!(
                measured::RECYCLED_FOLDER & 0x2 != 0 && measured::RECYCLED_FILE & 0x2 != 0,
                "a Recycle Bin item has SFGAO_CANMOVE (without the conversion it is treated as hidden)"
            );
            assert!(
                measured::RECYCLE_BIN_ROOT & 0x2 == 0 && measured::RECYCLE_BIN_ROOT & 0x4 != 0,
                "the Recycle Bin itself has CANLINK, and what it turns into is the system attribute"
            );
        }
    }

    #[test]
    fn capability_bits_do_not_leak_into_attributes() {
        // The "can do" bits of SFGAO are not mapped to any bit of FILE_ATTRIBUTE.
        for (label, sfgao) in [
            ("SFGAO_CANCOPY", 0x1_u32),
            ("SFGAO_CANMOVE", 0x2),
            ("SFGAO_CANLINK", 0x4),
            ("SFGAO_STORAGE", 0x8),
            ("SFGAO_CANRENAME", 0x10),
            ("SFGAO_CANDELETE", 0x20),
            ("SFGAO_HASPROPSHEET", 0x40),
            ("SFGAO_DROPTARGET", 0x100),
            ("SFGAO_GHOSTED", 0x8000),
            ("SFGAO_STREAM", 0x40_0000),
            ("SFGAO_FILESYSANCESTOR", 0x1000_0000),
            ("SFGAO_FILESYSTEM", 0x4000_0000),
            ("SFGAO_HASSUBFOLDER", 0x8000_0000),
        ] {
            assert_eq!(
                sfgao_to_file_attributes(sfgao),
                0,
                "{label} does not set an attribute bit"
            );
        }
    }

    #[test]
    fn shell_link_does_not_become_a_reparse_point() {
        // SFGAO_LINK is a `.lnk` shortcut and not a reparse point. Mapping it makes the reparse
        // guard (#1402) of the recursive walk misfire.
        const SFGAO_LINK: u32 = 0x1_0000;
        assert!(!item_with(SFGAO_LINK).is_reparse_point());
        assert_eq!(sfgao_to_file_attributes(SFGAO_LINK), 0);
    }

    #[test]
    fn shell_readonly_does_not_become_a_file_attribute() {
        // For a folder, SFGAO_READONLY is a namespace-side capability meaning "a new item cannot be
        // created inside it", and is a different thing from FILE_ATTRIBUTE_READONLY (the shell's
        // contract). Mapping it would make `PreviewController::attributes_text` pick up 0x1 and
        // show "Read-only" even for items whose real item is not read-only.
        const SFGAO_READONLY_BIT: u32 = 0x4_0000;
        assert_eq!(sfgao_to_file_attributes(SFGAO_READONLY_BIT), 0);
        // It is also outside the query mask (if it remained, the equation with the converted set
        // would break).
        assert_eq!(SFGAO_QUERY_MASK & SFGAO_READONLY_BIT, 0);
    }

    #[test]
    fn attribute_bits_are_mapped_to_their_file_attribute_counterparts() {
        // The expected values are written as raw numbers, not as constants of the windows crate (if
        // both came from the same table, the equation would hold even with the bits mixed up).
        assert!(item_with(SFGAO_HIDDEN.0).is_hidden(), "HIDDEN");
        assert_eq!(sfgao_to_file_attributes(SFGAO_SYSTEM.0), 0x4);
        assert_eq!(sfgao_to_file_attributes(SFGAO_FOLDER.0), 0x10);
        assert_eq!(sfgao_to_file_attributes(SFGAO_COMPRESSED.0), 0x800);
        assert_eq!(sfgao_to_file_attributes(SFGAO_ENCRYPTED.0), 0x4000);
        // Nothing is missed even when they coexist.
        assert_eq!(
            sfgao_to_file_attributes(SFGAO_FOLDER.0 | SFGAO_HIDDEN.0 | SFGAO_SYSTEM.0),
            0x10 | 0x2 | 0x4
        );
    }

    /// Every bit that is converted is in the query mask, with none left out.
    ///
    /// `GetAttributes` **returns only the bits included in the mask**, so a bit left out of the
    /// mask never gets set even if the conversion side supports it. Because #1580 added a
    /// classification-only bit ([`SFGAO_CLASSIFY_ONLY_MASK`]), the equation "mask = converted set"
    /// can no longer be used — **what was loosened is pinned by the two below (a
    /// classification-only bit is not mapped to attributes / the relation of the three masks)**.
    #[test]
    fn the_attribute_mask_covers_exactly_the_bits_the_conversion_consumes() {
        let mapped_bits: u32 = (0..32)
            .map(|b| 1_u32 << b)
            .filter(|&bit| sfgao_to_file_attributes(bit) != 0)
            .fold(0, |acc, bit| acc | bit);
        assert_eq!(
            mapped_bits, SFGAO_ATTRIBUTE_MASK,
            "SFGAO_ATTRIBUTE_MASK(0x{SFGAO_ATTRIBUTE_MASK:08X}) and the converted set (0x{mapped_bits:08X}) disagree"
        );
    }

    /// A classification-only bit does not leak into `FileItem::attributes` (#1580).
    ///
    /// Widening the mask was itself a route by which "bits we do not use creep into attributes"
    /// (#1564). Each widened bit is passed through the conversion one by one to confirm that it
    /// **produces nothing**.
    #[test]
    fn classify_only_bits_never_reach_the_attributes() {
        for bit in (0..32).map(|b| 1_u32 << b) {
            if SFGAO_CLASSIFY_ONLY_MASK & bit == 0 {
                continue;
            }
            assert_eq!(
                sfgao_to_file_attributes(bit),
                0,
                "0x{bit:08X}, which should be classification-only, is mapped to attributes"
            );
        }
        assert_ne!(
            SFGAO_CLASSIFY_ONLY_MASK, 0,
            "the classification-only bits have become empty"
        );
    }

    /// The query mask is the union of the two purposes, and **has no overlap** (#1580). If they
    /// overlapped, it would be a contradictory classification: "mapped to attributes yet
    /// classification-only".
    #[test]
    fn the_query_mask_is_the_disjoint_union_of_its_two_purposes() {
        assert_eq!(
            SFGAO_QUERY_MASK,
            SFGAO_ATTRIBUTE_MASK | SFGAO_CLASSIFY_ONLY_MASK
        );
        assert_eq!(
            SFGAO_ATTRIBUTE_MASK & SFGAO_CLASSIFY_ONLY_MASK,
            0,
            "the bits for attributes and for classification overlap"
        );
    }

    /// The synthesis of the two observations (#1580). Even if the parts are measured with real COM,
    /// **getting the synthesis wrong is not fixed**.
    ///
    /// Deciding by "no columns" alone would drop the root of Control Panel (1 name column but 9
    /// items), and deciding by "0 items" alone would drop an empty Recycle Bin and an empty
    /// library, each to the execution route.
    #[test]
    fn a_page_needs_both_no_columns_and_nothing_to_list() {
        // Power Options: no columns and 0 items. Only this is a page.
        assert!(has_columns_and_listing_mean_a_page(false, || true));
        // Control Panel (root): no columns but there are 9 items.
        assert!(!has_columns_and_listing_mean_a_page(false, || false));
        // An empty Recycle Bin / an empty library: has columns even with 0 items.
        assert!(!has_columns_and_listing_mean_a_page(true, || true));
        // Programs and Features / This PC.
        assert!(!has_columns_and_listing_mean_a_page(true, || false));
    }

    /// Once it is known there are columns, the enumeration is not measured (#1580). In a namespace
    /// with many items such as the Recycle Bin, pulling even one would run an extra enumeration for
    /// every item of the list.
    #[test]
    fn the_listing_is_not_measured_once_columns_settle_it() {
        let mut measured = false;
        assert!(!has_columns_and_listing_mean_a_page(true, || {
            measured = true;
            true
        }));
        assert!(
            !measured,
            "the enumeration is measured even though there are columns"
        );
    }

    /// The truth table of the cut-off (`needs_page_like_probe`) (#1580). Pinned with measured
    /// values.
    ///
    /// **Power Options and Programs and Features have the same value**, so this pure function
    /// cannot tell them apart — knowing that is the very point of this test, and the distinction is
    /// made only on the real COM side of [`page_like_namespace_folder`].
    /// The lookup is only for rows with REPARSE and a real path (#2407). Removing it would add one
    /// `FindFirstFileW` for every row of the list and for `get_item` on the UI thread, but the
    /// resulting tag stays 0 and other tests cannot tell the difference.
    #[test]
    fn only_reparse_rows_with_a_real_path_are_looked_up() {
        const REPARSE: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;
        let real = Path::new(r"C:\Users\u\Desktop\f.bin");
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1\$Rabc.bin");
        let namespace = Path::new("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
        assert!(needs_reparse_tag_lookup(real, REPARSE));
        assert!(
            needs_reparse_tag_lookup(bin, REPARSE | 0x20),
            "a Recycle Bin row also has a real path"
        );
        assert!(
            !needs_reparse_tag_lookup(real, 0x20),
            "without REPARSE it is not looked up"
        );
        assert!(
            !needs_reparse_tag_lookup(namespace, REPARSE),
            "a namespace item is not looked up"
        );
        assert!(!needs_reparse_tag_lookup(
            Path::new("shell:Desktop"),
            REPARSE
        ));
    }

    #[test]
    fn only_non_filesystem_folders_are_probed() {
        // Measured (development machine, 2026-08-15; all bits other than `SFGAO_VALIDATE`).
        const POWER_OPTIONS: u32 = 0xA000_0004;
        const PROGRAMS_AND_FEATURES: u32 = 0xA000_0004;
        const CONTROL_PANEL_ROOT: u32 = 0xA000_0024;
        const RECYCLE_BIN_ROOT: u32 = 0x2000_0154;
        const REAL_FOLDER: u32 = 0x7080_017F;
        const REAL_FILE: u32 = 0x4040_0177;

        // A folder on the namespace side goes to be measured.
        assert!(needs_page_like_probe(POWER_OPTIONS));
        assert!(needs_page_like_probe(PROGRAMS_AND_FEATURES));
        assert!(needs_page_like_probe(CONTROL_PANEL_ROOT));
        assert!(needs_page_like_probe(RECYCLE_BIN_ROOT));

        // An item on the file system does not step on COM additionally even once.
        assert!(!needs_page_like_probe(REAL_FOLDER), "a real folder");
        assert!(!needs_page_like_probe(REAL_FILE), "a real file");
        // If it is not a folder it is out of scope to begin with.
        assert!(!needs_page_like_probe(0x0000_0004), "Internet Options");

        // They are the same value, so as long as only attributes are the material, these two always
        // give the same answer.
        assert_eq!(
            POWER_OPTIONS, PROGRAMS_AND_FEATURES,
            "a sign that the judgment can be revisited once SFGAO can tell them apart"
        );
    }

    // ─── Capability declaration of search based at the Recycle Bin (#1586) ────────────────────
    //
    // `supports_search` is a pure judgment (it does not touch COM), so the implementation itself is
    // poked here. The backend side (`search_filesystem.rs`) tests only how it follows this answer.

    use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
    use crate::infrastructure::com_scope::ComScope;

    fn bin_path() -> PathBuf {
        PathBuf::from(RECYCLE_BIN_PARSING_NAME)
    }

    /// **The shell itself does not resolve a parsing name under the Recycle Bin
    /// (`::{645FF040-…}\<name>`)** (measured in #1604, 2026-08-13; `SHCreateItemFromParsingName`
    /// gives `E_FAIL`).
    ///
    /// This is the very premise that the doc of [`RECYCLE_BIN_PARSING_NAME`] and
    /// [`VirtualPath::is_recycle_bin`](crate::domain::virtual_path::VirtualPath::is_recycle_bin)
    /// rely on as the ground for "no need to look below it". **When this equation fails** (i.e.
    /// when a form below it comes to resolve) it is the signal to revisit whether matching the root
    /// is enough. As the lesson of #1572 (if a parsing name that does not exist is put as the
    /// ground, a wrong claim remains green through a mock), only here the real API is hit to
    /// confirm. It does not depend on the existence of the name — passing a `$R…` name that exists
    /// in the Recycle Bin fails the same way.
    #[test]
    fn the_shell_does_not_resolve_a_path_below_the_bin() {
        let _com = ComScope::new();
        let fs = ShellFileSystem::new();
        assert!(fs.exists(&bin_path()), "the Recycle Bin itself resolves");
        assert!(
            !fs.exists(&bin_path().join("DeletedFolder")),
            "a parsing name under the Recycle Bin does not resolve (this form is not produced on the generating side either)"
        );
    }

    #[test]
    fn only_the_recycle_bin_is_searchable_through_the_shell() {
        let fs = ShellFileSystem::new();
        let q = SearchQuery::new("report");
        assert!(fs.supports_search(&bin_path(), &q));
        // The judgment does not change with the case of the GUID (there is a route where it comes
        // back from config in lowercase).
        assert!(fs.supports_search(&PathBuf::from(RECYCLE_BIN_PARSING_NAME.to_lowercase()), &q));

        // **A folder inside the Recycle Bin is not taken on** (PR#1603 review P2). Taking it as the
        // base would enumerate the contents of a deleted folder, which has no `undelete` = cannot
        // be restored. This form is not reached today because the shell does not resolve it
        // (#1604), but it is closed on the form side too so that it does not pass through when it
        // comes to resolve.
        assert!(!fs.supports_search(
            &PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder")),
            &q
        ));
        // A difference of only a trailing separator is treated as the root.
        assert!(fs.supports_search(&PathBuf::from(format!(r"{RECYCLE_BIN_PARSING_NAME}\")), &q));

        // Other shell namespaces (This PC / Network) are not taken on. Taking them on would quietly
        // run a search that scans all drives through the shell.
        assert!(!fs.supports_search(
            &PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            &q
        ));
        assert!(!fs.supports_search(
            &PathBuf::from("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
            &q
        ));
        // Even if the real `$Recycle.Bin` is open, it is not a shell namespace.
        assert!(!fs.supports_search(&PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21"), &q));
    }

    /// Conditions that a flat enumeration cannot answer are not taken on.
    #[test]
    fn conditions_that_need_more_than_a_flat_listing_are_declined() {
        let fs = ShellFileSystem::new();
        for text in ["report content:needle", "report empty:folders"] {
            assert!(
                !fs.supports_search(&bin_path(), &SearchQuery::parse_omnibar_text(text)),
                "`{text}` cannot be answered by a flat enumeration"
            );
        }
        // Name and type can be judged by the item name alone, so they are accepted.
        assert!(fs.supports_search(
            &bin_path(),
            &SearchQuery::parse_omnibar_text("report type:image")
        ));
        // `after:` is accepted because the enumeration came to carry the modified time in #1571.
        // The reason it had been refused was that "`SearchMatcher` drops an item without a modified
        // time = silently 0 items".
        assert!(fs.supports_search(
            &bin_path(),
            &SearchQuery::parse_omnibar_text("report after:2020-01-01")
        ));
    }

    /// The ground on which `after:` may be taken on — an item that carries a modified time stays by
    /// the condition (#1571).
    ///
    /// Conversely an item without a time is dropped by `SearchMatcher`. **This asymmetry is the
    /// very judgment of `supports_search`**, so both directions are pinned in one test.
    #[test]
    fn the_matcher_keeps_items_that_carry_a_timestamp() {
        let with_time = |t: Option<SystemTime>| {
            FileItem::new(
                "report.txt".into(),
                PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R0AK2OO.txt"),
                FileType::File,
                0,
                t,
                0,
            )
        };
        let query = SearchQuery::parse_omnibar_text("report after:2020-01-01");
        // A modified time later than 2020-01-01 (equivalent to 2024-01-01) stays.
        let after_2020 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_704_067_200);
        assert!(
            query.matcher().matches(&with_time(Some(after_2020))),
            "if a modified time is carried it stays under `after:`"
        );
        assert!(
            !query.matcher().matches(&with_time(None)),
            "an item without a modified time is excluded because it cannot be confirmed to satisfy `after:`"
        );
    }

    // ─── Size, modified time, real file attributes (#1571) ────────────────────────────────────

    /// The failure value of `PKEY_FileAttributes` is not carried as is. All bits are set, so
    /// carrying it would make that item claim hidden, reparse and directory at once (an accident of
    /// the same shape as #1564).
    ///
    /// This value is not imaginary — a DVD drive with no media and an unreachable NAS drive really
    /// returned `0xFFFFFFFF` (measured 2026-08-13, `GPS_DEFAULT`).
    #[test]
    fn the_failure_value_of_get_file_attributes_is_not_carried() {
        let merged = merge_attributes(measured::DRIVE_C, Some(INVALID_FILE_ATTRIBUTES));
        assert_eq!(
            merged,
            sfgao_to_file_attributes(measured::DRIVE_C),
            "0xFFFFFFFF is treated as if it were absent"
        );
        let item = FileItem::new(
            "x".into(),
            PathBuf::from("x"),
            FileType::Directory,
            0,
            None,
            merged,
        );
        assert!(!item.is_hidden(), "it is not treated as hidden");
        assert!(
            !item.is_reparse_point(),
            "it is not treated as a reparse point"
        );
    }

    /// **The real attributes of a volume root are hidden and system** (`C:` is measured at `0x16`).
    /// Carrying the real attributes as is would make the drives vanish from This PC when hidden
    /// files are not shown (#835). For hidden, system and directory, the namespace side's (SFGAO)
    /// answer is authoritative.
    #[test]
    fn a_drive_root_does_not_become_hidden_from_its_real_attributes() {
        const REAL_ATTRIBUTES_OF_C: u32 = 0x16;
        const {
            assert!(
                REAL_ATTRIBUTES_OF_C & FILE_ATTRIBUTE_HIDDEN.0 != 0
                    && REAL_ATTRIBUTES_OF_C & FILE_ATTRIBUTE_SYSTEM.0 != 0,
                "the measured value itself includes hidden + system (if this premise breaks the test is meaningless)"
            );
        }
        let item = FileItem::new(
            "ローカル ディスク (C:)".into(),
            PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\C:"),
            FileType::Directory,
            0,
            None,
            merge_attributes(measured::DRIVE_C, Some(REAL_ATTRIBUTES_OF_C)),
        );
        assert!(!item.is_hidden(), "a drive does not become hidden");
    }

    /// Attributes that SFGAO cannot express come in from the real attributes. This is the very
    /// route agreed in the review of #1565 as "an item that needs an actual filesystem attribute
    /// takes it from here".
    #[test]
    fn attributes_the_shell_cannot_express_come_from_the_real_attributes() {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

        // The measured value of a folder inside the Recycle Bin (the value on the side that matched
        // `GetFileAttributesW` 547/547).
        let merged = merge_attributes(
            measured::RECYCLED_FOLDER,
            Some(FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT),
        );
        assert!(
            merged & FILE_ATTRIBUTE_REPARSE_POINT != 0,
            "reparse point comes in from the real attributes"
        );
        assert!(
            merged & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
            "directory comes in from the SFGAO_FOLDER side"
        );

        let merged = merge_attributes(
            measured::RECYCLED_FILE,
            Some(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE),
        );
        assert_eq!(
            merged & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE),
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE,
            "read-only and archive come in from the real attributes"
        );
        // SFGAO_READONLY is still not mapped (#1565). It is not set without a real attribute.
        assert_eq!(
            merge_attributes(measured::RECYCLED_FILE | 0x4_0000, None) & FILE_ATTRIBUTE_READONLY,
            0,
            "SFGAO_READONLY is not the read-only attribute"
        );
    }

    /// An item whose real attributes cannot be obtained (Control Panel and the like; no value for
    /// any of the 3 properties in measurement) behaves the same as at the time of #1564.
    #[test]
    fn items_without_real_attributes_keep_the_namespace_only_result() {
        for sfgao in [
            measured::RECYCLED_FOLDER,
            measured::RECYCLED_FILE,
            measured::RECYCLE_BIN_ROOT,
            measured::DRIVE_C,
        ] {
            assert_eq!(
                merge_attributes(sfgao, None),
                sfgao_to_file_attributes(sfgao)
            );
        }
    }

    /// The bits put in [`NAMESPACE_OWNED_ATTRIBUTES`] are not taken from the real attributes, so
    /// **unless the SFGAO side can supply them they are set nowhere**. Increasing only one side
    /// would quietly open a hole, so the equation pins it.
    #[test]
    fn namespace_owned_bits_are_all_supplied_by_sfgao() {
        let suppliable: u32 = (0..32)
            .map(|b| 1_u32 << b)
            .fold(0, |acc, bit| acc | sfgao_to_file_attributes(bit));
        assert_eq!(
            NAMESPACE_OWNED_ATTRIBUTES & !suppliable,
            0,
            "a bit not supplied by SFGAO (0x{:08X}) is excluded from the real attributes side",
            NAMESPACE_OWNED_ATTRIBUTES & !suppliable
        );
    }
}
