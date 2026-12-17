//! Tests of the Everything backend (#651).
//!
//! The IPC bytes are pinned by hand-built values (a pure function that does not touch Win32). Tests
//! that send queries to a really resident Everything are `#[ignore]`, and run only for in-app
//! verification on the development machine (`--ignored`).

use super::ipc::{self, Hit, IpcError, REQUEST_FLAGS};
use super::syntax::{base_prefix, build_search, supports_query};
use super::{EverythingIndex, hits_to_items};
use crate::domain::file_system::{FileType, VecSink};
use crate::domain::search_backend::SearchIndex;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;

fn q(text: &str) -> SearchQuery {
    SearchQuery::parse_omnibar_text(text)
}

// ─── Syntax ──────────────────────────────────────────────────────────────

/// The base is quoted with a trailing `\`. In a form that does not mistake `C:\base2\` for
/// something under `C:\base`, and the long-path prefix is stripped because the index's spelling
/// does not have it.
#[test]
fn search_string_quotes_the_base_with_a_trailing_separator() {
    assert_eq!(base_prefix(Path::new(r"C:\Users\k")), r"C:\Users\k\");
    assert_eq!(base_prefix(Path::new(r"C:\")), r"C:\");
    assert_eq!(base_prefix(Path::new(r"\\?\C:\x")), r"C:\x\");
    assert_eq!(
        build_search(Path::new(r"C:\Users\k"), &q("report")),
        r#""C:\Users\k\" "report""#
    );
}

/// A word becomes one quoted phrase. Outside quotes `|` is OR, `!` is NOT and `ext:` is a function.
#[test]
fn search_string_quotes_the_term_as_one_literal_phrase() {
    let s = build_search(Path::new(r"C:\b"), &q("a|b !c ext:rs"));
    assert_eq!(s, r#""C:\b\" "a|b !c ext:rs""#);
}

/// The mapping of kind and date. An extension group is `;`-separated, folder / file are functions,
/// and a date is `dm:>=`.
#[test]
fn search_string_maps_type_and_after() {
    let base = Path::new(r"C:\b");
    let image = build_search(base, &q("type:image"));
    assert!(image.starts_with(r#""C:\b\" ext:"#), "{image}");
    assert!(image.contains("jpg;") && image.contains(";png"), "{image}");
    assert_eq!(build_search(base, &q("type:folder")), r#""C:\b\" folder:"#);
    assert_eq!(build_search(base, &q("type:file")), r#""C:\b\" file:"#);
    assert_eq!(build_search(base, &q("type:pdf")), r#""C:\b\" ext:pdf"#);
    assert_eq!(
        build_search(base, &q("x after:2026-09-01")),
        r#""C:\b\" "x" dm:>=2026-09-01"#
    );
}

/// Conditions the index cannot express exactly are not taken on (the registry goes on to a scan).
/// `tag:` is taken on because it is checked locally.
#[test]
fn supports_query_declines_what_the_index_cannot_express() {
    // A simple mask can be expressed by the index as a whole-name match (#2217, the same answer as
    // `NameMatcher`).
    assert!(supports_query(&q("rep*")));
    assert!(supports_query(&q("re?ort")));
    // In a word that is not a mask, `[` is not a character-set marker, and the scan matches it
    // partially as a literal too.
    assert!(supports_query(&q("[2024]report")));
    // A mask that contains `;` / `[` has both literal inside quotes, so the answer differs from the
    // OR / character set.
    assert!(!supports_query(&q("*.jpg;*.png")));
    assert!(!supports_query(&q("img[0-9]*")));
    // For a word with whitespace at either end, the trim of `NameMatcher::parse` and the reading of
    // a quoted phrase disagree.
    assert!(!supports_query(&SearchQuery::new(" *.rs")));
    assert!(!supports_query(&SearchQuery::new("*.rs ")));
    assert!(!supports_query(&SearchQuery::new("say \"hi\"")));
    assert!(!supports_query(&q("x content:needle")));
    assert!(!supports_query(&q("empty:folders")));
    assert!(supports_query(&q(
        "report type:image after:2026-01-01 tag:work"
    )));
    assert!(supports_query(&q("type:rs")));
    // The value of `ext:` cannot be protected by quotes. `;` is read as the separator of several
    // extensions and the others as operators.
    assert!(!supports_query(&q("type:foo;bar")));
    // A regular-expression word has a different dialect, and the answers do not line up with the
    // `regex` crate of the scan (#1444).
    assert!(!supports_query(&q("m/^report/")));
    assert!(!supports_query(&q("type:a|b")));
    assert!(!supports_query(&q("type:a:b")));
    assert!(!supports_query(&q("type:a*")));
    assert!(supports_query(&q("type:tar.gz")));
}

/// A mask is passed quoted as well (wildcards work inside quotes too; measured).
#[test]
fn search_string_quotes_a_mask_verbatim() {
    assert_eq!(
        build_search(Path::new(r"C:\b"), &q("*.docx")),
        r#""C:\b\" "*.docx""#
    );
}

/// `size:` / `before:` / `attr:` are not sent to the index (they are left to the later
/// `ItemFilter`, #1356). The query itself is taken on, and the only thing checked is that these
/// conditions do not appear in the mapped search string.
#[test]
fn size_before_attr_are_left_to_the_post_filter() {
    let query = q("report size:>10MB before:2026-01-01 attr:hidden");
    assert!(supports_query(&query));
    let search = build_search(Path::new(r"C:\b"), &query);
    assert!(!search.contains("size"), "{search:?}");
    assert!(!search.contains("before"), "{search:?}");
    assert!(!search.contains("attr"), "{search:?}");
    assert!(!search.contains("dm:<"), "{search:?}");
}

// ─── Coverage (the index scope and exclusion settings of Everything.ini) ─

use super::coverage::{IndexSettings, config_override, settings_file_for};

/// Only the keys that matter for the decision, copied from the ini of Everything 1.4.1.1032 on the
/// development machine (`C:` indexed as a whole, `Q:` indexed with `home\x` as its root, no
/// exclusions).
const INI_DEFAULT: &str = "[Everything]\r\n\
exclude_list_enabled=1\r\n\
exclude_hidden_files_and_folders=0\r\n\
exclude_system_files_and_folders=0\r\n\
include_only_files=\r\n\
exclude_files=\r\n\
ntfs_volume_paths=\"C:\",\"Q:\"\r\n\
ntfs_volume_roots=\"\",\"home\\\\x\"\r\n\
ntfs_volume_includes=1,1\r\n\
ntfs_volume_include_onlys=\"\",\"\"\r\n\
refs_volume_paths=\r\n\
refs_volume_includes=\r\n\
folders=\r\n\
exclude_folders=\r\n";

fn ini(replacements: &[(&str, &str)]) -> IndexSettings {
    let mut text = INI_DEFAULT.to_string();
    for (from, to) in replacements {
        assert!(text.contains(from), "{from} is not in INI_DEFAULT");
        text = text.replace(from, to);
    }
    IndexSettings::parse(&text)
}

/// The index scope: a whole volume (`C:\`) and a volume with a root (`Q:\home\x\`).
#[test]
fn indexed_roots_come_from_volume_paths_and_roots() {
    let s = ini(&[]);
    assert_eq!(s.roots, vec![r"C:\", r"Q:\home\x\"]);
    assert_eq!(s.covers_fully(r"C:\work\"), Ok(()));
    assert_eq!(s.covers_fully(r"c:\"), Ok(()));
    assert_eq!(s.covers_fully(r"Q:\home\x\deep\"), Ok(()));
    assert!(
        s.covers_fully(r"Q:\home\").is_err(),
        "above the root only part is in the index"
    );
    assert!(s.covers_fully(r"Q:\other\").is_err());
    assert!(
        s.covers_fully(r"D:\share\").is_err(),
        "a volume that is not in the index"
    );
}

/// A volume that is "not included" and a volume with include-only are out of scope. The folder
/// index is in scope.
#[test]
fn excluded_and_include_only_volumes_do_not_count_as_roots() {
    let off = ini(&[("ntfs_volume_includes=1,1", "ntfs_volume_includes=1,0")]);
    assert!(off.covers_fully(r"Q:\home\x\").is_err());

    let only = ini(&[(
        "ntfs_volume_include_onlys=\"\",\"\"",
        "ntfs_volume_include_onlys=\"\",\"home\\\\x\\\\public\"",
    )]);
    assert!(only.covers_fully(r"Q:\home\x\").is_err());
    assert_eq!(
        only.covers_fully(r"C:\work\"),
        Ok(()),
        "it does not affect other volumes"
    );

    // `folders=` also appears at the end of `exclude_folders=`, so replace it together with the
    // line start.
    let folder = ini(&[(
        "\r\nfolders=",
        "\r\nfolders=\"\\\\\\\\nas\\\\share\\\\docs\"",
    )]);
    assert_eq!(folder.covers_fully(r"\\nas\share\docs\2026\"), Ok(()));
    assert!(folder.covers_fully(r"\\nas\share\").is_err());
}

/// The hidden/system exclusions and file name patterns apply to every base.
#[test]
fn global_exclusions_make_every_base_uncovered() {
    let hidden = ini(&[(
        "exclude_hidden_files_and_folders=0",
        "exclude_hidden_files_and_folders=1",
    )]);
    assert!(hidden.covers_fully(r"C:\work\").is_err());
    let files = ini(&[("exclude_files=", "exclude_files=*.tmp;*.bak")]);
    assert!(files.covers_fully(r"C:\work\").is_err());
}

/// An excluded folder matters only when it overlaps the base (inside, an ancestor, or the base
/// itself). An exclusion of an unrelated place, or an exclusion list that is itself disabled, is
/// covered. One with a wildcard is treated as not covered, because where it applies is unknown.
#[test]
fn excluded_folders_matter_only_when_they_overlap_the_base() {
    let with = |folders: &str| ini(&[("exclude_folders=", &format!("exclude_folders={folders}"))]);
    assert!(
        with(r"C:\work\private").covers_fully(r"C:\work\").is_err(),
        "inside"
    );
    assert!(
        with(r"c:\WORK").covers_fully(r"C:\work\sub\").is_err(),
        "ancestor (different case)"
    );
    assert!(
        with(r"C:\work").covers_fully(r"C:\work\").is_err(),
        "the base itself"
    );
    assert!(
        with(r"D:\other;C:\workshop")
            .covers_fully(r"C:\work\")
            .is_ok(),
        "unrelated"
    );
    assert!(
        with(r"*\node_modules").covers_fully(r"C:\work\").is_err(),
        "wildcard"
    );

    let disabled = ini(&[
        ("exclude_list_enabled=1", "exclude_list_enabled=0"),
        ("exclude_folders=", r"exclude_folders=C:\work\private"),
    ]);
    assert_eq!(disabled.covers_fully(r"C:\work\"), Ok(()));
}

/// `-config` on the command line has the highest priority for where the settings really are. If
/// there is none, `app_data` beside the executable decides: with `app_data=1` the `%APPDATA%` side,
/// otherwise (portable) the file beside it itself.
#[test]
fn settings_file_follows_config_override_then_the_app_data_flag() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("Everything.exe");
    let beside = dir.path().join("Everything.ini");
    std::fs::write(&beside, "[Everything]\r\napp_data=0\r\n").unwrap();

    assert_eq!(
        settings_file_for(&exe, r#""C:\tools\Everything.exe" -startup"#),
        Some(beside.clone())
    );
    assert_eq!(
        settings_file_for(
            &exe,
            r#""C:\tools\Everything.exe" -config "C:\my cfg\ev.ini""#
        ),
        Some(PathBuf::from(r"C:\my cfg\ev.ini")),
        "a quoted absolute path"
    );
    assert_eq!(
        settings_file_for(&exe, r#"Everything.exe -CONFIG custom.ini -startup"#),
        Some(dir.path().join("custom.ini")),
        "a relative path is based on the executable's folder; case-insensitive"
    );
    assert_eq!(
        config_override(r#""C:\t\Everything.exe" -config"#),
        None,
        "no value"
    );

    std::fs::write(&beside, "[Everything]\r\napp_data=1\r\n").unwrap();
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"))
        .filter(|p| p.is_file());
    assert_eq!(
        settings_file_for(&exe, r#""C:\tools\Everything.exe""#),
        appdata,
        "the %APPDATA% side (None if it does not exist)"
    );
}

/// A `,` inside the quoted comma form is not a separator (a Windows folder name can contain it).
/// Simply splitting on `,` would turn `"C:\\foo,bar"` into `C:\foo` and `bar`, and miss both the
/// overlap with an exclusion and the index root (a review finding of PR#2096). The `\"` escape is
/// read by the same rule.
#[test]
fn quoted_lists_keep_commas_and_escapes_inside_quotes() {
    // An excluded folder with a comma: if the base is inside it, it is not covered.
    let excluded = ini(&[(
        "exclude_folders=",
        r#"exclude_folders="C:\\foo,bar","D:\\x""#,
    )]);
    assert_eq!(excluded.folders, vec![r"C:\foo,bar", r"D:\x"]);
    assert!(excluded.covers_fully(r"C:\foo,bar\sub\").is_err());
    assert!(
        excluded.covers_fully(r"C:\foo\").is_ok(),
        "`C:\\foo` is not excluded"
    );

    // A folder index entry with a comma: under that folder is in scope, outside is out of scope.
    let root = ini(&[("\r\nfolders=", "\r\nfolders=\"\\\\\\\\nas\\\\a,b\"")]);
    assert_eq!(root.covers_fully(r"\\nas\a,b\sub\"), Ok(()));
    assert!(root.covers_fully(r"\\nas\a\").is_err());

    // Positions do not shift in the parallel lists of volumes either.
    let roots = ini(&[(
        r#"ntfs_volume_roots="","home\\x""#,
        r#"ntfs_volume_roots="","x,y""#,
    )]);
    assert_eq!(roots.roots, vec![r"C:\", r"Q:\x,y\"]);

    // An escaped quote.
    let quoted = ini(&[("exclude_folders=", r#"exclude_folders="C:\\say \"hi\"""#)]);
    assert_eq!(quoted.folders, vec![r#"C:\say "hi""#]);
}

/// Only 1.4.x takes on the index. Even if the 1.5 alpha shows the same window as 1.4, it is
/// rejected by version.
#[test]
fn only_everything_1_4_is_accepted_for_the_index() {
    assert!(ipc::is_supported_version([1, 4, 1, 1032]));
    assert!(ipc::is_supported_version([1, 4, 0, 0]));
    assert!(!ipc::is_supported_version([1, 5, 0, 1391]));
    assert!(!ipc::is_supported_version([1, 3, 4, 686]));
    assert!(!ipc::is_supported_version([2, 0, 0, 0]));
}

// ─── WM_COPYDATA payload (#3226) ─────────────────────────────────────────

/// The id and sender a test reply window waits for.
const TEST_REPLY_ID: u32 = 0xF3A9_17C5;
const TEST_SENDER: usize = 0x206C2;

fn expected() -> ipc::ExpectedReply {
    ipc::ExpectedReply {
        id: TEST_REPLY_ID,
        sender: windows::Win32::Foundation::HWND(TEST_SENDER as *mut _),
    }
}

fn copydata(cb: u32, data: *const u8) -> COPYDATASTRUCT {
    copydata_with_id(TEST_REPLY_ID as usize, cb, data)
}

fn copydata_with_id(id: usize, cb: u32, data: *const u8) -> COPYDATASTRUCT {
    COPYDATASTRUCT {
        dwData: id,
        cbData: cb,
        lpData: data as *mut _,
    }
}

/// Sends `cds` to the reply window as `sender` and returns what the procedure answered.
fn send_copydata(window: &ipc::ReplyWindow, sender: usize, cds: &COPYDATASTRUCT) -> isize {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COPYDATA};
    // SAFETY: a window of this thread, so the procedure runs synchronously while `cds` lives.
    unsafe {
        SendMessageW(
            window.hwnd(),
            WM_COPYDATA,
            Some(WPARAM(sender)),
            Some(LPARAM(cds as *const COPYDATASTRUCT as isize)),
        )
    }
    .0
}

/// Any process can send a `WM_COPYDATA` with a null pointer. It is an empty payload, not a slice
/// built from null (which aborts a debug build inside the window procedure).
#[test]
fn copydata_payload_null_pointer_is_empty() {
    // SAFETY: a null pointer is never dereferenced.
    assert!(unsafe { ipc::copydata_payload(&copydata(0, std::ptr::null())) }.is_empty());
    assert!(unsafe { ipc::copydata_payload(&copydata(4, std::ptr::null())) }.is_empty());
}

/// A non-empty payload is copied as it is (the empty case must not swallow real replies).
#[test]
fn copydata_payload_copies_bytes() {
    let bytes = [1u8, 2, 3, 4, 5];
    // SAFETY: `bytes` lives for the call and has `cbData` bytes.
    let payload = unsafe { ipc::copydata_payload(&copydata(5, bytes.as_ptr())) };
    assert_eq!(payload, bytes);
}

/// The reply window itself takes a null `WM_COPYDATA`, answers it and stores an empty payload (which
/// `parse_reply` then rejects), so the window procedure goes through the null-safe copy.
#[test]
fn reply_window_accepts_null_copydata() {
    let window = ipc::ReplyWindow::new().unwrap();
    window.expect_reply(expected());
    let result = send_copydata(&window, TEST_SENDER, &copydata(0, std::ptr::null()));
    assert_eq!(result, 1);
    assert_eq!(window.take_reply(), Some(Vec::new()));
}

// ─── Reply matching (#3283) ──────────────────────────────────────────────

/// A reply whose `dwData` is not this request's id is dropped as if it never came (any process on
/// the desktop can send one, and a fixed id let it answer with rows of its own choosing). The wait
/// goes on, so the genuine reply that follows is still taken.
#[test]
fn reply_window_ignores_a_wrong_reply_id() {
    let window = ipc::ReplyWindow::new().unwrap();
    window.expect_reply(expected());
    let fake = [9u8, 9];
    let cds = copydata_with_id(TEST_REPLY_ID as usize ^ 1, 2, fake.as_ptr());
    assert_eq!(send_copydata(&window, TEST_SENDER, &cds), 0);
    assert_eq!(window.take_reply(), None);
    let bytes = [1u8, 2, 3];
    assert_eq!(
        send_copydata(&window, TEST_SENDER, &copydata(3, bytes.as_ptr())),
        1
    );
    assert_eq!(window.take_reply(), Some(bytes.to_vec()));
}

/// A stray `WM_COPYDATA` from another window does not cost the request its reply.
#[test]
fn reply_window_still_takes_the_reply_after_a_stray_message() {
    let window = ipc::ReplyWindow::new().unwrap();
    window.expect_reply(expected());
    let bytes = [1u8, 2, 3];
    let stray = copydata_with_id(TEST_REPLY_ID as usize ^ 1, 3, bytes.as_ptr());
    assert_eq!(send_copydata(&window, TEST_SENDER + 2, &stray), 0);
    assert_eq!(
        send_copydata(&window, TEST_SENDER, &copydata(3, bytes.as_ptr())),
        1
    );
    assert_eq!(window.take_reply(), Some(bytes.to_vec()));
}

/// A reply with the right id from a window other than Everything's is dropped too.
#[test]
fn reply_window_ignores_a_reply_from_another_window() {
    let window = ipc::ReplyWindow::new().unwrap();
    window.expect_reply(expected());
    let bytes = [1u8, 2, 3];
    let cds = copydata(3, bytes.as_ptr());
    assert_eq!(send_copydata(&window, TEST_SENDER + 2, &cds), 0);
    assert_eq!(send_copydata(&window, 0, &cds), 0);
    assert_eq!(window.take_reply(), None);
}

/// With no request outstanding (before the first query, or after one timed out) nothing is a reply.
#[test]
fn reply_window_ignores_a_reply_with_no_request_outstanding() {
    let window = ipc::ReplyWindow::new().unwrap();
    let bytes = [1u8, 2, 3];
    assert_eq!(
        send_copydata(&window, TEST_SENDER, &copydata(3, bytes.as_ptr())),
        0
    );
    assert_eq!(window.take_reply(), None);
}

/// One request takes one reply: a second matching copy cannot replace the one already taken.
#[test]
fn reply_window_takes_one_reply_per_request() {
    let window = ipc::ReplyWindow::new().unwrap();
    window.expect_reply(expected());
    let first = [1u8, 2, 3];
    let second = [9u8, 9];
    assert_eq!(
        send_copydata(&window, TEST_SENDER, &copydata(3, first.as_ptr())),
        1
    );
    assert_eq!(
        send_copydata(&window, TEST_SENDER, &copydata(2, second.as_ptr())),
        0
    );
    assert_eq!(window.take_reply(), Some(first.to_vec()));
}

// A stand-in for Everything's IPC window on the test thread: `query` sends it the request
// synchronously, it records the reply window and the id from the request, and answers through
// `SendMessageW` the way Everything does (`wParam` = its own window) when `FAKE_ANSWERS` is set.
thread_local! {
    static FAKE_ANSWERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAKE_SEEN: std::cell::Cell<Option<(usize, u32)>> = const { std::cell::Cell::new(None) };
}

unsafe extern "system" fn fake_everything_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, SendMessageW, WM_COPYDATA};
    if msg != WM_COPYDATA {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `query` sends a `COPYDATASTRUCT` over its request bytes from this same thread.
    let request = unsafe { ipc::copydata_payload(&*(lparam.0 as *const COPYDATASTRUCT)) };
    let id = u32::from_le_bytes(request[4..8].try_into().unwrap());
    FAKE_SEEN.set(Some((wparam.0, id)));
    if FAKE_ANSWERS.get() {
        let reply = encode_reply(7, &[(0, "a.txt", r"C:\a.txt", 1, 0, 0, 0x20)]);
        let cds = copydata_with_id(id as usize, reply.len() as u32, reply.as_ptr());
        // SAFETY: the reply window lives on this thread, so this runs while `cds` and `reply` live.
        unsafe {
            SendMessageW(
                HWND(wparam.0 as *mut _),
                WM_COPYDATA,
                Some(WPARAM(hwnd.0 as usize)),
                Some(LPARAM(&cds as *const COPYDATASTRUCT as isize)),
            )
        };
    }
    LRESULT(1)
}

/// A message-only window running [`fake_everything_proc`]. Destroyed on drop.
struct FakeEverything(windows::Win32::Foundation::HWND);

impl FakeEverything {
    fn new(answers: bool) -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
        };
        use windows::core::w;
        static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let class = w!("NextFilerTestFakeEverything");
        REGISTERED.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(fake_everything_proc),
                lpszClassName: class,
                ..Default::default()
            };
            // SAFETY: a static class name and a procedure defined above.
            unsafe { RegisterClassW(&wc) };
        });
        FAKE_ANSWERS.set(answers);
        FAKE_SEEN.set(None);
        // SAFETY: a message-only window of the class registered above.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                windows::core::PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        Self(hwnd)
    }
}

impl Drop for FakeEverything {
    fn drop(&mut self) {
        // SAFETY: a window this test created on this thread.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

/// The whole round trip: the reply that carries the request's id and names the window the request
/// went to is taken and parsed.
#[test]
fn query_takes_the_reply_that_echoes_its_id() {
    let everything = FakeEverything::new(true);
    let window = ipc::ReplyWindow::new().unwrap();
    let deadline = std::time::Duration::from_secs(5);
    let reply = window
        .query(everything.0, "x", 0, 10, deadline, None)
        .unwrap();
    assert_eq!(reply.total, 7);
    assert_eq!(reply.hits.len(), 1);
    let (reply_hwnd, _) = FAKE_SEEN.get().expect("the request reached the window");
    assert_eq!(reply_hwnd, window.hwnd().0 as usize);
}

/// A reply that comes after the request stopped waiting (here a timeout) belongs to no request,
/// even with the right id and sender.
#[test]
fn query_drops_a_reply_that_comes_after_it_stopped_waiting() {
    let everything = FakeEverything::new(false);
    let window = ipc::ReplyWindow::new().unwrap();
    let deadline = std::time::Duration::from_millis(30);
    assert_eq!(
        window.query(everything.0, "x", 0, 10, deadline, None),
        Err(IpcError::Timeout)
    );
    let (_, id) = FAKE_SEEN.get().expect("the request reached the window");
    let bytes = [1u8, 2, 3];
    let late = copydata_with_id(id as usize, 3, bytes.as_ptr());
    assert_eq!(send_copydata(&window, everything.0.0 as usize, &late), 0);
    assert_eq!(window.take_reply(), None);
}

/// The id is drawn per request: never 0 (a zeroed `dwData` must not match) and not a fixed value.
#[test]
fn reply_ids_are_nonzero_and_vary() {
    let ids: std::collections::HashSet<u32> = (0..64).map(|_| ipc::new_reply_id()).collect();
    assert!(!ids.contains(&0));
    assert!(ids.len() > 1, "{ids:?}");
}

/// A switch can start with `/` too (the official command line specification). A prefix match does
/// not pick it up.
#[test]
fn config_override_accepts_slash_switches() {
    assert_eq!(
        config_override(r#"Everything.exe /config "C:\my cfg\ev.ini""#),
        Some(PathBuf::from(r"C:\my cfg\ev.ini"))
    );
    assert_eq!(
        config_override("Everything.exe /CONFIG custom.ini"),
        Some(PathBuf::from("custom.ini"))
    );
    assert_eq!(config_override("Everything.exe -configx a.ini"), None);
}
// ─── IPC bytes ───────────────────────────────────────────────────────────

#[test]
fn request_layout_matches_the_query2_header() {
    use windows::Win32::Foundation::HWND;
    let bytes = ipc::encode_request(HWND(0x1234 as *mut _), 0xF3A9_17C5, "\"C:\\\" x", 7, 1000);
    let dword = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    assert_eq!(dword(0), 0x1234, "reply hwnd");
    assert_eq!(dword(1), 0xF3A9_17C5, "reply id (the reply's dwData)");
    assert_eq!(dword(2), 0, "search flags");
    assert_eq!(dword(3), 7, "offset");
    assert_eq!(dword(4), 1000, "max results");
    assert_eq!(dword(5), REQUEST_FLAGS);
    assert_eq!(dword(6), ipc::SORT_PATH_ASCENDING);
    let text: Vec<u16> = bytes[28..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(
        String::from_utf16(&text[..text.len() - 1]).unwrap(),
        "\"C:\\\" x"
    );
    assert_eq!(*text.last().unwrap(), 0, "NUL terminated");
}

/// Builds `EVERYTHING_IPC_LIST2` by hand. `items` is (flags, name, full_path, size, created,
/// modified, attributes).
fn encode_reply(total: u32, items: &[(u32, &str, &str, u64, u64, u64, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for dword in [
        total,
        items.len() as u32,
        0,
        REQUEST_FLAGS,
        ipc::SORT_PATH_ASCENDING,
    ] {
        out.extend_from_slice(&dword.to_le_bytes());
    }
    let header_len = 20 + items.len() * 8;
    let mut data = Vec::new();
    let mut table = Vec::new();
    for (flags, name, full, size, created, modified, attrs) in items {
        table.push((*flags, (header_len + data.len()) as u32));
        for s in [name, full] {
            let units: Vec<u16> = s.encode_utf16().collect();
            data.extend_from_slice(&(units.len() as u32).to_le_bytes());
            for u in &units {
                data.extend_from_slice(&u.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
        }
        data.extend_from_slice(&size.to_le_bytes());
        data.extend_from_slice(&created.to_le_bytes());
        data.extend_from_slice(&modified.to_le_bytes());
        data.extend_from_slice(&attrs.to_le_bytes());
    }
    for (flags, off) in table {
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
}

/// The FILETIME of 1970-01-01 00:00:01 UTC.
const ONE_SECOND_AFTER_EPOCH: u64 = 116_444_736_000_000_000 + 10_000_000;

#[test]
fn reply_parser_reads_query2_items_in_request_flag_order() {
    let bytes = encode_reply(
        42,
        &[
            (
                1,
                "Program Files",
                r"C:\Program Files",
                0,
                0,
                ONE_SECOND_AFTER_EPOCH,
                0x11,
            ),
            (
                0,
                "報告.txt",
                r"C:\base\a\b\報告.txt",
                1234,
                ONE_SECOND_AFTER_EPOCH,
                0,
                0x20,
            ),
        ],
    );
    let reply = ipc::parse_reply(&bytes).unwrap();
    assert_eq!(reply.total, 42);
    assert_eq!(reply.offset, 0);
    assert_eq!(reply.hits.len(), 2);
    let folder = &reply.hits[0];
    assert_eq!(folder.name, "Program Files");
    assert_eq!(folder.full_path, r"C:\Program Files");
    assert!(folder.is_folder);
    assert_eq!(folder.attributes, 0x11);
    assert!(folder.created.is_none(), "FILETIME 0 is None");
    assert_eq!(
        folder.modified,
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
    );
    let file = &reply.hits[1];
    assert_eq!(file.name, "報告.txt");
    assert_eq!(file.full_path, r"C:\base\a\b\報告.txt");
    assert!(!file.is_folder);
    assert_eq!(file.size, 1234);
    assert!(file.created.is_some() && file.modified.is_none());
}

/// Right after an item is moved or deleted, Everything still returns it for a second or two, with
/// all bits set as the creation time and as the size of a folder (measured, #3407). The row is read
/// with no creation time; the other fields stay.
#[test]
fn reply_parser_reads_a_vanished_item_without_a_creation_time() {
    let bytes = encode_reply(
        1,
        &[(
            1,
            "dirA",
            r"C:\base\dirA",
            u64::MAX,
            u64::MAX,
            ONE_SECOND_AFTER_EPOCH,
            0x10,
        )],
    );
    let reply = ipc::parse_reply(&bytes).unwrap();
    let hit = &reply.hits[0];
    assert_eq!(hit.full_path, r"C:\base\dirA");
    assert_eq!(hit.created, None);
    assert_eq!(hit.size, u64::MAX, "passed through");
    assert_eq!(
        hit.modified,
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
    );
}

#[test]
fn reply_parser_rejects_a_truncated_buffer() {
    let bytes = encode_reply(1, &[(0, "x.txt", r"C:\x.txt", 1, 0, 0, 0x20)]);
    for cut in [3, 19, 25, 40, bytes.len() - 1] {
        assert!(
            matches!(ipc::parse_reply(&bytes[..cut]), Err(IpcError::Malformed(_))),
            "cut at {cut}"
        );
    }
    // A reply with a flag that was not requested (an unknown bit) set is regarded as broken too.
    let mut odd = bytes.clone();
    odd[12..16].copy_from_slice(&0x8000_0000u32.to_le_bytes());
    assert!(matches!(
        ipc::parse_reply(&odd),
        Err(IpcError::Malformed(_))
    ));
}

// ─── Building rows ───────────────────────────────────────────────────────

fn hit(name: &str, full: &str, attrs: u32) -> Hit {
    Hit {
        name: name.to_string(),
        full_path: full.to_string(),
        is_folder: attrs & 0x10 != 0,
        size: 0,
        created: None,
        modified: None,
        attributes: attrs,
    }
}

/// The location is the sequence of parent names seen from the origin, directly under the origin it
/// is `None`, and outside the origin it is dropped. Even if the spelling of the base differs (in
/// case), the same rows result.
#[test]
fn hits_become_items_relative_to_the_base_and_outsiders_are_dropped() {
    let mut cache = HashMap::new();
    let items = hits_to_items(
        r"c:\BASE\",
        vec![
            hit("f.txt", r"C:\base\a\b\f.txt", 0x20),
            hit("g.zip", r"C:\base\g.zip", 0x20),
            hit("a", r"C:\base\a", 0x10),
            hit("link", r"C:\base\a\link", 0x420),
            hit("h.txt", r"C:\other\h.txt", 0x20),
            hit("i.txt", r"C:\base2\i.txt", 0x20),
        ],
        &mut cache,
    );
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["f.txt", "g.zip", "a", "link"]);

    let deep = &items[0];
    assert_eq!(deep.path, PathBuf::from(r"C:\base\a\b\f.txt"));
    let rel = deep
        .relative_dir
        .as_ref()
        .expect("a deep row has a location");
    assert_eq!(rel.display(), r"a\b");
    assert_eq!(
        rel.location().cloned(),
        Some(VirtualPath::Physical(PathBuf::from(r"C:\base\a\b")))
    );
    assert_eq!(deep.file_type, FileType::File);

    assert!(
        items[1].relative_dir.is_none(),
        "directly under the origin has no location"
    );
    assert_eq!(items[1].file_type, FileType::Archive);
    assert_eq!(items[2].file_type, FileType::Directory);
    assert_eq!(items[3].file_type, FileType::Symlink);
    assert_eq!(items[3].relative_dir.as_ref().unwrap().display(), "a");
    assert_eq!(cache.len(), 3, "a location is shared per folder");
}

// ─── Real machine ────────────────────────────────────────────────────────

/// Sends queries to a really resident Everything. CI has no Everything, so this is `--ignored`
/// only. The results confirmed on the development machine (Everything 1.4.1.1032) are in
/// `docs/dev/development/search_backends.md`.
#[test]
#[ignore = "requires a running Everything on the developer machine"]
fn live_everything_answers_for_the_repo_source_tree() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let index = EverythingIndex;
    assert!(
        index.covers(&src, None),
        "Everything must index the repository"
    );
    assert!(!index.covers(Path::new(r"C:\nonexistent_dir_651_xyz"), None));
    let mut sink = VecSink::default();
    index
        .search(&src, &q("search_query type:rs"), &mut sink, None)
        .unwrap();
    let hit = sink
        .items
        .iter()
        .find(|i| i.name == "search_query.rs")
        .expect("search_query.rs is found through the index");
    assert_eq!(
        hit.relative_dir.as_ref().unwrap().display(),
        r"domain\virtual_path"
    );
    assert!(hit.size > 0 && hit.last_modified.is_some());

    // A mask (`*.rs`) is answered from the index and gives the same count as a scan (#2217).
    let mut mask_sink = VecSink::default();
    index
        .search(&src, &q("*.rs"), &mut mask_sink, None)
        .unwrap();
    assert_eq!(mask_sink.items.len(), count_rs_files(&src));

    assert!(ipc::probe_version().is_some());
    let parts = ipc::probe_version_parts(ipc::find_everything_window().unwrap()).unwrap();
    assert!(ipc::is_supported_version(parts), "{parts:?}");
    // The command line used to prove coverage can really be read from the other process's PEB.
    let hwnd = ipc::find_everything_window().unwrap();
    let mut pid = 0u32;
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid))
    };
    let command_line = super::coverage::process_command_line(pid).expect("command line");
    assert!(
        command_line.to_ascii_lowercase().contains("everything"),
        "{command_line:?}"
    );
}

/// Counts the `.rs` files by recursion with `std::fs::read_dir` alone (an independent answer that
/// does not go through the index).
fn count_rs_files(dir: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            count += count_rs_files(&path);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            count += 1;
        }
    }
    count
}
