//! リンク作成コマンド（シンボリックリンク / ハードリンク / ジャンクション）の基盤型（#1342）。
//!
//! 利用者が選ぶのは [`LinkMode`] の 2 択（シンボリックリンクは特権が要る／ハードリンクか
//! ジャンクションかは対象がフォルダーかどうかで自動的に決まる）。FS 層が実際に受け取るのは
//! [`LinkKind`] の 3 種別で、[`LinkMode::kind_for`] が対象の種別から落とす。

use std::path::{Path, PathBuf};

use crate::domain::file_system::{FileItem, FileType};

/// 作ったリンクの同一性の控え（#2369）。作成直後の `get_item` から取り、あとで同じ名前に
/// あるものが作ったリンク自身かを照合する。
///
/// 照合の日時は作成日時（無ければ更新日時）。ローカルの `get_item` は `FindFirstFileW` で
/// リンク自身の属性と日時を返す（辿らない）。ハードリンクは実体と日時を共有するが、他の
/// プロセスが新しく作った項目なら作成日時が違う。
///
/// 割り切り: ハードリンクは実体の作成日時を共有するので、作った後に実体の作成日時を書き換える
/// と（タイムスタンプの一括変更・日時を保つツール）、同じリンクでも一致しなくなる。Undo は
/// 「入れ替わった」と判定して消さない側へ倒れる（他人の項目を消すより安全）。ファイル ID を
/// 控えに加えれば区別できる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkIdentity {
    file_type: FileType,
    is_reparse_point: bool,
    stamp: std::time::SystemTime,
}

impl LinkIdentity {
    /// 項目から控えを取る。日時（作成日時、無ければ更新日時）が無い項目は同一性の根拠に
    /// ならないので `None`。
    pub fn of(item: &FileItem) -> Option<Self> {
        Some(Self {
            file_type: item.file_type,
            is_reparse_point: item.is_reparse_point(),
            stamp: item.created.or(item.last_modified)?,
        })
    }

    /// 今の項目がこの控えと同じ項目か。
    pub fn matches(&self, item: &FileItem) -> bool {
        Self::of(item) == Some(*self)
    }
}

/// 利用者が選ぶ作り方（#1342）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMode {
    /// シンボリックリンク。`relative` が真なら相対形で保存を試みる
    /// （[`relative_link_target`] を参照。変換できなければ絶対のまま）。
    Symbolic { relative: bool },
    /// ハードリンク（ファイル）かジャンクション（フォルダー）。どちらも特権不要。
    HardOrJunction,
}

/// FS に頼む実際の種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Symbolic { relative: bool },
    Hard,
    Junction,
}

impl LinkMode {
    /// 対象がフォルダーかどうかで種別へ落とす。`Symbolic` はそのまま、`HardOrJunction` は
    /// `is_dir` なら `Junction`・でなければ `Hard`。
    pub fn kind_for(self, is_dir: bool) -> LinkKind {
        match self {
            LinkMode::Symbolic { relative } => LinkKind::Symbolic { relative },
            LinkMode::HardOrJunction => {
                if is_dir {
                    LinkKind::Junction
                } else {
                    LinkKind::Hard
                }
            }
        }
    }
}

/// `link_dir`（リンクを置くフォルダー）から `target` への相対形。両者が絶対パスで同じ
/// プレフィックス（ドライブ文字は大小無視・UNC は server/share まで一致）のときだけ `Some`。
/// 違えば `None`（呼び出し側が絶対へ倒す）。
///
/// 共通の祖先まで `..` を並べ、その先の `target` の残りを連結する。`link_dir` の直下なら
/// `..` は 0 個。実装は `Path::components()` の比較だけで行い、ディスクには触らない。
pub fn relative_link_target(link_dir: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let link_components: Vec<Component> = link_dir.components().collect();
    let target_components: Vec<Component> = target.components().collect();

    // プレフィックス（ドライブ文字 / UNC の server\share）が一致するか。
    fn same_prefix(a: Component, b: Component) -> bool {
        match (a, b) {
            (Component::Prefix(pa), Component::Prefix(pb)) => {
                prefix_key(pa.kind()) == prefix_key(pb.kind())
            }
            _ => false,
        }
    }

    fn prefix_key(kind: std::path::Prefix<'_>) -> Option<String> {
        use std::path::Prefix;
        match kind {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(format!("disk:{}", (letter as char).to_ascii_lowercase()))
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!(
                "unc:{}:{}",
                server.to_string_lossy().to_lowercase(),
                share.to_string_lossy().to_lowercase()
            )),
            _ => None,
        }
    }

    let (Some(link_first), Some(target_first)) =
        (link_components.first(), target_components.first())
    else {
        return None;
    };
    if !same_prefix(*link_first, *target_first) {
        return None;
    }

    // 共通の祖先までの一致数を数える（プレフィックスも通常の比較でよい: 同じキーなら
    // 大小の綴りが違っても `Component` の等値比較は失敗するため、先頭はここではなく
    // `same_prefix` で判定済みとして扱い、2 要素目以降だけを通常比較する）。
    let mut common = 1usize; // プレフィックスは一致確認済み。
    // RootDir が両方に続くのが通常（絶対パス前提）。
    while common < link_components.len()
        && common < target_components.len()
        && link_components[common] == target_components[common]
    {
        common += 1;
    }

    let up_steps = link_components.len().saturating_sub(common);
    let mut result = PathBuf::new();
    for _ in 0..up_steps {
        result.push("..");
    }
    for component in &target_components[common..] {
        result.push(component.as_os_str());
    }

    if result.as_os_str().is_empty() {
        return None;
    }

    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_link_target_walks_up_to_the_common_ancestor() {
        let got = relative_link_target(Path::new(r"C:\a\b"), Path::new(r"C:\a\c\x.txt"));
        assert_eq!(got, Some(Path::new("..").join("c").join("x.txt")));
    }

    #[test]
    fn relative_link_target_inside_the_link_dir_has_no_parent_steps() {
        let got = relative_link_target(Path::new(r"C:\a"), Path::new(r"C:\a\x.txt"));
        assert_eq!(got, Some(PathBuf::from("x.txt")));
    }

    #[test]
    fn relative_link_target_ignores_drive_letter_case() {
        let got = relative_link_target(Path::new(r"c:\a"), Path::new(r"C:\b"));
        assert_eq!(got, Some(Path::new("..").join("b")));
    }

    #[test]
    fn relative_link_target_is_none_across_prefixes() {
        assert_eq!(
            relative_link_target(Path::new(r"C:\a"), Path::new(r"D:\b")),
            None
        );
        assert_eq!(
            relative_link_target(Path::new(r"C:\a"), Path::new(r"\\srv\share\b")),
            None
        );
    }

    #[test]
    fn kind_for_picks_junction_for_directories_and_hard_link_for_files() {
        assert_eq!(LinkMode::HardOrJunction.kind_for(true), LinkKind::Junction);
        assert_eq!(LinkMode::HardOrJunction.kind_for(false), LinkKind::Hard);
    }

    #[test]
    fn kind_for_keeps_symbolic_and_its_relative_flag() {
        assert_eq!(
            LinkMode::Symbolic { relative: true }.kind_for(true),
            LinkKind::Symbolic { relative: true }
        );
        assert_eq!(
            LinkMode::Symbolic { relative: false }.kind_for(false),
            LinkKind::Symbolic { relative: false }
        );
    }
}
