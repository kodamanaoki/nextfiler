//! FS 境界のパスとノードツリーの対応（#2536）。
//!
//! MEGA は同じ親に**同名のノードが並びうる**ので、名前でノードを指せない。境界パスは名前でなく
//! **ハンドルの連鎖**で表す: `/`（Cloud Drive のルート）と `/<h1>/<h2>/…`（ルート直下から順に、
//! 各ノードの 8 文字のハンドル）。表示名とパスの区間が一致しない FS なので、名前で子のパスを組む
//! 経路（`child_for_listing_item` 等）を使わず、行の境界パスから組むこと（Seafile #2537 と同じ罠）。
//!
//! 最後の区間だけは名前や旧ハンドルでもよい（[`resolve`]。ジョブ層が書き込み前に組んだパスを
//! 書き込み後も使うため）。例外として、新規ファイルの宛先（`requires_create_before_write() == false` の FS では、ジョブ層が
//! `join_child(親の境界パス, 名前)` で合成する）は最後の 1 区間だけが**これから作る名前**になる。
//! それを読むのが [`resolve_for_write`]。
//!
//! HTTP に依存しない純粋な変換だけを持つ。Windows の `\` 区切りも `/` と同じに受ける。

use std::path::{Path, PathBuf};

use super::tree::{MegaNode, MegaTree};
use crate::domain::error::AppError;

type Result<T> = std::result::Result<T, AppError>;

/// ノードハンドルの長さ（base64url 8 文字）。
const HANDLE_LEN: usize = 8;

/// ハンドルの形（base64url 8 文字）か。
pub fn is_handle(text: &str) -> bool {
    text.len() == HANDLE_LEN
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 区切り（`/`・`\`）で分けた空でない区間。
fn segments(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn invalid_path(path: &Path, why: &str) -> AppError {
    AppError::InvalidPath(format!("{}: {why}", path.to_string_lossy()).into())
}

/// 境界パスをハンドルの連鎖にする。`/` は空の連鎖。区間がハンドルの形でなければ `InvalidPath`
/// （`.` / `..` / 名前そのものを含む）。
pub fn parse_boundary(path: &Path) -> Result<Vec<String>> {
    let chain = segments(path);
    match chain.iter().find(|s| !is_handle(s)) {
        Some(bad) => Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        )),
        None => Ok(chain),
    }
}

/// ハンドルの連鎖から境界パスを作る。空の連鎖は `/`。
pub fn boundary_from_chain(chain: &[String]) -> PathBuf {
    PathBuf::from(format!("/{}", chain.join("/")))
}

/// 親の境界パスの下に子のハンドルを連ねる。
pub fn child_boundary(parent: &Path, handle: &str) -> PathBuf {
    let parent = parent.to_string_lossy().replace('\\', "/");
    let parent = parent.trim_end_matches('/');
    PathBuf::from(format!("{parent}/{handle}"))
}

/// 連鎖をルートから順にたどる。各段で親子関係を検証し、ずれていれば `PathNotFound`。
fn walk<'a>(tree: &'a MegaTree, chain: &[String], path: &Path) -> Result<&'a MegaNode> {
    let not_found = || AppError::PathNotFound(path.to_string_lossy().into_owned());
    let root = tree
        .root_handle()
        .and_then(|h| tree.get(h))
        .ok_or_else(not_found)?;
    let mut current = root;
    for handle in chain {
        let next = tree.get(handle).ok_or_else(not_found)?;
        if next.parent.as_deref() != Some(current.handle.as_str()) {
            return Err(not_found());
        }
        current = next;
    }
    Ok(current)
}

/// 最後の区間を、親の子から (1) そのハンドルを持つノード (2) ハンドルの形なら、上書きで置き換わった
/// 後継（同じ親の子であるもの） (3) 名前の完全一致（大小区別。同名が複数なら先頭＝`resolve_existing` と
/// 同じ規則）の順で探す。
fn find_last<'a>(tree: &'a MegaTree, parent: &MegaNode, last: &str) -> Option<&'a MegaNode> {
    let in_parent = |node: &&MegaNode| node.parent.as_deref() == Some(parent.handle.as_str());
    if is_handle(last) {
        if let Some(node) = tree.get(last).filter(in_parent) {
            return Some(node);
        }
        if let Some(node) = tree
            .successor_of(last)
            .and_then(|new| tree.get(new))
            .filter(in_parent)
        {
            return Some(node);
        }
    }
    tree.children_named(&parent.handle, last, |a, b| a == b)
        .into_iter()
        .next()
}

/// 境界パスのノードを引く。空の連鎖はルートノード。
///
/// 最後の区間より前はハンドルの連鎖として厳密に検証する。**最後の区間**はハンドル・旧ハンドル
/// （後継へ読み替え）・名前のいずれでもよい（[`find_last`] の順）。ジョブ層は書き込み先を
/// `親の連鎖/名前` で合成し、上書き前のハンドルのまま記録して後で引くため（PR#2754 レビュー P2）。
/// 未知のハンドル形の文字列は名前として引く（`IMG_0001` のような 8 文字の名前が実在する）。
pub fn resolve<'a>(tree: &'a MegaTree, path: &Path) -> Result<&'a MegaNode> {
    let mut chain = segments(path);
    let Some(last) = chain.pop() else {
        return walk(tree, &[], path);
    };
    if let Some(bad) = chain.iter().find(|s| !is_handle(s)) {
        return Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        ));
    }
    if last == "." || last == ".." {
        return Err(invalid_path(path, "`.` and `..` are not valid names"));
    }
    let parent = walk(tree, &chain, path)?;
    find_last(tree, parent, &last)
        .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().into_owned()))
}

/// 書き込み先の解決結果。
#[derive(Debug, Clone, PartialEq)]
pub enum WriteTarget<'a> {
    /// 既に在るノード（上書き・既存への書き込み）。
    Existing(&'a MegaNode),
    /// これから作る項目。`name` は最後の区間の文字列そのもの。
    New { parent: &'a MegaNode, name: String },
}

/// 書き込み先の境界パスを解く。最後の区間より前は [`resolve`] と同じくハンドルの連鎖として
/// 厳密に検証する（ずれは `PathNotFound`、親がフォルダー／ルート系でなければ `InvalidPath`）。
///
/// 最後の区間は [`resolve`] と同じ順（ハンドル → 後継 → 名前の完全一致）で既存ノードに解け、
/// 見つかれば [`WriteTarget::Existing`]（名前一致も既存＝**上書き**。パスベース FS の「既存パスへの
/// `open_write` は上書き」と同じ意味。リモート編集が同じパスへ繰り返し書き戻すと、1 回目の上書きで
/// 旧ハンドルが消えても後継で同じ実体に当たる）。どれも無いときだけ、その文字列を名前として
/// [`WriteTarget::New`]。**ハンドルの形をした未知の文字列は名前として扱う**ので、後継の表に無い消えた
/// ハンドルは名前として新規作成されうる。空・`.`・`..` の名前は `InvalidPath`。`/` だけならルートノードの
/// `Existing`。
pub fn resolve_for_write<'a>(tree: &'a MegaTree, path: &Path) -> Result<WriteTarget<'a>> {
    let mut chain = segments(path);
    let Some(last) = chain.pop() else {
        return Ok(WriteTarget::Existing(walk(tree, &[], path)?));
    };
    if let Some(bad) = chain.iter().find(|s| !is_handle(s)) {
        return Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        ));
    }
    let parent = walk(tree, &chain, path)?;
    if !parent.kind.is_container() {
        return Err(invalid_path(path, "the parent is not a folder"));
    }
    if last == "." || last == ".." {
        return Err(invalid_path(path, "`.` and `..` are not valid names"));
    }
    if let Some(existing) = find_last(tree, parent, &last) {
        return Ok(WriteTarget::Existing(existing));
    }
    Ok(WriteTarget::New { parent, name: last })
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
