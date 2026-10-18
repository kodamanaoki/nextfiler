//! 仮想ごみ箱（#1434）の退避単位の一覧（#2714）。
//!
//! 退避フォルダー（`<root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\…`）を読み、復元画面が出す行の材料を作る。
//! 読むだけで何も変えない。**退避単位の形の名前だけ**を数える——退避フォルダーに利用者が
//! 置いた物は出さない（片付けの対象にもしない）。

use crate::domain::file_system::{FileSystem, FileType, VecSink};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_trash::{MANIFEST_FILE, Manifest, parse_entry_time, restore_target};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 退避単位 1 つ。
#[derive(Debug, Clone)]
pub struct TrashEntry {
    /// `<root>\<entry 名>`。
    pub dir: PathBuf,
    /// 削除時刻（entry 名から読む）。
    pub deleted_at: Option<SystemTime>,
    /// 退避先に実体が残っている項目だけ（manifest 順）。
    pub items: Vec<TrashItem>,
    /// manifest が無い／読めない。
    pub unreadable: bool,
}

/// 退避された項目 1 つ。
#[derive(Debug, Clone)]
pub struct TrashItem {
    /// `dir\<group>\<name>`。
    pub trash_path: PathBuf,
    pub name: String,
    /// manifest の `original`（表示用）。
    pub original: String,
    /// 戻す先。`None` ＝ 戻せない。
    pub target: Option<VirtualPath>,
    /// 出所の削除が途中で止まったフォルダーか。
    pub partial: bool,
    pub is_dir: bool,
}

/// `root` 直下の退避単位を新しい順（名前の降順）に返す。
///
/// root が無い・列挙に失敗したときは空。manifest が読めた単位は項目が 0 件でも返す
/// （「すべて空にする」の対象にするため）。
pub fn list_entries(local_fs: &dyn FileSystem, root: &Path) -> Vec<TrashEntry> {
    let mut sink = VecSink::default();
    if local_fs.list_directory(root, &mut sink, None).is_err() {
        return Vec::new();
    }
    let mut dirs: Vec<(String, PathBuf)> = sink
        .items
        .into_iter()
        .filter(|i| i.file_type == FileType::Directory)
        .filter(|i| parse_entry_time(&i.name).is_some())
        .map(|i| (i.name, i.path))
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter()
        .map(|(name, dir)| read_entry(local_fs, name, dir))
        .collect()
}

fn read_entry(local_fs: &dyn FileSystem, name: String, dir: PathBuf) -> TrashEntry {
    let deleted_at = parse_entry_time(&name);
    let manifest = read_manifest(local_fs, &dir);
    let Some(manifest) = manifest else {
        return TrashEntry {
            dir,
            deleted_at,
            items: Vec::new(),
            unreadable: true,
        };
    };
    let items = manifest
        .items
        .iter()
        .filter_map(|m| {
            let trash_path = dir.join(m.group.to_string()).join(&m.name);
            let item = local_fs.get_item(&trash_path).ok()?;
            Some(TrashItem {
                trash_path,
                name: m.name.clone(),
                original: m.original.clone(),
                target: restore_target(m),
                partial: m.partial,
                is_dir: item.is_dir(),
            })
        })
        .collect();
    TrashEntry {
        dir,
        deleted_at,
        items,
        unreadable: false,
    }
}

fn read_manifest(local_fs: &dyn FileSystem, dir: &Path) -> Option<Manifest> {
    let mut reader = local_fs.open_read(&dir.join(MANIFEST_FILE)).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut reader, &mut text).ok()?;
    Manifest::from_toml(&text).ok()
}
