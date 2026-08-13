//! ドロップ可否判定。
//!
//! ドラッグ&ドロップ（#585）と、メニュー経由のコピー/移動の双方で再利用できる、
//! 「宛先へ転送を投入してよいか」の純粋な判定ロジックを提供する。Win32 非依存で
//! 単体テスト可能。実際のジョブ投入や UI 反映は呼び出し側が行う。

use super::file_system::{FileSystem, is_same_filesystem};
use std::path::{Path, PathBuf};

/// 宛先へコピー/移動を投入してよいかの判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropEligibility {
    /// 投入してよい。
    Eligible,
    /// 同一 FS かつ全 source の親が宛先と一致するため、実質何も起きない（no-op）。
    Redundant,
    /// 宛先 FS が書き込み不可（アーカイブ等の読み取り専用）。
    DestReadOnly,
    /// move なのに出所 FS が書き込み不可（アーカイブ等）で、出所の削除ができない。
    SrcReadOnly,
    /// move で、自分自身または自分の子孫フォルダーを宛先にしている。
    IntoSelfOrChild,
}

/// 同一 FS かつ全 source の親ディレクトリが宛先と一致するなら `true`（投入しても無意味）。
///
/// `submit_transfer` 前段の早期終了ガードと完全に同値。`same_fs` は呼び出し側で
/// [`is_same_filesystem`] を評価した結果を渡す。
pub fn is_redundant_transfer(same_fs: bool, paths: &[PathBuf], target_dir: &Path) -> bool {
    same_fs && paths.iter().all(|p| p.parent() == Some(target_dir))
}

/// ドロップ可否を判定する。`paths` は転送対象（source）、`target_dir` は宛先ディレクトリ。
///
/// 判定順は「読み取り専用宛先 → 読み取り専用出所での move → 冗長（no-op）→ 自己/子孫への move → 投入可」。
pub fn evaluate_drop(
    is_move: bool,
    paths: &[PathBuf],
    target_dir: &Path,
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
) -> DropEligibility {
    // 宛先が書き込み不可（アーカイブ等）なら投入できない。
    if dest_fs.as_writable().is_none() {
        return DropEligibility::DestReadOnly;
    }

    // move は copy 後に出所を削除する。出所 FS が書き込み不可（アーカイブ等）だと削除できず
    // 入出力エラーになるため、move は禁止する（copy は許可）。
    if is_move && src_fs.as_writable().is_none() {
        return DropEligibility::SrcReadOnly;
    }

    let same_fs = is_same_filesystem(src_fs, dest_fs);

    if is_redundant_transfer(same_fs, paths, target_dir) {
        return DropEligibility::Redundant;
    }

    // move では自分自身/子孫フォルダーを宛先にできない。パスの包含関係でしか判定できないため
    // 同一 FS のときのみ評価する（`starts_with` は宛先＝source 自身のケースも含む）。
    if is_move && same_fs && paths.iter().any(|src| target_dir.starts_with(src)) {
        return DropEligibility::IntoSelfOrChild;
    }

    DropEligibility::Eligible
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
    use std::sync::Arc;

    #[test]
    fn redundant_when_same_fs_and_parents_match() {
        let paths = vec![
            PathBuf::from("C:\\foo\\a.txt"),
            PathBuf::from("C:\\foo\\b.txt"),
        ];
        assert!(is_redundant_transfer(true, &paths, Path::new("C:\\foo")));
    }

    #[test]
    fn not_redundant_when_parent_differs() {
        let paths = vec![PathBuf::from("C:\\foo\\a.txt")];
        assert!(!is_redundant_transfer(true, &paths, Path::new("C:\\bar")));
    }

    #[test]
    fn not_redundant_when_cross_fs() {
        let paths = vec![PathBuf::from("C:\\foo\\a.txt")];
        assert!(!is_redundant_transfer(false, &paths, Path::new("C:\\foo")));
    }

    #[test]
    fn dest_read_only_is_rejected() {
        let src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let dest: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let paths = vec![PathBuf::from("C:\\foo\\a.txt")];
        assert_eq!(
            evaluate_drop(
                false,
                &paths,
                Path::new("C:\\bar"),
                src.as_ref(),
                dest.as_ref()
            ),
            DropEligibility::DestReadOnly
        );
    }

    #[test]
    fn move_from_read_only_source_is_rejected() {
        // 出所がアーカイブ等の読み取り専用 FS のとき、move は禁止（出所を削除できないため）。
        let src: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("archive/sub/a.txt")];
        assert_eq!(
            evaluate_drop(
                true,
                &paths,
                Path::new("C:\\bar"),
                src.as_ref(),
                dest.as_ref()
            ),
            DropEligibility::SrcReadOnly
        );
    }

    #[test]
    fn copy_from_read_only_source_is_eligible() {
        // copy は出所削除を伴わないため、読み取り専用 FS からでも許可する。
        let src: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("archive/sub/a.txt")];
        assert_eq!(
            evaluate_drop(
                false,
                &paths,
                Path::new("C:\\bar"),
                src.as_ref(),
                dest.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn redundant_drop_onto_current_parent() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("C:\\foo\\a.txt")];
        assert_eq!(
            evaluate_drop(
                false,
                &paths,
                Path::new("C:\\foo"),
                fs.as_ref(),
                fs.as_ref()
            ),
            DropEligibility::Redundant
        );
    }

    #[test]
    fn move_into_self_is_rejected() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("C:\\foo\\sub")];
        assert_eq!(
            evaluate_drop(
                true,
                &paths,
                Path::new("C:\\foo\\sub"),
                fs.as_ref(),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_child_is_rejected() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("C:\\foo\\sub")];
        assert_eq!(
            evaluate_drop(
                true,
                &paths,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref(),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_sibling_is_eligible() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("C:\\foo\\sub")];
        assert_eq!(
            evaluate_drop(
                true,
                &paths,
                Path::new("C:\\foo\\other"),
                fs.as_ref(),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn copy_into_self_is_eligible() {
        // self/child 制約は move 限定。copy はフォルダー内へのコピーを許容する。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let paths = vec![PathBuf::from("C:\\foo\\sub")];
        assert_eq!(
            evaluate_drop(
                false,
                &paths,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref(),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }
}
