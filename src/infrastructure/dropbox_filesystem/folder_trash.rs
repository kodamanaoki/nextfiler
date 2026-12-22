//! Restores a deleted Dropbox folder with `Z` (#2751).
//!
//! `files/restore` needs a rev, and a folder has no rev. Moreover `list_folder` on a deleted
//! folder gives 409 `path/not_found`, so the contents cannot be enumerated afterwards. So **before
//! the deletion** the files under it (relative path, id, rev) and the empty folders are noted down,
//! and that note (the [`FolderManifest`]) is folded into the restore key (`TrashedItem::trash`).
//! On restoring, the files are `files/restore`d one at a time, and the empty folders are
//! recreated with `create_folder_v2`.
//!
//! Points decided by measurement (2026-10-24):
//!
//! - A child's `files/restore` recreates the vanished parent folder. **The id of the recreated
//!   folder is new** (the original id does not come back), so "has it already been restored" is
//!   judged by the id of the file, not the id of the folder.
//! - The noted rev can be passed as is to `files/restore` (no need to go through
//!   `list_revisions`). The restored file keeps its original id.
//! - `files/restore` **silently overwrites** a file with a different id at the same path, and for a
//!   same-named folder the user recreated it restores **into it** with a 200. So the contents of a
//!   live folder at the original location are looked at first.
//! - `files/restore` takes about 3.5 seconds per item, and sometimes returns 409 `in_progress`
//!   (accepted but not finished). The `in_progress` restore completes later, and calling the same
//!   restore again in the meantime makes a duplicate such as `f (1).txt`. So `in_progress` is not
//!   treated as a failure, and the code waits until it comes back.
//! - At 3.5 seconds per item, a folder whose number of round trips (files plus empty folders)
//!   exceeds [`MAX_RESTORE_UNITS`] is not noted down (its deletion becomes a record that cannot be
//!   undone, as before).

use super::models::url_to_api_path;
use super::provider::{
    check_dropbox_response, is_path_conflict_summary, is_path_not_found_summary, post_json,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The prefix of a folder key. It tells a folder key from a file key (`id:...`).
pub(super) const FOLDER_KEY_PREFIX: &str = "dbxtree:";

/// The upper limit of round trips to note down (files plus empty folders). At about 3.5 seconds
/// per `files/restore`, the worst case is about 6 minutes.
pub(super) const MAX_RESTORE_UNITS: usize = 100;

/// The upper limit and the interval for waiting until an `in_progress` restore comes back (in
/// tests, shortened to a length where the cut-off can be waited for).
const IN_PROGRESS_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(60)
};
const IN_PROGRESS_POLL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(2)
};

/// The note of a deleted folder. Every path is relative to the deleted folder (`sub/f.txt`), and
/// the letter case is built from the `name` of each item (`path_display` does not guarantee the
/// case of anything but the last segment).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FolderManifest {
    /// The id of the deleted folder itself (`id:...`). It is not used for the restore (the id of
    /// the recreated folder is new), but is carried to **make the key unique per deletion
    /// target** — with a key of the contents alone, empty folders would share the same key, and
    /// the restore results matched by key (`TrashRestoreOutcome`) would mistake the success of one
    /// for the success of the other (even the one not restored would move to the Redo side, and
    /// `Y` would delete the user's item. PR#2786 P1).
    #[serde(rename = "o")]
    pub origin: String,
    /// The files under it.
    #[serde(rename = "f")]
    pub files: Vec<ManifestFile>,
    /// The folders with nothing under them (leaves). Intermediate folders are not noted down,
    /// because the restore of a file or `create_folder_v2` (which creates the parents together)
    /// recreates them.
    #[serde(rename = "d")]
    pub empty_dirs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ManifestFile {
    #[serde(rename = "p")]
    pub rel: String,
    #[serde(rename = "i")]
    pub id: String,
    #[serde(rename = "r")]
    pub rev: String,
}

impl FolderManifest {
    /// Builds the note from the items of `list_folder {recursive}` (including the folder to be
    /// deleted itself).
    ///
    /// `None` when the number of round trips exceeds [`MAX_RESTORE_UNITS`] or the shape of an item
    /// cannot be read.
    ///
    /// The origin is the folder whose `path_lower` matches `api_path` (the API path of the
    /// enumerated origin) ignoring case. `None` if it is not found — estimating it as "the
    /// shallowest folder" would, for a response that does not contain the origin, mistake a folder
    /// under it for the origin and produce a note that silently restores to a different place (PR
    /// self-review).
    pub(super) fn from_entries(api_path: &str, entries: &[serde_json::Value]) -> Option<Self> {
        // The origin itself is listed as one item, so more than the round-trip limit plus 1 is
        // over the limit without even building.
        if entries.len() > MAX_RESTORE_UNITS + 1 {
            return None;
        }
        let want = api_path.to_lowercase();
        let top_entry = entries
            .iter()
            .filter(|e| e[".tag"] == "folder")
            .find(|e| e["path_lower"].as_str() == Some(want.as_str()))?;
        let top = want.clone();
        let origin = top_entry["id"].as_str()?.to_string();
        let prefix = format!("{top}/");
        // Relative lowercase path → name. To look up the case-preserving relative path again
        // segment by segment.
        let mut names: HashMap<String, String> = HashMap::new();
        let mut folders: Vec<String> = Vec::new();
        let mut files: Vec<(String, String, String)> = Vec::new();
        for e in entries {
            let lower = e["path_lower"].as_str()?;
            if lower == top {
                continue;
            }
            let rel = lower.strip_prefix(&prefix)?.to_string();
            names.insert(rel.clone(), e["name"].as_str()?.to_string());
            match e[".tag"].as_str()? {
                "folder" => folders.push(rel),
                "file" => files.push((
                    rel,
                    e["id"].as_str()?.to_string(),
                    e["rev"].as_str()?.to_string(),
                )),
                // Deleted entries (they should not come, since `include_deleted` is not set) are
                // not noted down.
                _ => {}
            }
        }
        let display = |rel: &str| -> Option<String> {
            let mut out = String::new();
            let mut acc = String::new();
            for seg in rel.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                    out.push('/');
                }
                acc.push_str(seg);
                out.push_str(names.get(&acc)?);
            }
            Some(out)
        };
        // A leaf = a folder with nothing under it.
        let has_child = |rel: &str| {
            let p = format!("{rel}/");
            names.keys().any(|k| k.starts_with(&p))
        };
        let mut empty_dirs: Vec<String> = folders
            .iter()
            .filter(|rel| !has_child(rel))
            .map(|rel| display(rel))
            .collect::<Option<_>>()?;
        empty_dirs.sort();
        let mut files: Vec<ManifestFile> = files
            .into_iter()
            .map(|(rel, id, rev)| {
                Some(ManifestFile {
                    rel: display(&rel)?,
                    id,
                    rev,
                })
            })
            .collect::<Option<_>>()?;
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        (files.len() + empty_dirs.len() <= MAX_RESTORE_UNITS).then_some(Self {
            origin,
            files,
            empty_dirs,
        })
    }

    pub(super) fn encode(&self) -> PathBuf {
        let json = serde_json::to_string(self).unwrap_or_default();
        PathBuf::from(format!("{FOLDER_KEY_PREFIX}{json}"))
    }

    /// Returns the note if it is a folder key. `Ok(None)` if the prefix differs (a file key).
    pub(super) fn decode(key: &Path) -> Result<Option<Self>, AppError> {
        let key = key.to_string_lossy();
        let Some(json) = key.strip_prefix(FOLDER_KEY_PREFIX) else {
            return Ok(None);
        };
        serde_json::from_str(json).map(Some).map_err(|e| {
            AppError::DropboxError(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("restore: invalid folder key — {e}"),
            ))
        })
    }
}

/// The result of `list_folder {recursive}` on the origin.
pub(super) enum Tree {
    /// The origin is a folder. The items (including the origin itself). `truncated` marks that it
    /// was cut off after exceeding `limit`.
    Folder {
        entries: Vec<serde_json::Value>,
        truncated: bool,
    },
    /// The origin is a file (409 `path/not_folder`).
    NotFolder,
    /// The origin does not exist (409 `path/not_found`).
    NotFound,
}

/// Enumerates `api_path` recursively. It cuts off where the items exceed `limit` (in units of
/// pages. What is counted is the number of items including folders, so the cut-off can be reached
/// before the number of round trips — a mismatch on the safe side).
pub(super) async fn list_tree(
    http: &CloudHttp<'_>,
    api_path: &str,
    limit: usize,
) -> Result<Tree, AppError> {
    // Match the number of items per page to the limit too (do not receive 2000 items for a note
    // whose limit is 101 items).
    let page = limit.saturating_add(1).clamp(1, 2000);
    let resp = post_json(
        http,
        "files/list_folder",
        serde_json::json!({ "path": api_path, "recursive": true, "limit": page }),
    )
    .await?;
    if resp.status().as_u16() == 409 {
        let body = resp.text().await.unwrap_or_default();
        if is_path_not_found_summary(&body) {
            return Ok(Tree::NotFound);
        }
        if summary_starts(&body, "path/not_folder") {
            return Ok(Tree::NotFolder);
        }
        return Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("list_folder: HTTP 409 — {body}"),
        )));
    }
    let mut v: serde_json::Value =
        json_of(check_dropbox_response(resp, "list_folder").await?).await?;
    let mut entries = Vec::new();
    loop {
        entries.extend(v["entries"].as_array().cloned().unwrap_or_default());
        if v["has_more"].as_bool() != Some(true) {
            return Ok(Tree::Folder {
                entries,
                truncated: false,
            });
        }
        if entries.len() > limit {
            return Ok(Tree::Folder {
                entries,
                truncated: true,
            });
        }
        let cursor = v["cursor"].as_str().unwrap_or_default().to_string();
        let resp = post_json(
            http,
            "files/list_folder/continue",
            serde_json::json!({ "cursor": cursor }),
        )
        .await?;
        v = json_of(check_dropbox_response(resp, "list_folder/continue").await?).await?;
    }
}

/// Takes the note before the deletion. `None` if it cannot be taken (too large, or the enumeration
/// failed) — the deletion itself is not stopped (it just becomes a record that cannot be undone,
/// as before). Also `None` when the origin is not a folder.
pub(super) async fn capture(http: &CloudHttp<'_>, api_path: &str) -> Option<FolderManifest> {
    // The origin itself is also listed as an item, so read up to the limit plus 1 without cutting
    // off.
    match list_tree(http, api_path, MAX_RESTORE_UNITS + 1).await {
        Ok(Tree::Folder {
            entries,
            truncated: false,
        }) => FolderManifest::from_entries(api_path, &entries),
        Ok(_) => None,
        Err(e) => {
            log::warn!(
                "Dropbox: enumeration before deletion failed, so the deletion is made non-undoable: {e}"
            );
            None
        }
    }
}

/// Restores the folder from the note. `src` is the original URL of the deleted folder.
///
/// 1. If a live folder exists at the original location, look at its contents. Every live file
///    must be **at the relative path of the note with the same id as the note** — if even one
///    has an id that is not in the note (the user's own), or has an id from the note but sits
///    elsewhere (the user renamed or moved it), it is `AlreadyExists`. `files/restore` silently
///    overwrites a different id at the same path, so reading "already restored" from the id
///    alone would, with `a.txt`(id:A) renamed to `b.txt`, restore id:B to `b.txt` and crush the
///    user's file (PR#2786 P2). If all of them sit at their original positions (= the
///    continuation of a partial restore, or restored from outside) or there are no files, only
///    the missing ones are restored (it merges into a same-named folder the user recreated that
///    has no files, because nothing is overwritten). If a file squats there, `AlreadyExists`.
/// 2. `files/restore` the files that are not yet live, with the noted rev.
/// 3. If every file can no longer be restored (`not_found` / `invalid_revision`), `PathNotFound`
///    (gone). This is decided before creating the folder (do not create only an empty container
///    when nothing can be restored). When **only some cannot be restored**, the rest are restored
///    and it counts as a success, and the lost count is left in a warning log — those are no
///    longer in the Dropbox trash either, and even if the record were kept `Z` could never
///    restore it again (keeping it would squat at the top of Undo).
/// 4. Create the empty folders with `create_folder_v2` (fine if they already exist).
///
/// **The remaining race**: if the next `Z` is done after the wait for `in_progress` was cut off
/// and before that restore finishes, it does not yet appear in the enumeration of 1, so
/// `files/restore` is called again on the same file and a duplicate (`f (1).txt`) can be made.
/// There is no API to query an accepted restore, so it is only diluted by the upper limit of the
/// wait.
pub(super) async fn untrash_folder(
    http: &CloudHttp<'_>,
    src: &Path,
    manifest: &FolderManifest,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let api_path = url_to_api_path(&src.to_string_lossy())?;
    let name = api_path.rsplit('/').next().unwrap_or(&api_path).to_string();
    // The note's lowercase relative path → id. Dropbox paths are case-insensitive, so match against
    // `path_lower`.
    let ours: HashMap<String, &str> = manifest
        .files
        .iter()
        .map(|f| (f.rel.to_lowercase(), f.id.as_str()))
        .collect();
    let prefix = format!("{}/", api_path.to_lowercase());

    // 1. The original location.
    let live: HashSet<String> = match list_tree(http, &api_path, usize::MAX).await? {
        Tree::NotFound => HashSet::new(),
        Tree::NotFolder => return Err(AppError::AlreadyExists(name)),
        Tree::Folder { entries, .. } => {
            let mut live = HashSet::new();
            for e in entries.iter().filter(|e| e[".tag"] == "file") {
                let id = e["id"].as_str().unwrap_or_default();
                let at_its_place = e["path_lower"]
                    .as_str()
                    .and_then(|p| p.strip_prefix(&prefix))
                    .and_then(|rel| ours.get(rel))
                    .is_some_and(|want| *want == id);
                if !at_its_place {
                    return Err(AppError::AlreadyExists(name));
                }
                live.insert(id.to_string());
            }
            live
        }
    };

    // 2. The files.
    let mut gone = 0usize;
    for f in manifest.files.iter().filter(|f| !live.contains(&f.id)) {
        check_cancel(cancel)?;
        let path = format!("{api_path}/{}", f.rel);
        match restore_file(http, &path, f, cancel).await? {
            FileRestore::Restored => {}
            FileRestore::Gone => gone += 1,
        }
    }

    // 3. None can be restored any more.
    if !manifest.files.is_empty() && live.is_empty() && gone == manifest.files.len() {
        return Err(AppError::PathNotFound(src.to_string_lossy().into_owned()));
    }
    if gone > 0 {
        log::warn!(
            "Dropbox: {gone}/{} items of {api_path} can no longer be restored; restoring the rest",
            manifest.files.len()
        );
    }

    // 4. The empty folders. If the note is empty, the origin itself was an empty folder.
    let dirs: Vec<String> = if manifest.files.is_empty() && manifest.empty_dirs.is_empty() {
        vec![api_path.clone()]
    } else {
        manifest
            .empty_dirs
            .iter()
            .map(|rel| format!("{api_path}/{rel}"))
            .collect()
    };
    for dir in dirs {
        check_cancel(cancel)?;
        create_folder_if_missing(http, &dir).await?;
    }
    Ok(())
}

enum FileRestore {
    Restored,
    Gone,
}

async fn restore_file(
    http: &CloudHttp<'_>,
    path: &str,
    f: &ManifestFile,
    cancel: Option<&AtomicBool>,
) -> Result<FileRestore, AppError> {
    let resp = post_json(
        http,
        "files/restore",
        serde_json::json!({ "path": path, "rev": f.rev }),
    )
    .await?;
    if resp.status().as_u16() != 409 {
        check_dropbox_response(resp, "restore").await?;
        return Ok(FileRestore::Restored);
    }
    let body = resp.text().await.unwrap_or_default();
    if summary_starts(&body, "path/not_found") || summary_starts(&body, "invalid_revision") {
        return Ok(FileRestore::Gone);
    }
    if !summary_starts(&body, "in_progress") {
        return Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("restore: HTTP 409 — {body}"),
        )));
    }
    // Accepted but not finished. Calling again would make a duplicate, so wait until it is live
    // with the same id.
    let start = std::time::Instant::now();
    loop {
        if is_live_with_id(http, path, &f.id).await? {
            return Ok(FileRestore::Restored);
        }
        if start.elapsed() >= IN_PROGRESS_WAIT {
            return Err(AppError::DropboxError(ErrorDetail::key_with(
                "error-detail-restore-in-progress",
                vec![("path", path.to_string())],
            )));
        }
        check_cancel(cancel)?;
        tokio::time::sleep(IN_PROGRESS_POLL).await;
    }
}

async fn is_live_with_id(http: &CloudHttp<'_>, path: &str, id: &str) -> Result<bool, AppError> {
    let resp = post_json(
        http,
        "files/get_metadata",
        serde_json::json!({ "path": path }),
    )
    .await?;
    if resp.status().as_u16() == 409 {
        let body = resp.text().await.unwrap_or_default();
        return if is_path_not_found_summary(&body) {
            Ok(false)
        } else {
            Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("get_metadata: HTTP 409 — {body}"),
            )))
        };
    }
    let v = json_of(check_dropbox_response(resp, "get_metadata").await?).await?;
    Ok(v["id"].as_str() == Some(id))
}

/// `create_folder_v2` (creates the parents together; measurement). Fine if a same-named folder
/// already exists; `AlreadyExists` if a file squats there.
async fn create_folder_if_missing(http: &CloudHttp<'_>, api_path: &str) -> Result<(), AppError> {
    let resp = post_json(
        http,
        "files/create_folder_v2",
        serde_json::json!({ "path": api_path, "autorename": false }),
    )
    .await?;
    if resp.status().as_u16() == 409 {
        let body = resp.text().await.unwrap_or_default();
        if summary_starts(&body, "path/conflict/folder") {
            return Ok(());
        }
        if is_path_conflict_summary(&body) {
            let name = api_path.rsplit('/').next().unwrap_or(api_path).to_string();
            return Err(AppError::AlreadyExists(name));
        }
        return Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("create_folder_v2: HTTP 409 — {body}"),
        )));
    }
    check_dropbox_response(resp, "create_folder_v2").await?;
    Ok(())
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), AppError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        Err(AppError::OperationCancelled)
    } else {
        Ok(())
    }
}

fn summary_starts(body: &str, prefix: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error_summary"].as_str().map(|s| s.starts_with(prefix)))
        .unwrap_or(false)
}

async fn json_of(resp: reqwest::Response) -> Result<serde_json::Value, AppError> {
    resp.json()
        .await
        .map_err(|e| AppError::DropboxError(error_text(&e).into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(tag: &str, lower: &str, name: &str) -> serde_json::Value {
        json!({".tag": tag, "path_lower": lower, "name": name, "id": format!("id:{name}"), "rev": format!("r{name}")})
    }

    /// Excluding the origin itself, notes down only the files and the "folders with nothing under
    /// them", with the case of the names.
    /// Fails when: it also notes intermediate folders / it notes the lowercase of `path_lower` as
    /// is.
    #[test]
    fn manifest_keeps_files_and_empty_leaves_with_display_case() {
        let entries = vec![
            entry("folder", "/w/a", "A"),
            entry("folder", "/w/a/sub", "Sub"),
            entry("folder", "/w/a/sub/deep", "Deep"),
            entry("folder", "/w/a/empty", "Empty"),
            entry("file", "/w/a/sub/deep/f.txt", "F.txt"),
            entry("file", "/w/a/g.txt", "g.txt"),
        ];
        let m = FolderManifest::from_entries("/w/A", &entries).expect("manifest");
        assert_eq!(
            m.files,
            vec![
                ManifestFile {
                    rel: "Sub/Deep/F.txt".into(),
                    id: "id:F.txt".into(),
                    rev: "rF.txt".into()
                },
                ManifestFile {
                    rel: "g.txt".into(),
                    id: "id:g.txt".into(),
                    rev: "rg.txt".into()
                },
            ]
        );
        assert_eq!(m.empty_dirs, vec!["Empty".to_string()]);
        assert_eq!(m.origin, "id:A");
    }

    /// Folders with the same (empty) contents still get different keys. Fails when: the key is
    /// built from the contents alone (the restore results matched by key would mistake the success
    /// of one for the other. PR#2786 P1).
    #[test]
    fn empty_folders_get_distinct_keys() {
        let a = FolderManifest::from_entries("/w/a", &[entry("folder", "/w/a", "a")]).unwrap();
        let b = FolderManifest::from_entries("/w/b", &[entry("folder", "/w/b", "b")]).unwrap();
        assert_ne!(a.encode(), b.encode());
    }

    /// No note is taken when the number of round trips exceeds the limit. Fails when: the limit is
    /// not checked.
    #[test]
    fn manifest_over_limit_is_none() {
        let mut entries = vec![entry("folder", "/a", "a")];
        for i in 0..=MAX_RESTORE_UNITS {
            entries.push(entry("file", &format!("/a/f{i}"), &format!("f{i}")));
        }
        assert!(FolderManifest::from_entries("/a", &entries).is_none());
        entries.pop();
        assert!(FolderManifest::from_entries("/a", &entries).is_some());
    }

    /// No note is taken if the origin itself is not in the response (a folder under it is not
    /// mistaken for the origin).
    /// Fails when: the shallowest folder is estimated as the origin and `b/f.txt` is noted as
    /// `f.txt`.
    #[test]
    fn manifest_without_top_entry_is_none() {
        let entries = vec![
            entry("folder", "/w/a/b", "b"),
            entry("file", "/w/a/b/f.txt", "f.txt"),
        ];
        assert!(FolderManifest::from_entries("/w/a", &entries).is_none());
    }

    /// The key round-trips, and a file key (`id:`) is not mistaken for a folder key.
    #[test]
    fn manifest_key_round_trips_and_file_key_is_not_a_folder() {
        let m = FolderManifest {
            origin: "id:X".into(),
            files: vec![ManifestFile {
                rel: "日本語/a.txt".into(),
                id: "id:x".into(),
                rev: "1".into(),
            }],
            empty_dirs: vec!["e".into()],
        };
        assert_eq!(FolderManifest::decode(&m.encode()).unwrap(), Some(m));
        assert_eq!(FolderManifest::decode(Path::new("id:AXa")).unwrap(), None);
        assert!(FolderManifest::decode(Path::new("dbxtree:{broken")).is_err());
    }
}
