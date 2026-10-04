//! 取り外し可能ドライブの状態（#1495）。
//!
//! 持つのは純粋な状態だけで、I/O はしない。「取り外せるか」の判定はブロックしうる I/O
//! （ボリュームのオープン・デバイス列挙）なので背景スレッドが調べ、結果をここへ書き込む。
//! UI スレッドはここを読むだけにする（読みは `Mutex` 越しのメモリ参照のみ）。
//!
//! 2 つの集合を持つ。
//!
//! - `ejectable`: 取り外し可能と判定されたドライブ文字（コマンドの有効条件が見る）。
//! - `ejecting`: 取り外しを要求中（または要求済みでドライブが消えるのを待っている）文字。
//!   ファイル監視が見て、このドライブ配下には監視を張らない（NextFiler 自身が握る
//!   ディレクトリハンドルが取り外しを拒否させないため）。

use std::collections::BTreeSet;
use std::path::{Component, Path, Prefix};
use std::sync::{LazyLock, Mutex};

/// `path` が `E:\…` / `e:` / `\\?\E:\…` のいずれかなら、そのドライブ文字（大文字）。
/// UNC・相対パスは `None`。I/O はしない。
pub fn drive_letter_of_path(path: &Path) -> Option<char> {
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(b) | Prefix::VerbatimDisk(b) => Some((b as char).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

/// 取り外し可能なドライブと、取り外し中のドライブの状態。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DriveEjectRegistry {
    ejectable: BTreeSet<char>,
    ejecting: BTreeSet<char>,
}

impl DriveEjectRegistry {
    /// 取り外し可能なドライブ文字の集合を丸ごと入れ替える。
    pub fn set_ejectable(&mut self, letters: impl IntoIterator<Item = char>) {
        self.ejectable = letters
            .into_iter()
            .map(|c| c.to_ascii_uppercase())
            .collect();
    }

    /// `letter` が取り外し可能と判定済みか。
    pub fn is_ejectable(&self, letter: char) -> bool {
        self.ejectable.contains(&letter.to_ascii_uppercase())
    }

    /// 取り外し中にする。既に取り外し中なら `false`（二重要求を弾く）。
    pub fn begin_ejecting(&mut self, letter: char) -> bool {
        self.ejecting.insert(letter.to_ascii_uppercase())
    }

    /// 取り外し中の印を外す。
    pub fn end_ejecting(&mut self, letter: char) {
        self.ejecting.remove(&letter.to_ascii_uppercase());
    }

    /// `path` が取り外し中のドライブ配下か。UNC・相対パスは常に偽。
    pub fn is_ejecting_path(&self, path: &Path) -> bool {
        drive_letter_of_path(path).is_some_and(|c| self.ejecting.contains(&c))
    }

    /// 存在しなくなったドライブ文字を取り外し中から外す（取り外し完了、または失敗後の抜去）。
    pub fn retain_ejecting_present(&mut self, present: impl IntoIterator<Item = char>) {
        let present: BTreeSet<char> = present
            .into_iter()
            .map(|c| c.to_ascii_uppercase())
            .collect();
        self.ejecting.retain(|c| present.contains(c));
    }
}

/// プロセス全体の状態。背景スレッドの判定結果（書き）と UI スレッドの参照（読み）が共有する。
static REGISTRY: LazyLock<Mutex<DriveEjectRegistry>> =
    LazyLock::new(|| Mutex::new(DriveEjectRegistry::default()));

/// ロック毒（別スレッドの panic）は状態を壊さない単純な集合なので吸収して続行する。
fn with<R>(f: impl FnOnce(&mut DriveEjectRegistry) -> R) -> R {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// 取り外し可能なドライブ文字の集合を丸ごと入れ替える（背景スレッドから）。
pub fn set_ejectable(letters: impl IntoIterator<Item = char>) {
    with(|r| r.set_ejectable(letters));
}

/// `letter` が取り外し可能と判定済みか（UI スレッドから読んでよい）。
pub fn is_ejectable_drive(letter: char) -> bool {
    with(|r| r.is_ejectable(letter))
}

/// 取り外し中にする。既に取り外し中なら `false`。
pub fn begin_ejecting(letter: char) -> bool {
    with(|r| r.begin_ejecting(letter))
}

/// 取り外し中の印を外す。
pub fn end_ejecting(letter: char) {
    with(|r| r.end_ejecting(letter));
}

/// `path` が取り外し中のドライブ配下か（ファイル監視の装着判定が見る）。
pub fn is_ejecting_path(path: &Path) -> bool {
    with(|r| r.is_ejecting_path(path))
}

/// 存在しなくなったドライブ文字を取り外し中から外す。
pub fn retain_ejecting_present(present: impl IntoIterator<Item = char>) {
    with(|r| r.retain_ejecting_present(present));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 二重要求を弾く。弾けないと同じドライブへ取り外しが二重に走る。
    #[test]
    fn begin_ejecting_twice_is_refused() {
        let mut r = DriveEjectRegistry::default();
        assert!(r.begin_ejecting('E'));
        assert!(!r.begin_ejecting('E'));
        assert!(!r.begin_ejecting('e'), "大文字小文字は同一視する");
    }

    /// 取り外し中と見なすのは該当ドライブ配下だけ。別ドライブ・UNC・相対は巻き込まない。
    #[test]
    fn ejecting_path_matches_only_that_drive() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        assert!(r.is_ejecting_path(Path::new(r"E:\x")));
        assert!(r.is_ejecting_path(Path::new(r"e:\")));
        assert!(r.is_ejecting_path(Path::new(r"\\?\E:\x")));
        assert!(!r.is_ejecting_path(Path::new(r"F:\")));
        assert!(!r.is_ejecting_path(Path::new(r"\\server\share")));
        assert!(!r.is_ejecting_path(Path::new(r"relative\x")));
    }

    #[test]
    fn end_ejecting_releases() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        r.end_ejecting('E');
        assert!(!r.is_ejecting_path(Path::new(r"E:\x")));
        assert!(r.begin_ejecting('E'), "解放後は再び要求できる");
    }

    /// 抜かれて存在しなくなった文字だけが外れ、まだ在る文字は残る。
    #[test]
    fn retain_present_drops_removed_letters() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        r.begin_ejecting('F');
        r.retain_ejecting_present(['C', 'F']);
        assert!(!r.is_ejecting_path(Path::new(r"E:\")));
        assert!(r.is_ejecting_path(Path::new(r"F:\")));
    }

    #[test]
    fn set_ejectable_replaces_whole_set() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable(['E', 'F']);
        assert!(r.is_ejectable('E') && r.is_ejectable('f'));
        r.set_ejectable(['G']);
        assert!(!r.is_ejectable('E') && !r.is_ejectable('F'));
        assert!(r.is_ejectable('G'));
    }

    #[test]
    fn drive_letter_of_path_accepts_disk_forms_only() {
        assert_eq!(drive_letter_of_path(Path::new(r"e:\a\b")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\?\E:\a")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\server\share\a")), None);
        assert_eq!(drive_letter_of_path(Path::new(r"a\b")), None);
    }
}
