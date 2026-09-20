//! 書庫のパスワードを利用者が明示的に預ける導線（#2177）。
//! （なぜ要るか：`-p` の rar は一覧が通り、#1397 の 2 経路＝展開ジョブ／archive:// を開けなかった合流点に届かない。
//!  provider は尋ねない規約なので、利用者が始める入口をここに 1 つ足す。zip / 7z の中身だけ暗号化にも
//!  展開せずにプレビューを読む入口として効く。鍵の預け先は `ArchivePassword::set` で、合流点と同じ 1 か所。）
//! 対象はエンコーディング（#1502）と違って根へ畳まない（#1972。鍵は書庫 1 つずつ違う）。

use super::WindowState;
use crate::domain::FileItem;
use crate::domain::archive_identity::ArchiveIdentity;
use crate::domain::archive_provider::ArchiveProvider;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub struct ArchivePasswordController;

/// コマンドを実行できない理由（トースト）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PasswordBlocked {
    /// 対象の書庫が決まらない（書庫を選んでもいないし、書庫の中にも居ない）。
    NoTarget,
    /// 対象は決まったが、その形式は鍵を受け付けない（tar / lzh 等。`ArchiveProvider::accepts_password`）。
    Unsupported,
}

impl ArchivePasswordController {
    /// 対象の書庫を決める（`WindowState` から現在地・選択・provider を取り、
    /// [`target_of`](Self::target_of) へ渡す）。
    pub(crate) fn resolve_target(state: &WindowState) -> Result<ArchiveIdentity, PasswordBlocked> {
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let archive = Self::target_of(
            pane.get_current_path(),
            &pane.get_selected_file_items(),
            &state.services.archive_providers,
        )
        .ok_or(PasswordBlocked::NoTarget)?;
        if !Self::accepts_password(&archive, &state.services.archive_providers) {
            return Err(PasswordBlocked::Unsupported);
        }
        Ok(archive)
    }

    /// 現在地と選択から対象の書庫の同一性を選ぶ純関数。
    ///
    /// - 書庫の中に居る（[`VirtualPath::Archive`]）→ その書庫自身（`archive_path`）の同一性
    ///   （[`identity_of`](crate::application::archive_password::identity_of)。最内殻。`None`
    ///   なら対象なし）。このとき選択は見ない——書庫の中の項目が持つのは書庫内の相対パスで、
    ///   物理の書庫を指せないため。
    /// - 物理フォルダー（[`VirtualPath::Physical`]）→ 選択がちょうど 1 件で、それがファイルで、
    ///   いずれかの provider の `supports` が真のときだけその 1 件。
    /// - それ以外（クラウド・検索結果・複数選択・対象なし）→ `None`。
    pub(crate) fn target_of(
        current: &VirtualPath,
        selected: &[FileItem],
        providers: &[Arc<dyn ArchiveProvider>],
    ) -> Option<ArchiveIdentity> {
        match current {
            VirtualPath::Archive { archive_path, .. } => {
                crate::application::archive_password::identity_of(archive_path)
            }
            VirtualPath::Physical(_) => match selected {
                [only] if !only.is_dir() && providers.iter().any(|p| p.supports(&only.path)) => {
                    Some(ArchiveIdentity::physical(only.path.clone()))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `identity` の書庫を扱う provider が鍵を受け付けるか。provider の引き当ては
    /// `provider.supports(&identity.display_path())`（最内殻の名前の拡張子で決まる）。
    ///
    /// **拡張子をここに書き写さない**（`accepts_password` が唯一の判断）。
    fn accepts_password(
        identity: &ArchiveIdentity,
        providers: &[Arc<dyn ArchiveProvider>],
    ) -> bool {
        providers
            .iter()
            .find(|provider| provider.supports(&identity.display_path()))
            .is_some_and(|provider| provider.accepts_password())
    }

    /// 明示コマンドで鍵を尋ね、預ける（`ModalDialogKind::ArchivePasswordEntry` の配送先）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_entry(window: HWND, archive: ArchiveIdentity) {
        let _ = (window, archive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
    use crate::domain::error::AppError;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    /// テスト用の provider。拡張子と `accepts_password` の申告だけを固定できる。
    struct StubProvider {
        extensions: &'static [&'static str],
        password: bool,
    }

    impl ArchiveProvider for StubProvider {
        fn supported_extensions(&self) -> &[&str] {
            self.extensions
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            Ok(vec![])
        }
        fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            Ok(true)
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            Ok(vec![])
        }
        fn accepts_password(&self) -> bool {
            self.password
        }
    }

    fn rar_provider() -> Arc<dyn ArchiveProvider> {
        Arc::new(StubProvider {
            extensions: &["rar"],
            password: true,
        })
    }

    fn tar_provider() -> Arc<dyn ArchiveProvider> {
        Arc::new(StubProvider {
            extensions: &["tar"],
            password: false,
        })
    }

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    fn inside(archive: &str, internal: &str) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(physical(archive)),
            internal_path: PathBuf::from(internal),
        }
    }

    fn file(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::File, 0, None, 0)
    }

    fn dir(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        FileItem::new(name, p, crate::domain::FileType::Directory, 0, None, 0)
    }

    /// 同一性を見比べやすい形へ分解する（根と、書庫の中の成分列）。
    fn parts(identity: &ArchiveIdentity) -> (PathBuf, Vec<String>) {
        (
            identity.root().to_path_buf(),
            identity
                .inside()
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect(),
        )
    }

    /// 多段ネストの中に居るとき、対象は**最内殻**の書庫（根へ畳まない, #1972）。
    #[test]
    fn inside_a_nested_archive_the_innermost_archive_is_the_target() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "inner.7z")),
            internal_path: PathBuf::from("dir"),
        };

        let identity = ArchivePasswordController::target_of(&current, &[], &[])
            .expect("ネストの中では最内殻の書庫が対象になる");
        assert_eq!(
            parts(&identity),
            (
                PathBuf::from(r"C:\work\outer.zip"),
                vec!["inner.7z".to_string()]
            )
        );
    }

    /// 書庫の中に居るときは、選択ではなくその書庫が対象になる。
    #[test]
    fn inside_an_archive_the_selection_is_ignored() {
        let current = inside(r"C:\work\src.zip", "docs");
        let selected = vec![file("docs/other.zip")];

        let identity = ArchivePasswordController::target_of(&current, &selected, &[])
            .expect("書庫の中では現在地の書庫が対象になる");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\src.zip"), Vec::new())
        );
    }

    /// 物理フォルダーでは、鍵を扱える provider が対応する拡張子をちょうど 1 件選んでいるときだけ
    /// 対象が決まる。
    #[test]
    fn in_a_physical_folder_exactly_one_selected_archive_file_is_the_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        let identity =
            ArchivePasswordController::target_of(&current, &[file(r"C:\work\a.rar")], &providers)
                .expect("対応する拡張子を 1 件選んでいれば対象になる");
        assert_eq!(
            parts(&identity),
            (PathBuf::from(r"C:\work\a.rar"), Vec::new())
        );
    }

    /// **ディレクトリは対象にしない。** `assets.rar` という名前のフォルダーは provider の
    /// 拡張子判定を通ってしまうので、ここで落とさないと存在しない鍵の対象になる。
    #[test]
    fn a_directory_named_like_an_archive_is_not_a_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        assert!(
            ArchivePasswordController::target_of(
                &current,
                &[dir(r"C:\work\assets.rar")],
                &providers
            )
            .is_none()
        );
    }

    /// どの provider も対応しない拡張子（`.txt`）は対象にならない。
    #[test]
    fn a_selected_file_no_provider_supports_is_not_a_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider(), tar_provider()];

        assert!(
            ArchivePasswordController::target_of(&current, &[file(r"C:\work\a.txt")], &providers)
                .is_none()
        );
    }

    /// 複数選択ではどちらに効かせるか決まらない。
    #[test]
    fn multiple_selection_has_no_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        assert!(
            ArchivePasswordController::target_of(
                &current,
                &[file(r"C:\work\a.rar"), file(r"C:\work\b.rar")],
                &providers
            )
            .is_none()
        );
    }

    /// クラウド・検索結果など、物理でも書庫でもない場所では対象が決まらない。
    #[test]
    fn non_physical_locations_have_no_target() {
        let current = VirtualPath::from_string("gdrive://root");
        let providers = vec![rar_provider()];

        assert!(
            ArchivePasswordController::target_of(&current, &[file("a.rar")], &providers).is_none()
        );
    }

    /// 鍵を受け付けない形式（`accepts_password() == false`）は、対象は決まっても弾かれる
    /// （`resolve_target` は `WindowState` が要るので純関数側で固定する）。
    #[test]
    fn a_format_without_password_support_is_blocked() {
        let identity = ArchiveIdentity::physical(PathBuf::from(r"C:\work\a.tar"));
        let providers = vec![tar_provider()];

        assert!(!ArchivePasswordController::accepts_password(
            &identity, &providers
        ));
    }
}
