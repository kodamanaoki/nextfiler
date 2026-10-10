//! 取り外し可能ドライブの状態（#1495）。
//!
//! 持つのは純粋な状態だけで、I/O はしない。「取り外せるか」の判定はブロックしうる I/O
//! （ボリュームのオープン・デバイス列挙）なので背景スレッドが調べ、結果をここへ書き込む。
//! UI スレッドはここを読むだけにする（読みは `Mutex` 越しのメモリ参照のみ）。
//!
//! 2 つの集合を持つ。
//!
//! - `ejectable`: 取り外し可能と判定されたドライブ文字と、その取り外し対象のデバイスノード
//!   （コマンドの有効条件が見る）。
//! - `ejecting`: 取り外しを要求中（または要求済みでドライブが消えるのを待っている）文字。
//!   ファイル監視が見て、このドライブ配下には監視を張らない（NextFiler 自身が握る
//!   ディレクトリハンドルが取り外しを拒否させないため）。ネットワークドライブの切断（#1378）も
//!   同じ理由でこの印を使う（`ERROR_OPEN_FILES` を自分で起こさないため）。
//!
//! 除外は**ドライブ文字**単位なので、フォルダーへのマウント（`C:\mnt\usb`）や `subst` の
//! 別名で同じボリュームを開いている監視は外れない（その場合は「使用中」で拒否される）。

use std::collections::{BTreeMap, BTreeSet};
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
    /// 取り外し可能なドライブ文字 → 取り外し要求の対象になるデバイスノード（DEVINST）。
    ///
    /// ノードを持つのは、**同じデバイスにぶら下がる別の文字**を引くため。パーティションが 2 つ
    /// ある USB ディスク（`E:` と `F:`）や複数スロットのカードリーダーは、1 文字の取り外しで
    /// 全部が外れる。片方の監視を残すと NextFiler 自身が「使用中」で拒否させる。
    ejectable: BTreeMap<char, u32>,
    ejecting: BTreeSet<char>,
}

impl DriveEjectRegistry {
    /// 取り外し可能なドライブ文字と、その取り外し対象ノードの組を丸ごと入れ替える。
    pub fn set_ejectable(&mut self, drives: impl IntoIterator<Item = (char, u32)>) {
        self.ejectable = drives
            .into_iter()
            .map(|(c, node)| (c.to_ascii_uppercase(), node))
            .collect();
    }

    /// `letter` が取り外し可能と判定済みか。
    pub fn is_ejectable(&self, letter: char) -> bool {
        self.ejectable.contains_key(&letter.to_ascii_uppercase())
    }

    /// `letter` と同じデバイスノードにぶら下がる文字（自身を含む、昇順）。
    /// 判定が未了・取り外し不可の文字は自身だけ。
    pub fn group_of(&self, letter: char) -> Vec<char> {
        let letter = letter.to_ascii_uppercase();
        match self.ejectable.get(&letter) {
            Some(node) => self
                .ejectable
                .iter()
                .filter(|(_, n)| *n == node)
                .map(|(c, _)| *c)
                .collect(),
            None => vec![letter],
        }
    }

    /// `letter` を含むデバイスの全文字を取り外し中にし、その文字を返す。
    /// どれかが既に取り外し中なら何もせず `None`（二重要求を弾く）。
    pub fn begin_ejecting(&mut self, letter: char) -> Option<Vec<char>> {
        let group = self.group_of(letter);
        if group.iter().any(|c| self.ejecting.contains(c)) {
            return None;
        }
        self.ejecting.extend(group.iter().copied());
        Some(group)
    }

    /// 取り外し中の印を外す（[`begin_ejecting`](Self::begin_ejecting) が返した文字を渡す）。
    pub fn end_ejecting(&mut self, letters: &[char]) {
        for c in letters {
            self.ejecting.remove(&c.to_ascii_uppercase());
        }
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
///
/// 窓（`WindowState`）ごとに持たないのは、デバイスが全窓に共通で判定スレッドが窓に属さない
/// うえ、取り外し中の除外は**全窓の**監視に効かせる必要があるため（別窓の監視が 1 本でも
/// 残れば拒否される）。
static REGISTRY: LazyLock<Mutex<DriveEjectRegistry>> =
    LazyLock::new(|| Mutex::new(DriveEjectRegistry::default()));

/// ロック毒（別スレッドの panic）は状態を壊さない単純な集合なので吸収して続行する。
fn with<R>(f: impl FnOnce(&mut DriveEjectRegistry) -> R) -> R {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// 取り外し可能なドライブ文字と対象ノードを丸ごと入れ替える（背景スレッドから）。
pub fn set_ejectable(drives: impl IntoIterator<Item = (char, u32)>) {
    with(|r| r.set_ejectable(drives));
}

/// `letter` が取り外し可能と判定済みか（UI スレッドから読んでよい）。
pub fn is_ejectable_drive(letter: char) -> bool {
    with(|r| r.is_ejectable(letter))
}

/// `letter` を含むデバイスの全文字を取り外し中にする。既に取り外し中なら `None`。
pub fn begin_ejecting(letter: char) -> Option<Vec<char>> {
    with(|r| r.begin_ejecting(letter))
}

/// 取り外し中の印を外す。
pub fn end_ejecting(letters: &[char]) {
    with(|r| r.end_ejecting(letters));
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
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E']));
        assert_eq!(r.begin_ejecting('E'), None);
        assert_eq!(r.begin_ejecting('e'), None, "大文字小文字は同一視する");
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
        r.end_ejecting(&['E']);
        assert!(!r.is_ejecting_path(Path::new(r"E:\x")));
        assert!(r.begin_ejecting('E').is_some(), "解放後は再び要求できる");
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
        r.set_ejectable([('E', 1), ('F', 2)]);
        assert!(r.is_ejectable('E') && r.is_ejectable('f'));
        r.set_ejectable([('G', 3)]);
        assert!(!r.is_ejectable('E') && !r.is_ejectable('F'));
        assert!(r.is_ejectable('G'));
    }

    /// 同じデバイスの別パーティションも一緒に取り外し中になる。片方だけだと、もう片方を
    /// 開いている NextFiler 自身の監視が取り外しを拒否させる。
    #[test]
    fn ejecting_marks_every_letter_of_the_same_device() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable([('E', 7), ('F', 7), ('G', 9)]);
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E', 'F']));
        assert!(
            r.is_ejecting_path(Path::new(r"F:\x")),
            "同じデバイスの F: も除外"
        );
        assert!(
            !r.is_ejecting_path(Path::new(r"G:\x")),
            "別デバイスは巻き込まない"
        );
        assert_eq!(r.begin_ejecting('F'), None, "同じデバイスの二重要求も弾く");
        r.end_ejecting(&['E', 'F']);
        assert!(!r.is_ejecting_path(Path::new(r"F:\x")));
    }

    /// 判定が未了（キャッシュに無い）の文字は自身だけを取り外し中にする。
    #[test]
    fn unknown_letter_groups_alone() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable([('F', 7)]);
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E']));
    }

    #[test]
    fn drive_letter_of_path_accepts_disk_forms_only() {
        assert_eq!(drive_letter_of_path(Path::new(r"e:\a\b")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\?\E:\a")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\server\share\a")), None);
        assert_eq!(drive_letter_of_path(Path::new(r"a\b")), None);
    }
}
