//! Tests for paths longer than `MAX_PATH` (260) (#1327).
//!
//! # This check alone is not enough (the environment covers for it)
//!
//! The `longPathAware` manifest takes effect as the **logical AND** with the OS-side registry
//! (`HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled`). On a machine where the
//! registry value is 1, **these tests stay green** even if every `\\?\` conversion is removed.
//! The gatekeeper for the conversion itself lives in the pure unit tests of
//! [`crate::infrastructure::win32_path`]; these tests check that "the real route is connected"
//! and that "the verbatim prefix does not leak out".
//!
//! # How the material is made
//!
//! A path longer than 260 can be built with the ordinary API one level at a time (each step stays
//! within `MAX_PATH`). Removing the `TempDir` also goes through std, so it is deleted with the
//! long path intact.

use super::*;
use crate::domain::file_system::{FileSystem, FileType, collect_directory};
use crate::tests::long_paths::deep_dir;
use tempfile::TempDir;

/// A long folder can be listed. The point is that the listing is **not empty**: when
/// `FindFirstFileW` returns `ERROR_PATH_NOT_FOUND`, the result is a listing of only `..` or
/// `PathNotFound`.
#[test]
fn list_directory_reads_a_directory_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    std::fs::File::create(deep.join("child.txt")).expect("create file");
    std::fs::create_dir(deep.join("childdir")).expect("create dir");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &deep).expect("a long folder can be listed");

    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"child.txt"), "{names:?}");
    assert!(names.contains(&"childdir"), "{names:?}");

    // The item paths are built in the pre-conversion form. If `\\?\` got mixed in here, every
    // later operation, display, pin and history entry would take that form and no longer match
    // the other routes that hold the ordinary form.
    for item in &items {
        assert!(
            !item.path.to_string_lossy().contains(r"\\?\"),
            "the verbatim prefix leaked into the item path: {:?}",
            item.path
        );
    }
    let child = items
        .iter()
        .find(|i| i.name == "child.txt")
        .expect("child.txt");
    assert_eq!(child.path, deep.join("child.txt"));
    assert_eq!(child.file_type, FileType::File);
}

/// A single lookup of a long path. If this returns `PathNotFound`, the upper layer reads it as
/// "certainly absent" and **jumps from the displayed folder to an ancestor** (via
/// `presence_from_app_error`).
#[test]
fn get_item_resolves_paths_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    let fs = LocalFileSystem::new();

    let dir_item = fs.get_item(&deep).expect("a long directory can be queried");
    assert_eq!(dir_item.file_type, FileType::Directory);
    assert_eq!(dir_item.path, deep);

    let file_item = fs.get_item(&file).expect("a long file can be queried");
    assert_eq!(file_item.file_type, FileType::File);
    assert_eq!(file_item.size, 1);
    assert!(!file_item.path.to_string_lossy().contains(r"\\?\"));

    // Something that does not exist stays absent at the same length (the conversion did not make
    // the check lenient).
    assert!(fs.get_item(&deep.join("no-such-child")).is_err());
}

/// **A new folder can be created** under a folder longer than 260 (#1705).
///
/// The gatekeeper for the place where `create_dir` moved from `IFileOperation::NewItem` to
/// `std::fs::create_dir`. The check must not be "is not `Err`" — in a process that does not
/// support long paths, `NewItem`'s `PerformOperations()` **returns `Ok` without creating
/// anything**, so **the return value is the one that lies**. Check both that the item really
/// exists and that it appears in the listing.
///
/// **On the development machine this check is green even before the fix** (with
/// `LongPathsEnabled=1` and the manifest declaration both in place, `NewItem` works too). It is
/// effective on a machine with the registry default of 0. With a mutation that removes
/// `longPathAware` from the manifest, it was confirmed to fail before the fix and pass after.
#[test]
fn create_dir_makes_a_directory_under_a_path_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let fs = LocalFileSystem::new();

    let target = deep.join("newdir");
    let created = fs
        .create_dir(&deep, "newdir", None)
        .expect("can create under a long folder");

    assert_eq!(
        created, target,
        "the return value is the creation target itself (#958)"
    );
    assert!(
        target.is_dir(),
        "an Ok return is meaningless without the real item (the silent failure of #1705)"
    );

    let items = collect_directory(&fs, &deep).expect("list");
    assert!(
        items
            .iter()
            .any(|i| i.name == "newdir" && i.file_type == FileType::Directory),
        "it also appears in the listing: {:?}",
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>()
    );
}

/// Even under a long folder, a duplicate lands on its **intended name** and leaves no remnant
/// of the temporary name (#2066 PR#2067 review P2). A duplicate is made by having the shell
/// create it under a temporary name and then renaming it with `MoveFileExW`, so if the path
/// conversion on the rename side passes `to_wide` straight through, **the copy succeeds but
/// only the rename fails**, leaving the created item under the temporary name.
#[test]
fn duplicate_lands_on_the_intended_name_under_a_path_longer_than_max_path() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let src = deep.join("original.txt");
    std::fs::write(&src, b"payload").expect("source");
    let fs = LocalFileSystem::new();

    let (made, res) = fs.duplicate_item(&src, &deep, "copy.txt", None, None);
    res.expect("can duplicate even under a long folder");
    assert_eq!(
        made,
        Some(deep.join("copy.txt")),
        "lands on the intended name"
    );
    let mut names: Vec<String> = std::fs::read_dir(&deep)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["copy.txt", "original.txt"],
        "no temporary name is left"
    );
}

/// Reading and writing attributes on a long path. The read side is the `dwFileAttributes` of
/// `list_directory`.
#[test]
fn set_attributes_works_on_paths_longer_than_max_path() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    let fs = LocalFileSystem::new();
    fs.set_attributes(&file, FILE_ATTRIBUTE_HIDDEN.0)
        .expect("can change attributes of a long path");

    let items = collect_directory(&fs, &deep).expect("list");
    let child = items.iter().find(|i| i.name == "child.txt").expect("child");
    assert_ne!(
        child.attributes & FILE_ATTRIBUTE_HIDDEN.0,
        0,
        "the hidden attribute is set"
    );
}

/// Setting and clearing compression works on a file with a long path (#1464). FSCTL opens the
/// file with `CreateFileW`, so a missing `\\?\` conversion fails only beyond `MAX_PATH`.
#[test]
fn set_attributes_compresses_file_longer_than_max_path() {
    use std::os::windows::fs::MetadataExt;
    const C: u32 = 0x800;

    let tmp = TempDir::new().expect("temp dir");
    if !super::tests::ntfs_attribute_tests::compression_available(tmp.path(), "compress long path")
    {
        return;
    }
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, vec![b'a'; 64 * 1024]).expect("write");
    let attrs = |p: &Path| std::fs::metadata(p).expect("metadata").file_attributes();

    let fs = LocalFileSystem::new();
    fs.set_attributes(&file, attrs(&file) | C)
        .expect("can compress on a long path");
    assert_eq!(attrs(&file) & C, C, "C is set");
    fs.set_attributes(&file, attrs(&file) & !C)
        .expect("can decompress on a long path");
    assert_eq!(attrs(&file) & C, 0, "C is cleared");
}

/// Reading and writing timestamps on a long path (`CreateFileW` + `SetFileTime`).
#[test]
fn update_timestamps_works_on_paths_longer_than_max_path() {
    use std::time::{Duration, SystemTime};

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    // 2001-09-09T01:46:40Z (a value in whole seconds, unaffected by rounding).
    let target = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let fs = LocalFileSystem::new();
    fs.update_timestamps(&file, None, Some(target), None, None)
        .expect("can change timestamps of a long path");

    let ts = fs.read_timestamps(&file).expect("read_timestamps");
    let modified = ts.modified.expect("modified");
    let diff = modified
        .duration_since(target)
        .or_else(|_| target.duration_since(modified))
        .expect("duration");
    assert!(
        diff < Duration::from_secs(2),
        "the written timestamp can be read back: {diff:?}"
    );
}

/// `get_long_path_name` does not return `\\?\` to the outside.
///
/// `GetLongPathNameW` returns a verbatim path as verbatim when given one. The return value
/// becomes a path the app holds, so forgetting to strip it makes **the same folder a different
/// string on each route**.
#[test]
fn get_long_path_name_does_not_leak_the_verbatim_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let got = query::get_long_path_name(&deep);
    assert!(
        !got.to_string_lossy().contains(r"\\?\"),
        "the verbatim prefix leaked: {got:?}"
    );
    // The same holds for a short path (the conversion does not branch on length).
    let short = query::get_long_path_name(tmp.path());
    assert!(!short.to_string_lossy().contains(r"\\?\"), "{short:?}");
}

/// The transfer's collation key does not contain `\\?\`.
///
/// What it is matched against is the **ordinary-form** path that the shell returns as
/// `SIGDN_FILESYSPATH`. If only one side gets the prefix, not one item matches, and a long-path
/// copy/move/delete misses the Undo destination and the path inside the Recycle Bin.
#[test]
fn match_key_does_not_leak_the_verbatim_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let key = transfer::match_key(&deep);
    let text = String::from_utf16_lossy(&key);
    assert!(
        !text.contains(r"\\?\"),
        "the prefix leaked into the check key: {text}"
    );

    // It is built the same way as the key of a short path (the form does not change with length).
    let short_key = transfer::match_key(tmp.path());
    let short_text = String::from_utf16_lossy(&short_key);
    assert!(!short_text.contains(r"\\?\"), "{short_text}");
    assert!(
        text.starts_with(&short_text),
        "the deep side has the shallow side as its prefix: {text} / {short_text}"
    );

    // The **fallback route** must not carry the prefix either. `GetLongPathNameW` fails on a
    // nonexistent path, and then `match_key` re-reads the original `path` instead of the
    // converted `wide`. An implementation that reuses the converted value would leave the prefix
    // only here, and the check would silently miss.
    let missing = deep.join("no-such-child");
    let missing_text = String::from_utf16_lossy(&transfer::match_key(&missing));
    assert!(
        !missing_text.contains(r"\\?\"),
        "the prefix leaked into the fallback key: {missing_text}"
    );
    assert!(
        missing_text.ends_with("no-such-child"),
        "the fallback is built from the original path: {missing_text}"
    );
}

/// Watching starts even on a long folder (it can be opened with `CreateFileW`).
///
/// If it cannot be opened, the worker **keeps retrying forever** at [`REOPEN_RETRY_MS`]
/// intervals, so the symptom is not an error but "updates of only that folder are not
/// reflected".
///
/// [`REOPEN_RETRY_MS`]: crate::infrastructure::directory_watcher
#[test]
fn directory_watch_arms_on_a_directory_longer_than_max_path() {
    use std::time::Duration;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let fs = LocalFileSystem::new();
    // The same entry point as the GUI: obtain watchable as a capability of FileSystem.
    let watchable = fs.as_watchable().expect("watchable capability");
    let watch = watchable
        .watch(&deep, Box::new(|| {}), None, Duration::from_millis(150))
        .expect("can create a watch handle");
    assert!(
        watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        "even a long folder reaches ReadDirectoryChangesW"
    );
}

/// Creating and extracting an archive works on a long path (item 3 of the Issue's proposed
/// measures, "check long-path behavior in each feature").
///
/// `archive` uses only `std::fs::File` / `create_dir_all` / `canonicalize`, and std makes the
/// path verbatim internally, so in principle it works — **but that is a matter of having read
/// the code**. An archive builds and digs the extraction destination on its own (which is where
/// `MAX_PATH` is easily crossed), so a real round trip is kept.
///
/// The zip-slip guard's check reference `dest_real` is the return value of `canonicalize`, i.e.
/// the verbatim form, but the counterpart of the comparison also goes through the same
/// `canonicalize`, so `starts_with` holds (if only one side went through it, every entry would be
/// judged "outside" regardless of length and the extraction would be rejected entirely).
#[test]
fn compress_and_extract_work_under_a_directory_longer_than_max_path() {
    use crate::domain::archive_format::ExtractOptions;
    use crate::domain::archive_format::{ArchiveFormat, CompressOptions};
    use archive::{compress_items, extract_items};
    use windows::Win32::Globalization::CP_UTF8;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    // The material, the archive and the extraction destination all go under a path beyond
    // `MAX_PATH`.
    let src_dir = deep.join("src");
    std::fs::create_dir(&src_dir).expect("create src");
    std::fs::write(src_dir.join("file1.txt"), "Content 1").expect("write");

    let zip_path = deep.join("archive.zip");
    compress_items(
        std::slice::from_ref(&src_dir),
        &zip_path,
        &CompressOptions::plain(ArchiveFormat::Zip),
        None,
        None,
        None,
    )
    .expect("can create an archive on a long path");
    assert!(zip_path.exists(), "the archive exists");

    let dest_dir = deep.join("dest");
    std::fs::create_dir(&dest_dir).expect("create dest");
    extract_items(
        &zip_path,
        &dest_dir,
        None,
        CP_UTF8,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("can extract to a long path");

    assert_eq!(
        std::fs::read_to_string(dest_dir.join("src").join("file1.txt")).expect("read extracted"),
        "Content 1"
    );
}

/// Pins by measurement that **`\\?\` must not be passed to the shell API** (#1327).
///
/// `crud` / `transfer` / `shell_action` pass `to_wide` as it is not because someone forgot to
/// write the conversion but because the shell does not accept verbatim paths. It becomes
/// `E_INVALIDARG` regardless of length, so adding the conversion "to be consistent while we are
/// at it" would **break even the operations on short paths**. This boundary is kept as an
/// actual return value, not as prose.
#[test]
fn shell_api_rejects_verbatim_paths_at_any_length() {
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::win32_path;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;

    let _com = ComScope::new();
    let tmp = TempDir::new().expect("temp dir");

    // A short path works in the ordinary form (the control).
    let plain = crate::infrastructure::process_launch::to_wide(tmp.path().as_os_str());
    let ok: windows::core::Result<IShellItem> =
        unsafe { SHCreateItemFromParsingName(PCWSTR(plain.as_ptr()), None) };
    assert!(
        ok.is_ok(),
        "a short path in the ordinary form can be parsed: {ok:?}"
    );

    // Even the same short path is rejected once it is made verbatim.
    let verbatim = win32_path::file_api_wide(tmp.path());
    assert_eq!(
        String::from_utf16_lossy(&verbatim[..4]),
        r"\\?\",
        "precondition: it has been converted"
    );
    let rejected: windows::core::Result<IShellItem> =
        unsafe { SHCreateItemFromParsingName(PCWSTR(verbatim.as_ptr()), None) };
    assert!(
        rejected.is_err(),
        "the shell does not accept verbatim (even for a short path): {rejected:?}"
    );
    assert_eq!(
        rejected.unwrap_err().code().0 as u32,
        0x8007_0057,
        "E_INVALIDARG"
    );
}
