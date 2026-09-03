//! 書庫の同一性（#1972）。
//!
//! 「どの書庫か」を表す値。物理ファイルとして存在する**根**と、その中を辿る**成分列**の 2 つを
//! 別々に持つ。書庫ごとの値（鍵 #1397）を引くキーがこれである。
//!
//! # 2 つに分けるのは、比較規則が違うから（PR#1976 レビュー P1）
//!
//! - **根は Windows のパス**。`C:\Work\a.zip` と `c:\work\A.ZIP` は同じファイルを指すので、
//!   序数・大文字小文字非区別で比べる（`path_identity::same_path`）。
//! - **中の成分は書庫が決めた名前**。ZIP のエントリ名は書庫の中に文字列として入っていて、
//!   provider は完全一致で列挙・検索する。つまり同じ `outer.zip` の中に `secret.zip` と
//!   `SECRET.ZIP` が**両方在って別々に開ける**。
//!
//! 1 本のパスへ畳んで全体を大文字小文字非区別で比べると、この 2 つが同じ書庫と見なされ、
//! 片方へ入れた鍵がもう片方の provider へ渡り、片方の入れ直しでもう片方の鍵まで消える。
//! 比較そのものは [`ArchivePassword`] 側（`same_archive_identity`）が持つ——ここは値だけで、
//! `path_identity` は infrastructure にあるため domain からは触れない。
//!
//! [`ArchivePassword`]: crate::application::archive_password::ArchivePassword
//!
//! # `PartialEq` を導出しない
//!
//! `==` は綴りの完全一致になり、根の大文字小文字違いを別物と答える。「同じ書庫か」は
//! `same_archive_identity` 1 か所で決める（`PathBuf` の `==` で取りこぼした #958 と同じ罠を
//! 型で塞ぐ）。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// どの書庫かを表す値（#1972）。
#[derive(Debug, Clone)]
pub struct ArchiveIdentity {
    /// 物理ファイルとして存在する書庫。多段ネストでも一番外側。
    root: PathBuf,
    /// 根の中を辿る成分列（外から内へ）。物理書庫を直に開いたなら空。
    inside: Vec<OsString>,
}

impl ArchiveIdentity {
    /// 物理ファイルとして存在する書庫そのもの。
    pub fn physical(root: PathBuf) -> Self {
        Self {
            root,
            inside: Vec::new(),
        }
    }

    /// `root` の中を `inside` で辿った先の書庫。`inside` が空なら
    /// [`physical`](Self::physical) と同じ。
    pub fn nested(root: PathBuf, inside: Vec<OsString>) -> Self {
        Self { root, inside }
    }

    /// 物理ファイルとして存在する書庫（多段ネストでも一番外側）。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 根の中を辿る成分列（外から内へ）。
    pub fn inside(&self) -> &[OsString] {
        &self.inside
    }

    /// 根そのものか（＝書庫の中に居ない）。
    pub fn is_physical(&self) -> bool {
        self.inside.is_empty()
    }

    /// この書庫の中へ 1 段入った同一性。
    pub fn join(&self, name: &OsStr) -> Self {
        let mut inside = self.inside.clone();
        inside.push(name.to_os_string());
        Self {
            root: self.root.clone(),
            inside,
        }
    }

    /// 利用者に見せる書庫の名前（ダイアログ・トースト用）。**ファイル名だけ**で、フルパスは
    /// 出さない（長いパスでレイアウトが崩れる, #1397）。
    pub fn display_name(&self) -> String {
        match self.inside.last() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => self
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    /// 根と成分列を 1 本に繋いだ表示用のパス。**引き当てには使わない**——繋いだ時点で
    /// 根と中の比較規則の違いが消える（モジュールの説明を参照）。
    pub fn display_path(&self) -> PathBuf {
        let mut path = self.root.clone();
        for name in &self.inside {
            path.push(name);
        }
        path
    }
}
