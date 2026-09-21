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
    /// 書庫の中に居るが、その書庫の名前（ネストの内側の内部パス）が通常成分だけで表せず、
    /// 同一性を持てない（[`identity_of`](crate::application::archive_password::identity_of) が
    /// `None`。#1972「表せないものは持てない」）。
    NotKeyable,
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
        )?;
        if !Self::accepts_password(&archive, &state.services.archive_providers) {
            return Err(PasswordBlocked::Unsupported);
        }
        Ok(archive)
    }

    /// 現在地と選択から対象の書庫の同一性を選ぶ純関数。
    ///
    /// - 書庫の中に居る（[`VirtualPath::Archive`]）→ その書庫自身（`archive_path`）の同一性
    ///   （[`identity_of`](crate::application::archive_password::identity_of)。最内殻。`None`
    ///   なら `NotKeyable`（鍵を持てない書庫）。このとき選択は見ない——書庫の中の項目が持つのは
    ///   書庫内の相対パスで、物理の書庫を指せないため。
    /// - 物理フォルダー（[`VirtualPath::Physical`]）→ 選択がちょうど 1 件で、それがファイルで、
    ///   いずれかの provider の `supports` が真のときだけその 1 件。
    /// - それ以外（クラウド・検索結果・複数選択・対象なし）→ `NoTarget`。
    pub(crate) fn target_of(
        current: &VirtualPath,
        selected: &[FileItem],
        providers: &[Arc<dyn ArchiveProvider>],
    ) -> Result<ArchiveIdentity, PasswordBlocked> {
        match current {
            VirtualPath::Archive { archive_path, .. } => {
                crate::application::archive_password::identity_of(archive_path)
                    .ok_or(PasswordBlocked::NotKeyable)
            }
            VirtualPath::Physical(_) => match selected {
                [only] if !only.is_dir() && providers.iter().any(|p| p.supports(&only.path)) => {
                    Ok(ArchiveIdentity::physical(only.path.clone()))
                }
                _ => Err(PasswordBlocked::NoTarget),
            },
            _ => Err(PasswordBlocked::NoTarget),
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
    /// 借用は 3 区間（[`DirectoryListingController::open_archive_password`] と同じ形, #1942）:
    /// 1. **開く前**——台帳に印を付け、ダイアログサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、鍵を預けて後始末をする。
    ///
    /// # 通る鍵か分かる前に預ける
    ///
    /// 列挙の失敗から来るプロンプトと同じ規律。鍵を試す手段が「もう 1 度読む」ことそのもの
    /// なので、ここでは確かめずに預ける。間違えていれば、一覧なら次の失敗が
    /// `ArchivePasswordIncorrect` で戻って尋ね直しの直前に捨てられ（#1961）、プレビューなら
    /// 「預かっているパスワードが違います」（`MetaReason::ArchivePasswordIncorrect`）が出て、
    /// このコマンドで上書きできる。**RAR4 の中身だけ暗号化は検証値を持たない**ので、誤鍵は
    /// `ArchiveError`（汎用の失敗）に見える（#2151）——そのときも上書きできるのは同じ。
    ///
    /// # 預けた後に何を描き直すか
    ///
    /// 一覧は描き直さない——中身だけ暗号化した書庫はヘッダーが平文で、鍵の有無で名前は変わらない
    /// （エンコーディング #1502 が書庫ルートへ掃き出すのとは逆）。変わるのは**プレビュー**で、
    /// 同じ対象を描き直す入口が [`PreviewController::update_for_selection`] の同一性判定
    /// （`preview_shown`）に弾かれるので、判定を落としてから呼ぶ。**描き直す相手が無いとき**
    /// ——対象の書庫の中に居ない（物理フォルダーで書庫を選んで預けた）か、プレビューを畳んで
    /// いる——は画面が何も変わらないので、預かったことをトーストで返す。黙って終わると
    /// 「入ったのか」が分からず同じ操作を繰り返す。
    ///
    /// # 同じ書庫の列挙が走っていたら
    ///
    /// 開いている間に届いた同じ書庫の失敗は台帳（`ArchivePromptState`）が後続として積み、
    /// 決着後に [`DirectoryListingController::settle_explicit_prompt`] が答えのとおりに捌く。
    /// 決着の瞬間に走っていた列挙は決着済みとして控え、遅れて失敗が届いても尋ね直さない
    /// （#1961。「覚えている鍵があるあいだは尋ねない」を明示コマンドにも通す）。**中断も
    /// 決着**で、`Declined` として引き継ぐ——遅れて届いた失敗は尋ね直さず表示だけになる。
    /// 明示コマンドは「保護されています」を見て断ったわけではないが、閉じた直後に同じ書庫の
    /// プロンプトが出るのは、要らないと答えた直後に尋ね直されるのと同じ体験なので揃える。
    ///
    /// [`DirectoryListingController::open_archive_password`]:
    ///     super::DirectoryListingController::open_archive_password
    /// [`PreviewController::update_for_selection`]:
    ///     super::PreviewController::update_for_selection
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_entry(window: HWND, archive: ArchiveIdentity) {
        use super::{DirectoryListingController, PreviewController, popup_host};
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt;

        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        DirectoryListingController::begin_explicit_prompt(state, &archive);
        let archive_name = archive.display_name();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        // h_font に null を渡すとダイアログ側が既定フォント（Body 14px）を作る。
        let password = dialog_service.show_archive_password_dialog(
            window,
            &archive_name,
            ArchivePasswordPrompt::Explicit,
            windows::Win32::Graphics::Gdi::HFONT(std::ptr::null_mut()),
        );

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(password) = password else {
            DirectoryListingController::settle_explicit_prompt(state, window, &archive, false);
            return;
        };
        state
            .services
            .archive_password
            .set(&archive, Some(password));
        DirectoryListingController::settle_explicit_prompt(state, window, &archive, true);

        let pane_index = state.ui.pane_manager.active_pane_index();
        let redraws_preview = Self::is_inside(
            state.ui.pane_manager.panes[pane_index].get_current_path(),
            &archive,
        ) && PreviewController::is_active(state);
        if redraws_preview {
            state.ui.layout_state.preview_shown = None;
            PreviewController::update_for_selection(state, pane_index);
        } else if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-archive-password-stored",
                name = archive_name.as_str()
            )));
        }
    }

    /// `path` が `archive` **そのもの**の中か（ネストの内側は含まない）。
    ///
    /// 鍵は書庫 1 つずつ違うので、`outer.zip` の鍵を預けても `outer.zip!/inner.7z!/` の中で
    /// 見ているプレビューは変わらない。同一性の判定は預かり所と同じ規則
    /// （[`same_archive_identity`](crate::application::archive_password::same_archive_identity)）。
    fn is_inside(path: &VirtualPath, archive: &ArchiveIdentity) -> bool {
        use crate::application::archive_password::{identity_of, same_archive_identity};

        match path {
            VirtualPath::Archive { archive_path, .. } => identity_of(archive_path)
                .is_some_and(|current| same_archive_identity(&current, archive)),
            _ => false,
        }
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

    /// 書庫の中に居ても、その書庫の名前が通常成分だけで表せない（`identity_of` が `None`、#1972）
    /// ときは「対象なし」でなく「鍵を持てない」で弾く（#2190）。同じ `NoTarget` に畳むと
    /// 「書庫の中で実行してください」と言われる。
    #[test]
    fn inside_an_archive_whose_name_cannot_be_keyed_is_blocked_as_not_keyable() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(inside(r"C:\work\outer.zip", "../inner.7z")),
            internal_path: PathBuf::new(),
        };

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[], &[]),
            Err(PasswordBlocked::NotKeyable)
        ));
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

        assert!(matches!(
            ArchivePasswordController::target_of(
                &current,
                &[dir(r"C:\work\assets.rar")],
                &providers
            ),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// どの provider も対応しない拡張子（`.txt`）は対象にならない。
    #[test]
    fn a_selected_file_no_provider_supports_is_not_a_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider(), tar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[file(r"C:\work\a.txt")], &providers),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// 複数選択ではどちらに効かせるか決まらない。
    #[test]
    fn multiple_selection_has_no_target() {
        let current = physical(r"C:\work");
        let providers = vec![rar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(
                &current,
                &[file(r"C:\work\a.rar"), file(r"C:\work\b.rar")],
                &providers
            ),
            Err(PasswordBlocked::NoTarget)
        ));
    }

    /// クラウド・検索結果など、物理でも書庫でもない場所では対象が決まらない。
    #[test]
    fn non_physical_locations_have_no_target() {
        let current = VirtualPath::from_string("gdrive://root");
        let providers = vec![rar_provider()];

        assert!(matches!(
            ArchivePasswordController::target_of(&current, &[file("a.rar")], &providers),
            Err(PasswordBlocked::NoTarget)
        ));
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

    // ---- open_entry（モーダルを跨ぐ本体）----

    use crate::application::job_manager::{JobId, ListDirCompletion};
    use crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state_observing_dialogs,
    };
    use crate::tests::modal_pump::with_modal_pump;

    fn secret_rar() -> ArchiveIdentity {
        ArchiveIdentity::physical(PathBuf::from(r"C:\secret.rar"))
    }

    fn secret_rar_root() -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(physical(r"C:\secret.rar")),
            internal_path: PathBuf::new(),
        }
    }

    fn state_with_dialogs() -> (WindowState, Arc<crate::tests::mocks::MockDialogService>) {
        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        (state, dialogs)
    }

    /// **明示コマンドは「入力してください」の文言で尋ね、入った鍵をそのまま預ける。**
    ///
    /// 「保護されています」（`Required`）で尋ねると、暗号化されていない書庫を選んで押した
    /// ときに嘘になる。預ける先は列挙の失敗から来るプロンプトと同じ預かり所なので、provider
    /// 側の変更なしにプレビュー・内容検索・コピーへ効く。
    #[test]
    fn the_explicit_entry_asks_with_the_explicit_prompt_and_stores_the_key() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![("secret.rar".to_string(), ArchivePasswordPrompt::Explicit)],
            "明示コマンドの文言で尋ねていない"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            Some("hunter2".to_string()),
            "入力した鍵が預かられていない"
        );
    }

    /// **中断したら何も預からず、台帳も閉じる。**
    ///
    /// 台帳（`ArchivePromptState`）を開いたままにすると、その後に届く同じ書庫の失敗が
    /// 「開いているプロンプトの後続」として積まれ続けて誰にも配られない——尋ねもエラー表示も
    /// されず、一覧が「読み込み中」のまま固まる。閉じたことは**次の失敗が普通に尋ねる**ことで
    /// 見る。
    #[test]
    fn cancelling_the_entry_stores_nothing_and_closes_the_ledger() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(None);
        dialogs.push_archive_password_result(Some("later".to_string()));

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            None,
            "中断したのに鍵を預かっている"
        );

        // 中断の**後**に投入された列挙（台帳に控えていないジョブ）が失敗すれば、今度は尋ねる。
        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        with_modal_pump(&mut state, |state, window| {
            super::super::DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: secret_rar_root(),
                    result: Err(AppError::ArchivePasswordRequired("secret.rar".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![
                ("secret.rar".to_string(), ArchivePasswordPrompt::Explicit),
                ("secret.rar".to_string(), ArchivePasswordPrompt::Required),
            ],
            "中断した明示プロンプトが台帳に残り、次の失敗が後続として飲み込まれている"
        );
    }

    /// **鍵を預けた瞬間に走っていた同じ書庫の列挙が失敗して戻っても、尋ね直さない**
    /// （#1961 の規律を明示コマンドにも通す）。
    ///
    /// その列挙は預けられる前の鍵（鍵なし）で走り切っているだけで、預かった鍵が間違って
    /// いたわけではない。尋ね直すと同じ鍵を 2 回入力させることになり、しかも `retry` 扱いで
    /// **正しい鍵を捨てる**。
    #[test]
    fn a_listing_in_flight_when_the_key_is_entered_does_not_ask_again() {
        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // 明示コマンドを押した時点で、その書庫の列挙が走っていた。
        let job = JobId::from_raw(3);
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });
        // 遅れて、その列挙の失敗が届く。
        with_modal_pump(&mut state, |state, window| {
            super::super::DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: secret_rar_root(),
                    result: Err(AppError::ArchivePasswordRequired("secret.rar".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "預けた鍵で走っていない列挙の失敗で尋ね直している"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.rar")),
            Some("hunter2".to_string()),
            "遅れて届いた失敗が、たった今預けた鍵を捨てている"
        );
    }

    /// **その書庫の中に居てプレビューが出ているなら、預けた後にプレビューを描き直す**
    /// （#1569 の同一性判定 `preview_shown` を落として `update_for_selection` へ通す）。
    /// 落とさないと「同じ対象」として弾かれ、鍵を入れたのにプレビューが「パスワードで
    /// 保護されています」のまま残る。
    ///
    /// 実運用で起きるのは**出すものが変わらない**ケース（同じファイルにカーソルを置いたまま鍵を
    /// 入れる）なので、鍵を入れる前の同一性を「いま出すべきもの」と**同じ値**にしておく。
    /// 描き直したことは、プレビュー要求の世代（`preview_generation`）が進んだことで見る
    /// ——同一性の値は前後で同じなので、値では区別できない。
    #[test]
    fn entering_the_key_inside_the_archive_redraws_the_same_preview() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.layout_state.preview_visible = true;
        // 一覧は空（モックのリストビュー）で対象なし＝「現在フォルダー」の表示。その同一性を
        // 先に据えておくと、判定を落とさない実装では `update_for_selection` が弾いて世代が進まない。
        state.ui.layout_state.preview_shown = Some(PreviewShown::CurrentFolder {
            url: secret_rar_root().to_canonical_url(),
            item_count: 0,
        });
        let before = state.ui.layout_state.preview_generation;

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_ne!(
            state.ui.layout_state.preview_generation, before,
            "書庫の中で鍵を預けたのに、同じ対象のプレビューが描き直されていない"
        );
        assert!(
            state.ui.layout_state.preview_shown.is_some(),
            "描き直した後の同一性が組み直されていない"
        );
    }

    /// プレビューを畳んでいるときは描き直す相手が無い——同一性判定に触らず、預かったことを
    /// トーストへ倒す（`update_for_selection` は非表示なら何もしないので、落としただけでは
    /// 画面が何も変わらず「入ったのか」が分からない）。
    #[test]
    fn entering_the_key_with_the_preview_hidden_leaves_the_identity_alone() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let tab = state.ui.pane_manager.panes[0].add_tab(secret_rar_root());
        state.ui.pane_manager.panes[0].switch_tab(tab);
        state.ui.layout_state.preview_visible = false;
        let shown = PreviewShown::CurrentFolder {
            url: secret_rar_root().to_canonical_url(),
            item_count: 1,
        };
        state.ui.layout_state.preview_shown = Some(shown.clone());

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            state.ui.layout_state.preview_shown,
            Some(shown),
            "プレビューを畳んでいるのに同一性判定を落としている"
        );
    }

    /// ネストした書庫でも、鍵を受け付けるかは**最内殻の名前**で引いた provider が決める
    /// （`display_path()` の末尾成分）。根の拡張子で引くと、`outer.zip` の中の `inner.tar` に
    /// 鍵の導線が出る（またはその逆）。
    #[test]
    fn a_nested_archive_is_judged_by_its_innermost_name() {
        let providers = vec![rar_provider(), tar_provider()];
        let root = PathBuf::from(r"C:\work\outer.tar");

        let inner_rar = ArchiveIdentity::nested(root.clone(), vec!["inner.rar".into()]);
        assert!(
            ArchivePasswordController::accepts_password(&inner_rar, &providers),
            "outer.tar の中の inner.rar は鍵を受け付ける"
        );

        let inner_tar = ArchiveIdentity::nested(
            PathBuf::from(r"C:\work\outer.rar"),
            vec!["inner.tar".into()],
        );
        assert!(
            !ArchivePasswordController::accepts_password(&inner_tar, &providers),
            "outer.rar の中の inner.tar は鍵を受け付けない"
        );
    }

    /// 逆に、**別の場所（物理フォルダーで書庫を選んで預けた）ならプレビューには触らない**。
    /// 落とすと、無関係なファイルのプレビューが「読み込み中」を挟んで描き直される。
    #[test]
    fn entering_the_key_elsewhere_leaves_the_preview_alone() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;

        let (mut state, dialogs) = state_with_dialogs();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let shown = PreviewShown::CurrentFolder {
            url: "file:///C:/work".to_string(),
            item_count: 2,
        };
        state.ui.layout_state.preview_shown = Some(shown.clone());

        with_modal_pump(&mut state, |_, window| unsafe {
            ArchivePasswordController::open_entry(window, secret_rar())
        });

        assert_eq!(
            state.ui.layout_state.preview_shown,
            Some(shown),
            "書庫の外で預けたのにプレビューの同一性判定を落としている"
        );
    }
}
