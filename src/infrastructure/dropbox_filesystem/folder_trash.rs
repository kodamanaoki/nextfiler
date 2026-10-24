//! Dropbox のフォルダー削除を `Z` で戻す（#2751）。
//!
//! `files/restore` は rev を要し、フォルダーには rev が無い。しかも削除済みフォルダーへの
//! `list_folder` は 409 `path/not_found` で、後から中身を列挙できない。そこで**削除の前に**
//! 配下のファイル（相対パス・id・rev）と空のフォルダーを控え、その控え（[`FolderManifest`]）を
//! 復元の鍵（`TrashedItem::trash`）へ畳む。戻すときはファイルを 1 件ずつ `files/restore` し、
//! 空のフォルダーを `create_folder_v2` で作り直す。
//!
//! 実測（2026-10-24）で決めた点:
//!
//! - 子の `files/restore` は消えた親フォルダーを作り直す。**作り直したフォルダーの id は新しい**
//!   （元の id は戻らない）ので、「既に戻っているか」はフォルダーの id でなくファイルの id で見る。
//! - 控えた rev はそのまま `files/restore` に渡せる（`list_revisions` を経なくてよい）。
//!   戻ったファイルは元の id のまま。
//! - `files/restore` は同じパスの別 id のファイルを**黙って上書き**し、利用者が作り直した同名の
//!   フォルダーへは**その中へ** 200 で戻る。だから元の場所に生きているフォルダーの中身を先に見る。
//! - `files/restore` は 1 件に約 3.5 秒かかり、時に 409 `in_progress`（受け付けたが未完了）を
//!   返す。`in_progress` の復元は後で完了し、その間に同じ復元を呼び直すと `f (1).txt` の
//!   ような複製ができる。だから `in_progress` は失敗とせず、戻るまで待つ。
//! - 1 件 3.5 秒なので、往復の数（ファイル＋空のフォルダー）が [`MAX_RESTORE_UNITS`] を超える
//!   フォルダーは控えない（その削除は今までどおり取り消せない記録になる）。

use super::models::url_to_api_path;
use super::provider::{
    check_dropbox_response, is_path_conflict_summary, is_path_not_found_summary, post_json,
};
use crate::domain::error::AppError;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// フォルダーの鍵の接頭辞。ファイルの鍵（`id:...`）と見分ける。
pub(super) const FOLDER_KEY_PREFIX: &str = "dbxtree:";

/// 控える往復の上限（ファイル＋空のフォルダー）。`files/restore` 1 件約 3.5 秒で最悪約 6 分。
pub(super) const MAX_RESTORE_UNITS: usize = 100;

/// `in_progress` の復元が戻るまで待つ上限と間隔（テストでは打ち切りを待てる長さに縮める）。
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

/// 削除したフォルダーの控え。パスはすべて削除したフォルダーからの相対（`sub/f.txt`）で、
/// 大文字小文字は各項目の `name` から組む（`path_display` は末尾以外の大小を保証しない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FolderManifest {
    /// 削除したフォルダー自身の id（`id:...`）。復元には使わない（作り直したフォルダーの id は
    /// 新しい）が、**鍵を削除対象ごとに一意にする**ために載せる——中身だけの鍵だと空のフォルダー
    /// 同士が同じ鍵になり、鍵で照合する復元実績（`TrashRestoreOutcome`）が片方の成功をもう片方の
    /// 成功と取り違える（戻していない方まで Redo 側へ移り、`Y` が利用者の項目を消す。PR#2786 P1）。
    #[serde(rename = "o")]
    pub origin: String,
    /// 配下のファイル。
    #[serde(rename = "f")]
    pub files: Vec<ManifestFile>,
    /// 配下に何も無いフォルダー（葉）。途中のフォルダーはファイルの復元か
    /// `create_folder_v2`（親もまとめて作る）が作り直すので控えない。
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
    /// `list_folder {recursive}` の項目（削除するフォルダー自身を含む）から控えを組む。
    ///
    /// 往復の数が [`MAX_RESTORE_UNITS`] を超える・項目の形が読めないときは `None`。
    ///
    /// 起点は `path_lower` が `api_path`（列挙した起点の API パス）と大小無視で一致するフォルダー。
    /// 見つからなければ `None`——「最も浅いフォルダー」で推定すると、起点の載らない応答で
    /// 配下のフォルダーを起点と取り違え、別の場所へ黙って戻す控えができる（PR セルフレビュー）。
    pub(super) fn from_entries(api_path: &str, entries: &[serde_json::Value]) -> Option<Self> {
        // 起点自身が 1 件載るので、往復の上限＋1 件を超えれば組むまでもなく超過。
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
        // 相対の小文字パス → 名前。大小を保った相対パスを区間ごとに引き直すため。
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
                // 削除済み（`include_deleted` を付けないので来ないはず）は控えない。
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
        // 葉＝自分の下に何も無いフォルダー。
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

    /// フォルダーの鍵なら控えを返す。接頭辞が違えば `Ok(None)`（ファイルの鍵）。
    pub(super) fn decode(key: &Path) -> Result<Option<Self>, AppError> {
        let key = key.to_string_lossy();
        let Some(json) = key.strip_prefix(FOLDER_KEY_PREFIX) else {
            return Ok(None);
        };
        serde_json::from_str(json)
            .map(Some)
            .map_err(|e| AppError::DropboxError(format!("restore: invalid folder key — {e}")))
    }
}

/// 起点の `list_folder {recursive}` の結果。
pub(super) enum Tree {
    /// 起点はフォルダー。項目（起点自身を含む）。`limit` を超えたら打ち切った印 `truncated`。
    Folder {
        entries: Vec<serde_json::Value>,
        truncated: bool,
    },
    /// 起点はファイル（409 `path/not_folder`）。
    NotFolder,
    /// 起点が無い（409 `path/not_found`）。
    NotFound,
}

/// `api_path` を再帰列挙する。項目が `limit` を超えたところで打ち切る（ページ単位。数えるのは
/// フォルダーも含む項目の数なので、往復の数より先に打ち切りに届くことがある——安全側の不一致）。
pub(super) async fn list_tree(
    http: &CloudHttp<'_>,
    api_path: &str,
    limit: usize,
) -> Result<Tree, AppError> {
    // 1 ページの件数も上限に合わせる（上限 101 件の控えのために 2000 件を受け取らない）。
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
        return Err(AppError::DropboxError(format!(
            "list_folder: HTTP 409 — {body}"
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

/// 削除の前に控えを取る。取れない（大きすぎる・列挙に失敗した）なら `None`——削除そのものは
/// 止めない（今までどおり取り消せない記録になるだけ）。起点がフォルダーでないときも `None`。
pub(super) async fn capture(http: &CloudHttp<'_>, api_path: &str) -> Option<FolderManifest> {
    // 起点自身も項目に載るので、上限＋1 件までは打ち切らずに読む。
    match list_tree(http, api_path, MAX_RESTORE_UNITS + 1).await {
        Ok(Tree::Folder {
            entries,
            truncated: false,
        }) => FolderManifest::from_entries(api_path, &entries),
        Ok(_) => None,
        Err(e) => {
            log::warn!("Dropbox: 削除前の列挙に失敗したので取り消せない削除にします: {e}");
            None
        }
    }
}

/// 控えからフォルダーを戻す。`src` は削除したフォルダーの元の URL。
///
/// 1. 元の場所に生きているフォルダーがあれば中身を見る。生きているファイルは**どれも控えの
///    相対パスに控えと同じ id で**居なければならない——控えに無い id（利用者の物）、控えの id でも
///    別の場所（利用者が改名・移動した）に居るものが 1 つでもあれば `AlreadyExists`。
///    `files/restore` は同じパスの別 id を黙って上書きするので、id だけで「戻し済み」と読むと、
///    `a.txt`(id:A) を `b.txt` へ改名された状態で id:B を `b.txt` へ戻して利用者のファイルを
///    潰す（PR#2786 P2）。すべて元の位置に居る（＝途中まで戻した続き・外で戻された）か
///    ファイルが無いなら、足りない分だけ戻す（利用者が作り直したファイルの無い同名フォルダーへは
///    合流する。何も上書きしないため）。ファイルが居座っていれば `AlreadyExists`。
/// 2. まだ生きていないファイルを控えた rev で `files/restore`。
/// 3. 全ファイルがもう戻せない（`not_found` / `invalid_revision`）なら `PathNotFound`（gone）。
///    フォルダーを作る前に判定する（戻せないのに空の器だけ作らない）。**一部だけ戻せない**
///    ときは残りを戻して成功とし、失った件数を警告ログに残す——その分はもう Dropbox の
///    ごみ箱にも無く、記録を残しても `Z` は二度と戻せない（残すと Undo の先頭に居座る）。
/// 4. 空のフォルダーを `create_folder_v2` で作る（既にあれば良し）。
///
/// **残る競争**: `in_progress` の待ちが打ち切られた後、その復元が終わる前に次の `Z` をすると、
/// 1 の列挙にまだ現れないので同じファイルへ `files/restore` を呼び直し、複製（`f (1).txt`）が
/// できうる。受け付け済みの復元を問い合わせる API が無いため、待ちの上限で薄めるだけにしている。
pub(super) async fn untrash_folder(
    http: &CloudHttp<'_>,
    src: &Path,
    manifest: &FolderManifest,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let api_path = url_to_api_path(&src.to_string_lossy())?;
    let name = api_path.rsplit('/').next().unwrap_or(&api_path).to_string();
    // 控えの小文字の相対パス → id。Dropbox のパスは大小を区別しないので `path_lower` と突き合わせる。
    let ours: HashMap<String, &str> = manifest
        .files
        .iter()
        .map(|f| (f.rel.to_lowercase(), f.id.as_str()))
        .collect();
    let prefix = format!("{}/", api_path.to_lowercase());

    // 1. 元の場所。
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

    // 2. ファイル。
    let mut gone = 0usize;
    for f in manifest.files.iter().filter(|f| !live.contains(&f.id)) {
        check_cancel(cancel)?;
        let path = format!("{api_path}/{}", f.rel);
        match restore_file(http, &path, f, cancel).await? {
            FileRestore::Restored => {}
            FileRestore::Gone => gone += 1,
        }
    }

    // 3. 全部もう戻せない。
    if !manifest.files.is_empty() && live.is_empty() && gone == manifest.files.len() {
        return Err(AppError::PathNotFound(src.to_string_lossy().into_owned()));
    }
    if gone > 0 {
        log::warn!(
            "Dropbox: {api_path} の {gone}/{} 件はもう戻せないため、残りだけ戻します",
            manifest.files.len()
        );
    }

    // 4. 空のフォルダー。控えが空なら起点自身が空のフォルダーだった。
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
        return Err(AppError::DropboxError(format!(
            "restore: HTTP 409 — {body}"
        )));
    }
    // 受け付けたが未完了。呼び直すと複製ができるので、同じ id で生きるまで待つ。
    let start = std::time::Instant::now();
    loop {
        if is_live_with_id(http, path, &f.id).await? {
            return Ok(FileRestore::Restored);
        }
        if start.elapsed() >= IN_PROGRESS_WAIT {
            return Err(AppError::DropboxError(format!(
                "restore: still in progress after {}s — {path}",
                IN_PROGRESS_WAIT.as_secs()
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
            Err(AppError::DropboxError(format!(
                "get_metadata: HTTP 409 — {body}"
            )))
        };
    }
    let v = json_of(check_dropbox_response(resp, "get_metadata").await?).await?;
    Ok(v["id"].as_str() == Some(id))
}

/// `create_folder_v2`（親もまとめて作る。実測）。同名のフォルダーが既にあれば良し、
/// ファイルが居座っていれば `AlreadyExists`。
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
        return Err(AppError::DropboxError(format!(
            "create_folder_v2: HTTP 409 — {body}"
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
        .map_err(|e| AppError::DropboxError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(tag: &str, lower: &str, name: &str) -> serde_json::Value {
        json!({".tag": tag, "path_lower": lower, "name": name, "id": format!("id:{name}"), "rev": format!("r{name}")})
    }

    /// 起点自身を除き、ファイルと「下に何も無いフォルダー」だけを、名前の大小で控える。
    /// 落ちる条件: 途中のフォルダーまで控える／`path_lower` の小文字のまま控える。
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

    /// 中身が同じ（空の）フォルダー同士でも鍵は別物。落ちる条件: 中身だけで鍵を組む
    /// （鍵で照合する復元実績が片方の成功をもう片方と取り違える。PR#2786 P1）。
    #[test]
    fn empty_folders_get_distinct_keys() {
        let a = FolderManifest::from_entries("/w/a", &[entry("folder", "/w/a", "a")]).unwrap();
        let b = FolderManifest::from_entries("/w/b", &[entry("folder", "/w/b", "b")]).unwrap();
        assert_ne!(a.encode(), b.encode());
    }

    /// 往復の数が上限を超えたら控えない。落ちる条件: 上限を見ない。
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

    /// 起点自身が応答に載らなければ控えない（配下のフォルダーを起点と取り違えない）。
    /// 落ちる条件: 最も浅いフォルダーを起点と推定し、`b/f.txt` を `f.txt` として控える。
    #[test]
    fn manifest_without_top_entry_is_none() {
        let entries = vec![
            entry("folder", "/w/a/b", "b"),
            entry("file", "/w/a/b/f.txt", "f.txt"),
        ];
        assert!(FolderManifest::from_entries("/w/a", &entries).is_none());
    }

    /// 鍵は往復でき、ファイルの鍵（`id:`）はフォルダーの鍵と取り違えない。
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
