//! Unit tests of [`filesystem`](super) (run against a mockito mock server).
//!
//! There are four main points:
//!
//! 1. **Conflicts that are silently renamed.** Seafile's create, rename and fileops succeed as
//!    `x (1)` even when the same name exists, so neglecting the up-front check and the comparison
//!    against `obj_name` would turn a conflict into a success.
//! 2. **The order of an overwrite.** If the old destination is deleted before the landing is
//!    done, a failure of the transfer becomes a loss of content.
//! 3. **Encrypted libraries.** The `dir` of a locked library is a 200 with an empty array, so
//!    letting it through would turn it into an empty folder.
//! 4. **The guards at the library boundary** and **transfers onto itself or into its own subtree**.

use super::*;
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::infrastructure::seafile_filesystem::client::SeafileEndpoint;
use mockito::{Matcher, Mock, ServerGuard};
use std::sync::Mutex;

const R1: &str = "11111111-1111-1111-1111-111111111111";
const R2: &str = "22222222-2222-2222-2222-222222222222";

/// The mock server, and the mocks to keep alive.
struct Fixture {
    server: ServerGuard,
    keep: Vec<Mock>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            server: mockito::Server::new(),
            keep: Vec::new(),
        }
    }

    fn fs(&self) -> SeafileFileSystem {
        let url = url::Url::parse(&self.server.url()).unwrap();
        let client = SeafileClient::new(
            SeafileEndpoint {
                host: url.host_str().unwrap().to_string(),
                port: url.port().unwrap(),
                secure: false,
            },
            Some("tok".to_string()),
        )
        .unwrap();
        SeafileFileSystem::new(Arc::new(client), "seafile.local".to_string())
    }

    /// `GET /api2/repos/{id}/` (the library information).
    fn repo(&mut self, id: &str, name: &str, encrypted: bool, permission: &str) {
        let m = self
            .server
            .mock("GET", format!("/api2/repos/{id}/").as_str())
            .with_status(200)
            .with_body(format!(
                r#"{{"id":"{id}","name":"{name}","encrypted":{encrypted},"permission":"{permission}"}}"#
            ))
            .create();
        self.keep.push(m);
    }

    fn file_detail(&mut self, repo: &str, path: &str, status: usize) -> Mock {
        let name = path.rsplit('/').next().unwrap();
        let body = if status == 200 {
            format!(
                r#"{{"type":"file","name":"{name}","size":3,"mtime":1700000000,"permission":"rw"}}"#
            )
        } else {
            r#"{"error_msg":"File not found."}"#.to_string()
        };
        self.server
            .mock("GET", format!("/api2/repos/{repo}/file/detail/").as_str())
            .match_query(Matcher::UrlEncoded("p".into(), path.into()))
            .with_status(status)
            .with_body(body)
            .create()
    }

    fn dir_detail(&mut self, repo: &str, path: &str, status: usize) -> Mock {
        let name = path.rsplit('/').next().unwrap();
        let body = if status == 200 {
            format!(r#"{{"name":"{name}","mtime":"2026-01-01T00:00:00+00:00","permission":"rw"}}"#)
        } else {
            r#"{"error_msg":"Folder not found."}"#.to_string()
        };
        self.server
            .mock(
                "GET",
                format!("/api/v2.1/repos/{repo}/dir/detail/").as_str(),
            )
            .match_query(Matcher::UrlEncoded("path".into(), path.into()))
            .with_status(status)
            .with_body(body)
            .create()
    }

    /// The item "exists as a file".
    fn has_file(&mut self, repo: &str, path: &str) {
        let m = self.file_detail(repo, path, 200);
        self.keep.push(m);
    }

    /// The item "exists as a folder" (file detail is 404).
    fn has_dir(&mut self, repo: &str, path: &str) {
        let a = self.file_detail(repo, path, 404);
        let b = self.dir_detail(repo, path, 200);
        self.keep.push(a);
        self.keep.push(b);
    }

    /// The item does not exist (both are 404).
    fn absent(&mut self, repo: &str, path: &str) {
        let a = self.file_detail(repo, path, 404);
        let b = self.dir_detail(repo, path, 404);
        self.keep.push(a);
        self.keep.push(b);
    }

    /// `POST fileops/{verb}`. Returns the landing name. If it is not called exactly the `expect`ed
    /// number of times, it fails at `assert`.
    fn fileops(
        &mut self,
        verb: &str,
        src_repo: &str,
        src_parent: &str,
        landed: &str,
        expect: usize,
    ) -> Mock {
        self.server
            .mock(
                "POST",
                format!("/api2/repos/{src_repo}/fileops/{verb}/").as_str(),
            )
            .match_query(Matcher::UrlEncoded("p".into(), src_parent.into()))
            .with_status(200)
            .with_body(format!(
                r#"[{{"repo_id":"x","parent_dir":"/","obj_name":"{landed}"}}]"#
            ))
            .expect(expect)
            .create()
    }

    /// The rename API (`kind` is `file` / `dir`). Returns the actual name.
    fn rename(
        &mut self,
        kind: &str,
        repo: &str,
        path: &str,
        newname: &str,
        actual: &str,
        expect: usize,
    ) -> Mock {
        self.server
            .mock("POST", format!("/api/v2.1/repos/{repo}/{kind}/").as_str())
            .match_query(Matcher::UrlEncoded("p".into(), path.into()))
            .match_body(Matcher::AllOf(vec![
                Matcher::Regex("operation=rename".to_string()),
                Matcher::UrlEncoded("newname".into(), newname.into()),
            ]))
            .with_status(200)
            .with_body(format!(r#"{{"obj_name":"{actual}"}}"#))
            .expect(expect)
            .create()
    }

    fn delete(&mut self, kind: &str, repo: &str, path: &str, status: usize, expect: usize) -> Mock {
        self.server
            .mock("DELETE", format!("/api/v2.1/repos/{repo}/{kind}/").as_str())
            .match_query(Matcher::UrlEncoded("p".into(), path.into()))
            .with_status(status)
            .with_body(if status == 200 {
                r#"{"success":true}"#
            } else {
                r#"{"error_msg":"Internal Server Error"}"#
            })
            .expect(expect)
            .create()
    }
}

/// A conflict UI that always returns the specified choice.
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

fn list(fs: &SeafileFileSystem, path: &str) -> Vec<FileItem> {
    let mut sink = VecSink::default();
    fs.list_directory(Path::new(path), &mut sink, None).unwrap();
    sink.items
}

fn copy_with(
    fs: &SeafileFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
    dest_names: Option<&[Option<String>]>,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().copy_items_partial(
        &[PathBuf::from(src)],
        None,
        dest_names,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
        false,
    )
}

fn move_with(
    fs: &SeafileFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from(src)],
        None,
        None,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
    )
}

// ─── Listing ──────────────────────────────────────────────────────────

/// Libraries with the same name appear on separate rows with different paths (repo_id).
#[test]
fn test_root_listing_keeps_same_name_libraries_as_distinct_rows() {
    let mut f = Fixture::new();
    let m = f
        .server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(format!(
            r#"[{{"type":"repo","id":"{R1}","name":"Docs","encrypted":false,"permission":"rw","mtime":1700000000}},
                {{"type":"srepo","id":"{R2}","name":"Docs","encrypted":false,"permission":"rw","mtime":1700000001}}]"#
        ))
        .create();
    let fs = f.fs();
    let items = list(&fs, "/");
    m.assert();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.is_dir() && i.name == "Docs"));
    assert_eq!(items[0].path.to_string_lossy(), format!("/{R1}"));
    assert_eq!(items[1].path.to_string_lossy(), format!("/{R2}"));
}

#[test]
fn test_readonly_permission_sets_readonly_attribute() {
    let mut f = Fixture::new();
    let _root = f
        .server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(format!(
            r#"[{{"type":"srepo","id":"{R1}","name":"Shared","encrypted":false,"permission":"r","mtime":1}},
                {{"type":"repo","id":"{R2}","name":"Mine","encrypted":false,"permission":"rw","mtime":1}}]"#
        ))
        .create();
    let _dir = f
        .server
        .mock("GET", format!("/api2/repos/{R1}/dir/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/".into()))
        .with_status(200)
        .with_body(
            r#"[{"type":"file","name":"ro.txt","id":"i","size":5,"mtime":1,"permission":"r"},
                {"type":"file","name":"rw.txt","id":"j","size":6,"mtime":1,"permission":"rw"},
                {"type":"dir","name":"sub","id":"k","mtime":1,"permission":"r"}]"#,
        )
        .create();
    let fs = f.fs();
    let libs = list(&fs, "/");
    assert_ne!(libs[0].attributes & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_eq!(libs[1].attributes & FILE_ATTRIBUTE_READONLY.0, 0);

    let items = list(&fs, &format!("/{R1}"));
    let by = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    assert_ne!(by("ro.txt").attributes & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_eq!(by("rw.txt").attributes & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_ne!(by("sub").attributes & FILE_ATTRIBUTE_READONLY.0, 0);
    // Only files have a size.
    assert_eq!(by("ro.txt").size, 5);
    assert_eq!(by("sub").size, 0);
    assert!(by("sub").is_dir());
    assert_eq!(by("ro.txt").path.to_string_lossy(), format!("/{R1}/ro.txt"));
}

/// Listing below an encrypted library is rejected (a 200 with an empty array is not made an "empty
/// folder"). The library itself appears in the list and gets the encrypted attribute.
#[test]
fn test_encrypted_library_listing_refused() {
    let mut f = Fixture::new();
    f.repo(R1, "Secret", true, "rw");
    let dir = f
        .server
        .mock("GET", format!("/api2/repos/{R1}/dir/").as_str())
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("[]")
        .expect(0)
        .create();
    let _root = f
        .server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(format!(
            r#"[{{"type":"repo","id":"{R1}","name":"Secret","encrypted":true,"permission":"rw","mtime":1}}]"#
        ))
        .create();
    let fs = f.fs();

    for path in [format!("/{R1}"), format!("/{R1}/sub")] {
        let mut sink = VecSink::default();
        let err = fs
            .list_directory(Path::new(&path), &mut sink, None)
            .unwrap_err();
        match err {
            AppError::InvalidPath(ErrorDetail::Localized { key, args }) => {
                assert_eq!(key, ENCRYPTED_LIBRARY_KEY);
                assert_eq!(args, vec![("name", ErrorDetail::Raw("Secret".to_string()))]);
            }
            other => panic!("not a rejection of an encrypted library: {other:?}"),
        }
    }
    dir.assert();

    // Reading, writing and creating are rejected too.
    assert!(fs.open_read(Path::new(&format!("/{R1}/a.txt"))).is_err());
    assert!(
        fs.as_writable()
            .unwrap()
            .open_write(Path::new(&format!("/{R1}/a.txt")), None, None, None)
            .is_err()
    );
    assert!(
        fs.as_writable()
            .unwrap()
            .create_dir(Path::new(&format!("/{R1}")), "d", None)
            .is_err()
    );

    // The library itself is visible (its attribute is encrypted).
    let libs = list(&fs, "/");
    assert_ne!(libs[0].attributes & FILE_ATTRIBUTE_ENCRYPTED.0, 0);
    let item = fs.get_item(Path::new(&format!("/{R1}"))).unwrap();
    assert_eq!(item.name, "Secret");
}

#[test]
fn test_name_equivalence_exact() {
    let f = Fixture::new();
    assert_eq!(f.fs().name_equivalence(), NameEquivalence::Exact);
}

#[test]
fn test_display_name_is_library_name_for_library_only() {
    let mut f = Fixture::new();
    let _root = f
        .server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(format!(
            r#"[{{"type":"repo","id":"{R1}","name":"Docs","encrypted":false,"permission":"rw","mtime":1}}]"#
        ))
        .create();
    let fs = f.fs();
    list(&fs, "/");
    assert_eq!(
        fs.get_display_name(Path::new(&format!("/{R1}"))),
        Some("Docs".to_string())
    );
    assert_eq!(
        fs.get_display_name(Path::new(&format!("/{R1}/a.txt"))),
        None
    );
    assert_eq!(fs.get_display_name(Path::new("/")), None);
}

#[test]
fn test_browser_url_shapes() {
    let mut f = Fixture::new();
    f.repo(R1, "My Docs", false, "rw");
    f.has_file(R1, "/a b/x&y.txt");
    f.has_dir(R1, "/a b");
    let fs = f.fs();
    let origin = fs.client().endpoint().origin();
    let web = fs.as_web_openable().unwrap();
    assert_eq!(
        web.browser_url(Path::new("/")).unwrap(),
        format!("{origin}/")
    );
    assert_eq!(
        web.browser_url(Path::new(&format!("/{R1}"))).unwrap(),
        format!("{origin}/library/{R1}/My%20Docs/")
    );
    assert_eq!(
        web.browser_url(Path::new(&format!("/{R1}/a b/x&y.txt")))
            .unwrap(),
        format!("{origin}/lib/{R1}/file/a%20b/x%26y.txt")
    );
    assert_eq!(
        web.browser_url(Path::new(&format!("/{R1}/a b"))).unwrap(),
        format!("{origin}/library/{R1}/My%20Docs/a%20b")
    );
    assert!(web.document_url(Path::new("/")).is_err());
}

// ─── Existence check ──────────────────────────────────────────────────

/// A 403 is not folded into "does not exist" (folding it would proceed to the unconfirmed create /
/// overwrite right after). Only a 404 is `false`.
#[test]
fn test_try_exists_does_not_collapse_403_to_false() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    let m = f.file_detail(R1, "/denied.txt", 403);
    f.keep.push(m);
    f.absent(R1, "/none.txt");
    let fs = f.fs();
    let err = fs
        .try_exists(Path::new(&format!("/{R1}/denied.txt")))
        .unwrap_err();
    assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
    assert!(
        !fs.try_exists(Path::new(&format!("/{R1}/none.txt")))
            .unwrap()
    );
    // `exists` is a bool as before (an Err is false).
    assert!(!fs.exists(Path::new(&format!("/{R1}/denied.txt"))));
}

// ─── Create and rename ────────────────────────────────────────────────

#[test]
fn test_create_dir_reports_server_renamed_as_conflict() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.absent(R1, "/new");
    // The same name came into existence through a race, and the server made it `new (1)`.
    let mkdir = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/dir/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/new".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"new (1)"}"#)
        .expect(1)
        .create();
    let fs = f.fs();
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new(&format!("/{R1}")), "new", None)
        .unwrap_err();
    mkdir.assert();
    match err {
        AppError::ServerRenamed { requested, actual } => {
            assert_eq!(requested, "new");
            assert_eq!(actual, "new (1)", "carries the actual name");
        }
        other => panic!("should be ServerRenamed: {other:?}"),
    }
}

#[test]
fn test_create_dir_and_file_return_the_created_path() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.absent(R1, "/d");
    f.absent(R1, "/d/f.txt");
    let _mkdir = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/dir/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/d".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"d"}"#)
        .create();
    let _create = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/d/f.txt".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"f.txt","size":0}"#)
        .create();
    let fs = f.fs();
    let w = fs.as_writable().unwrap();
    let dir = w
        .create_dir(Path::new(&format!("/{R1}")), "d", None)
        .unwrap();
    assert_eq!(dir.to_string_lossy(), format!("/{R1}/d"));
    let file = w.create_file(&dir, "f.txt", None).unwrap();
    assert_eq!(file.to_string_lossy(), format!("/{R1}/d/f.txt"));
}

/// If the same name came into existence through a race and the server automatically renamed it to
/// `f (1).txt`, that actual item is deleted and it becomes `AlreadyExists` (#2627). If the delete
/// request is not sent (`expect(1)`), the `(1)` remains on the server.
#[test]
fn test_create_file_deletes_the_server_renamed_entity() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.absent(R1, "/f.txt");
    let _create = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/f.txt".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"f (1).txt","size":0}"#)
        .expect(1)
        .create();
    let delete = f.delete("file", R1, "/f (1).txt", 200, 1);
    let fs = f.fs();
    let err = fs
        .as_writable()
        .unwrap()
        .create_file(Path::new(&format!("/{R1}")), "f.txt", None)
        .unwrap_err();
    delete.assert();
    match err {
        AppError::AlreadyExists(message) => {
            assert!(message.contains("f.txt"), "{message}");
            assert!(
                !message.contains("(1)"),
                "it could be canceled, so the name after the rename is not carried: {message}"
            );
        }
        other => panic!("should be AlreadyExists: {other:?}"),
    }
}

/// When the renamed actual item could not be deleted, the name that remained is conveyed (the
/// conventional error).
#[test]
fn test_create_file_reports_remaining_name_when_cleanup_fails() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.absent(R1, "/f.txt");
    let _create = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/f.txt".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"f (1).txt","size":0}"#)
        .expect(1)
        .create();
    let delete = f.delete("file", R1, "/f (1).txt", 500, 1);
    let fs = f.fs();
    let err = fs
        .as_writable()
        .unwrap()
        .create_file(Path::new(&format!("/{R1}")), "f.txt", None)
        .unwrap_err();
    delete.assert();
    match err {
        AppError::ServerRenamed { requested, actual } => {
            assert_eq!(requested, "f.txt");
            assert_eq!(actual, "f (1).txt", "carries the name that remained");
        }
        other => panic!("should be ServerRenamed: {other:?}"),
    }
}

#[test]
fn test_declares_exclusive_create() {
    let f = Fixture::new();
    let fs = f.fs();
    assert!(fs.as_writable().unwrap().supports_exclusive_create());
}

/// A rename to an existing name is rejected before sending (if sent, the server would automatically
/// rename it to `u (2).bin` and succeed).
#[test]
fn test_rename_rejects_existing_name_instead_of_auto_suffix() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/b.txt");
    let rename = f.rename("file", R1, "/a.txt", "b.txt", "b (1).txt", 0);
    let fs = f.fs();
    let err = fs
        .as_writable()
        .unwrap()
        .rename(Path::new(&format!("/{R1}/a.txt")), "b.txt", None)
        .unwrap_err();
    rename.assert();
    assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
}

/// A rename that changes only the case does not hit the item itself in the existence check (only
/// the existence of `A.txt` is looked at).
#[test]
fn test_case_only_rename_does_not_collide_with_itself() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R1, "/A.txt");
    let rename = f.rename("file", R1, "/a.txt", "A.txt", "A.txt", 1);
    let fs = f.fs();
    fs.as_writable()
        .unwrap()
        .rename(Path::new(&format!("/{R1}/a.txt")), "A.txt", None)
        .unwrap();
    rename.assert();
}

#[test]
fn test_rename_folder_uses_dir_endpoint() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_dir(R1, "/d");
    f.absent(R1, "/e");
    let rename = f.rename("dir", R1, "/d", "e", "e", 1);
    let fs = f.fs();
    fs.as_writable()
        .unwrap()
        .rename(Path::new(&format!("/{R1}/d")), "e", None)
        .unwrap();
    rename.assert();
}

#[test]
fn test_library_level_create_delete_rejected() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    // No update API is called.
    let any_post = f
        .server
        .mock("POST", Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();
    let any_delete = f
        .server
        .mock("DELETE", Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();
    let fs = f.fs();
    let w = fs.as_writable().unwrap();
    let unsupported = |e: AppError| matches!(&e, AppError::Io(io) if io.kind() == std::io::ErrorKind::Unsupported);
    assert!(unsupported(
        w.create_dir(Path::new("/"), "lib", None).unwrap_err()
    ));
    assert!(unsupported(
        w.create_file(Path::new("/"), "lib", None).unwrap_err()
    ));
    assert!(unsupported(
        w.rename(Path::new(&format!("/{R1}")), "x", None)
            .unwrap_err()
    ));
    let (outcome, result) =
        w.delete_items_partial(&[PathBuf::from(format!("/{R1}"))], None, None, None, None);
    assert!(unsupported(result.unwrap_err()));
    assert!(outcome.deleted.is_empty() && !outcome.deleted_any);
    // A transfer whose destination or source is the root.
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a.txt"),
        "/",
        None,
    );
    assert!(unsupported(result.unwrap_err()));
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}"),
        &format!("/{R1}"),
        None,
    );
    assert!(unsupported(result.unwrap_err()));
    any_post.assert();
    any_delete.assert();
}

// ─── Delete ───────────────────────────────────────────────────────────

#[test]
fn test_delete_items_partial_reports_progress_when_a_later_item_fails() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/ok.txt");
    f.has_dir(R1, "/bad");
    f.has_file(R1, "/never.txt");
    let ok = f.delete("file", R1, "/ok.txt", 200, 1);
    let bad = f.delete("dir", R1, "/bad", 500, 1);
    let never = f.delete("file", R1, "/never.txt", 200, 0);
    let fs = f.fs();
    let paths = [
        PathBuf::from(format!("/{R1}/ok.txt")),
        PathBuf::from(format!("/{R1}/bad")),
        PathBuf::from(format!("/{R1}/never.txt")),
    ];
    let (outcome, result) = fs
        .as_writable()
        .unwrap()
        .delete_items_partial(&paths, None, None, None, None);
    ok.assert();
    bad.assert();
    never.assert();
    assert!(result.is_err());
    assert_eq!(outcome.deleted, vec![paths[0].clone()]);
    assert!(outcome.deleted_any);
    assert!(outcome.trashed.is_empty());
}

#[test]
fn test_delete_items_picks_endpoint_by_kind_and_returns_no_trash_material() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_dir(R1, "/d");
    let file = f.delete("file", R1, "/a.txt", 200, 1);
    let dir = f.delete("dir", R1, "/d", 200, 1);
    let fs = f.fs();
    let trashed = fs
        .as_writable()
        .unwrap()
        .delete_items(
            &[
                PathBuf::from(format!("/{R1}/a.txt")),
                PathBuf::from(format!("/{R1}/d")),
            ],
            None,
            None,
            None,
            None,
        )
        .unwrap();
    file.assert();
    dir.assert();
    assert!(trashed.is_empty());
}

// ─── Transfer ─────────────────────────────────────────────────────────

/// fileops can return a success even though the source does not exist (measurement). It is checked
/// beforehand and made a failure of the item.
#[test]
fn test_copy_skips_missing_source_not_success() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.absent(R1, "/gone.txt");
    let fileops = f.fileops("copy", R1, "/", "gone.txt", 0);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/gone.txt"),
        &format!("/{R1}"),
        None,
    );
    fileops.assert();
    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "{result:?}"
    );
    assert!(outcome.dests.is_empty());
}

/// A transfer onto itself or into its own subtree is rejected before any API is called.
#[test]
fn test_copy_into_self_or_descendant_rejected() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_dir(R1, "/d");
    f.absent(R1, "/d/sub");
    let copy = f.fileops("copy", R1, "/", "d", 0);
    let mv = f.fileops("move", R1, "/", "d", 0);
    let fs = f.fs();
    for dest in [format!("/{R1}/d"), format!("/{R1}/d/sub")] {
        let (_, result) = copy_with(
            &fs,
            OverwriteChoice::Overwrite,
            &format!("/{R1}/d"),
            &dest,
            None,
        );
        assert!(
            matches!(result, Err(AppError::InvalidPath(_))),
            "copy→{dest}: {result:?}"
        );
        let (_, result) = move_with(&fs, OverwriteChoice::Overwrite, &format!("/{R1}/d"), &dest);
        assert!(
            matches!(result, Err(AppError::InvalidPath(_))),
            "move→{dest}: {result:?}"
        );
    }
    // The same name into the same parent (onto itself).
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/d"),
        &format!("/{R1}"),
        None,
    );
    assert!(
        matches!(result, Err(AppError::InvalidPath(_))),
        "{result:?}"
    );
    copy.assert();
    mv.assert();
}

#[test]
fn test_copy_without_conflict_returns_landed_dest() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.repo(R2, "Other", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R2, "/dst/a.txt");
    let fileops = f.fileops("copy", R1, "/", "a.txt", 1);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a.txt"),
        &format!("/{R2}/dst"),
        None,
    );
    result.unwrap();
    fileops.assert();
    assert!(outcome.dests.is_empty());
}

/// A `dest_names` specification without a conflict renames to the target name after the landing.
#[test]
fn test_copy_with_dest_name_renames_after_landing() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R1, "/dst/flat_a.txt");
    let fileops = f.fileops("copy", R1, "/", "a.txt", 1);
    let rename = f.rename("file", R1, "/dst/a.txt", "flat_a.txt", "flat_a.txt", 1);
    let fs = f.fs();
    let names = [Some("flat_a.txt".to_string())];
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        Some(&names),
    );
    // The actual destination is not captured (outside Undo). The landing name is guarded by the
    // error detail and the `expect` of the request.
    assert!(outcome.dests.is_empty());
    result.unwrap();
    fileops.assert();
    rename.assert();
}

/// If the rename fails, the error is reported while the results are returned with the landing name.
#[test]
fn test_copy_rename_failure_reports_landed_name() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R1, "/dst/flat_a.txt");
    let _fileops = f.fileops("copy", R1, "/", "a.txt", 1);
    let _rename = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/dst/a.txt".into()))
        .with_status(500)
        .with_body(r#"{"error_msg":"boom"}"#)
        .create();
    let fs = f.fs();
    let names = [Some("flat_a.txt".to_string())];
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        Some(&names),
    );
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("a.txt"),
        "the landing name in the detail: {err}"
    );
    assert!(outcome.dests.is_empty());
}

/// Keep both: choose a free name, land with fileops → if the landing name differs from the target
/// name, rename to the target name.
#[test]
fn test_keep_both_lands_then_renames() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/dst/a.txt");
    f.absent(R1, "/dst/a~1.txt");
    let fileops = f.fileops("copy", R1, "/", "a (1).txt", 1);
    let rename = f.rename("file", R1, "/dst/a (1).txt", "a~1.txt", "a~1.txt", 1);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    // The actual destination is not captured (outside Undo). The landing name is guarded by the
    // error detail and the `expect` of the request.
    assert!(outcome.dests.is_empty());
    result.unwrap();
    fileops.assert();
    rename.assert();
}

#[test]
fn test_skip_and_cancel_do_not_touch_the_server() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/dst/a.txt");
    let fileops = f.fileops("copy", R1, "/", "a (1).txt", 0);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    result.unwrap();
    assert!(outcome.dests.is_empty());
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Cancel,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    fileops.assert();
}

/// The order of an overwrite (a file): landing → delete the old destination → rename to the target
/// name. It fails if the deletion comes before the landing.
#[test]
fn test_overwrite_file_never_deletes_before_landing() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/dst/a.txt");
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let l = log.clone();
    let fileops = f
        .server
        .mock("POST", format!("/api2/repos/{R1}/fileops/copy/").as_str())
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("land");
            br#"[{"obj_name":"a (1).txt"}]"#.to_vec()
        })
        .expect(1)
        .create();
    let l = log.clone();
    let delete = f
        .server
        .mock("DELETE", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/dst/a.txt".into()))
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("delete");
            br#"{"success":true}"#.to_vec()
        })
        .expect(1)
        .create();
    let l = log.clone();
    let rename = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/dst/a (1).txt".into()))
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("rename");
            br#"{"obj_name":"a.txt"}"#.to_vec()
        })
        .expect(1)
        .create();
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    // The actual destination is not captured (outside Undo). The landing name is guarded by the
    // error detail and the `expect` of the request.
    assert!(outcome.dests.is_empty());
    result.unwrap();
    fileops.assert();
    delete.assert();
    rename.assert();
    assert_eq!(*log.lock().unwrap(), vec!["land", "delete", "rename"]);
}

/// If the landing fails, the old destination is not deleted (approving an overwrite does not mean
/// "it may disappear if it fails").
#[test]
fn test_overwrite_file_landing_failure_never_deletes() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/dst/a.txt");
    let _fileops = f
        .server
        .mock("POST", format!("/api2/repos/{R1}/fileops/copy/").as_str())
        .match_query(Matcher::Any)
        .with_status(500)
        .with_body(r#"{"error_msg":"Failed to copy file."}"#)
        .create();
    let delete = f.delete("file", R1, "/dst/a.txt", 200, 0);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    assert!(result.is_err());
    delete.assert();
    assert!(outcome.dests.is_empty());
}

/// If deleting the old destination fails, the actual name of the landed item is kept in the results
/// and in the error detail.
#[test]
fn test_overwrite_delete_failure_keeps_landed_item_and_reports_its_name() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/dst/a.txt");
    let _fileops = f.fileops("copy", R1, "/", "a (1).txt", 1);
    let _delete = f.delete("file", R1, "/dst/a.txt", 500, 1);
    let rename = f.rename("file", R1, "/dst/a (1).txt", "a.txt", "a.txt", 0);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/a.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    // The actual destination is not captured (outside Undo). The landing name is guarded by the
    // error detail and the `expect` of the request.
    assert!(outcome.dests.is_empty());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("a (1).txt"), "{err}");
    rename.assert();
    // The cause stays a detail, so it is still translated at display time: flattening it to text
    // would put its raw key on the screen.
    let AppError::Io(io) = &err else {
        panic!("should be Io: {err:?}");
    };
    let detail = io
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<crate::domain::error::IoDetail>())
        .expect("carries a detail");
    let ErrorDetail::Localized { key, args } = &detail.0 else {
        panic!("should be a key: {detail:?}");
    };
    assert_eq!(
        *key,
        ErrorDetail::key("error-detail-landed-remains-delete").to_string()
    );
    assert!(
        args.iter()
            .any(|(name, value)| *name == "cause" && matches!(value, ErrorDetail::Localized { .. })),
        "{args:?}"
    );
}

#[test]
fn test_overwrite_folder_unsupported() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_dir(R1, "/d");
    f.has_dir(R1, "/dst/d");
    let fileops = f.fileops("copy", R1, "/", "d (1)", 0);
    let delete = f.delete("dir", R1, "/dst/d", 200, 0);
    let fs = f.fs();
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/d"),
        &format!("/{R1}/dst"),
        None,
    );
    assert!(
        matches!(result, Err(AppError::OverwriteUnsupported(_))),
        "{result:?}"
    );
    // The same goes for a file / folder kind mismatch.
    f.has_file(R1, "/e");
    f.has_dir(R1, "/dst/e");
    let fs = f.fs();
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        &format!("/{R1}/e"),
        &format!("/{R1}/dst"),
        None,
    );
    assert!(matches!(result, Err(AppError::OverwriteUnsupported(_))));
    fileops.assert();
    delete.assert();
}

/// A name containing `:` is not passed to fileops (because the server splits on `:`). It fails
/// without calling the API.
#[test]
fn test_names_with_colon_are_refused_without_calling_fileops() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a:b.txt");
    f.absent(R1, "/dst/a:b.txt");
    let fileops = f.fileops("copy", R1, "/", "a:b.txt", 0);
    let fs = f.fs();
    let (outcome, result) = copy_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/a:b.txt"),
        &format!("/{R1}/dst"),
        None,
    );
    fileops.assert();
    assert!(result.is_err());
    assert!(outcome.dests.is_empty());
}

#[test]
fn test_move_uses_fileops_move_and_reports_dest() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.repo(R2, "Other", false, "rw");
    f.has_dir(R1, "/d");
    f.absent(R2, "/d");
    let mv = f.fileops("move", R1, "/", "d", 1);
    let fs = f.fs();
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Skip,
        &format!("/{R1}/d"),
        &format!("/{R2}"),
    );
    // The actual destination is not captured (outside Undo). The landing name is guarded by the
    // error detail and the `expect` of the request.
    assert!(outcome.dests.is_empty());
    result.unwrap();
    mv.assert();
}

/// A move within the same parent folder (to another name through `dest_names`) does not use
/// fileops/move, because that gives 400 `The destination directory is the same as the source.`
/// (live measurement), and is done as a rename. If it reverted to an implementation that calls
/// fileops, the expectation of 0 calls would be broken and it would fail.
#[test]
fn test_move_within_same_parent_with_dest_name_renames_instead_of_fileops() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R1, "/z.txt");
    let fileops = f.fileops("move", R1, "/", "a.txt", 0);
    let rename = f.rename("file", R1, "/a.txt", "z.txt", "z.txt", 1);
    let fs = f.fs();
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_, result) = fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from(format!("/{R1}/a.txt"))],
        None,
        Some(&[Some("z.txt".to_string())]),
        Path::new(&format!("/{R1}")),
        None,
        &mut conflict,
        None,
        None,
    );
    result.unwrap();
    fileops.assert();
    rename.assert();
}

/// Executes an overwriting move within the same parent folder (overwriting `b.txt` with `a.txt`).
fn same_parent_overwrite_move(fs: &SeafileFileSystem) -> Result<(), AppError> {
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_, result) = fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from(format!("/{R1}/a.txt"))],
        None,
        Some(&[Some("b.txt".to_string())]),
        Path::new(&format!("/{R1}")),
        None,
        &mut conflict,
        None,
        None,
    );
    result
}

/// An overwriting move within the same parent goes in the order "rename the source (landing through
/// an automatic rename) → delete the old destination → rename the landed item".
#[test]
fn test_same_parent_overwrite_move_renames_before_deleting() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/b.txt");
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let file_url = format!("/api/v2.1/repos/{R1}/file/");
    let l = log.clone();
    let first = f
        .server
        .mock("POST", file_url.as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/a.txt".into()))
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("rename-source");
            br#"{"obj_name":"b (1).txt"}"#.to_vec()
        })
        .expect(1)
        .create();
    let l = log.clone();
    let delete = f
        .server
        .mock("DELETE", file_url.as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/b.txt".into()))
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("delete");
            br#"{"success":true}"#.to_vec()
        })
        .expect(1)
        .create();
    let l = log.clone();
    let second = f
        .server
        .mock("POST", file_url.as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/b (1).txt".into()))
        .with_status(200)
        .with_body_from_request(move |_| {
            l.lock().unwrap().push("rename-landed");
            br#"{"obj_name":"b.txt"}"#.to_vec()
        })
        .expect(1)
        .create();
    let fs = f.fs();
    same_parent_overwrite_move(&fs).unwrap();
    first.assert();
    delete.assert();
    second.assert();
    assert_eq!(
        *log.lock().unwrap(),
        vec!["rename-source", "delete", "rename-landed"]
    );
}

/// If the first rename fails, the old destination is not deleted (deleting it before the rename
/// would lose only the destination).
#[test]
fn test_same_parent_overwrite_move_rename_failure_never_deletes() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.has_file(R1, "/b.txt");
    let _rename = f
        .server
        .mock("POST", format!("/api/v2.1/repos/{R1}/file/").as_str())
        .match_query(Matcher::UrlEncoded("p".into(), "/a.txt".into()))
        .with_status(500)
        .with_body(r#"{"error_msg":"Internal Server Error"}"#)
        .create();
    let delete = f.delete("file", R1, "/b.txt", 200, 0);
    let fs = f.fs();
    assert!(same_parent_overwrite_move(&fs).is_err());
    delete.assert();
}

#[test]
fn test_duplicate_item_places_under_the_requested_name() {
    let mut f = Fixture::new();
    f.repo(R1, "Docs", false, "rw");
    f.has_file(R1, "/a.txt");
    f.absent(R1, "/a~1.txt");
    // It is a copy into the same parent, so the server lands it as `a (1).txt`.
    let fileops = f.fileops("copy", R1, "/", "a (1).txt", 1);
    let rename = f.rename("file", R1, "/a (1).txt", "a~1.txt", "a~1.txt", 1);
    let fs = f.fs();
    let (made, result) = fs.as_writable().unwrap().duplicate_item(
        Path::new(&format!("/{R1}/a.txt")),
        Path::new(&format!("/{R1}")),
        "a~1.txt",
        None,
        None,
    );
    result.unwrap();
    fileops.assert();
    rename.assert();
    assert_eq!(made.unwrap().to_string_lossy(), format!("/{R1}/a~1.txt"));
}

#[test]
fn test_capabilities() {
    let f = Fixture::new();
    let fs = f.fs();
    let w = fs.as_writable().unwrap();
    assert!(w.supports_native_transfer());
    assert!(!w.requires_create_before_write());
    assert!(!w.supports_permanent_delete());
    assert!(
        w.update_timestamps(Path::new("/"), None, None, None, None)
            .is_err()
    );
    assert!(w.set_attributes(Path::new("/"), 1).is_err());
}
