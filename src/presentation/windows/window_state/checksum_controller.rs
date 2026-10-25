//! チェックサムファイルの作成と一括検証（#1391）のコマンド本体。
//!
//! 流れ（作成）:
//!
//! 1. [`start_create`](ChecksumController::start_create) — 押した時点の対象（選択ファイル）と
//!    書き出し先を確定し、[`ModalDialogKind::ChecksumCreate`] を投函する。
//! 2. [`open_create`](ChecksumController::open_create)（配送先）— オプションダイアログ → 投入。
//! 3. [`on_create_complete`](ChecksumController::on_create_complete) — 作った件数をトーストに出す。
//!
//! 流れ（検証）: [`start_verify`](ChecksumController::start_verify) がジョブを投げ、完了通知で
//! [`on_verify_complete`](ChecksumController::on_verify_complete) が結果ダイアログを投函する
//! （ファイルの検証 #643 と同じ「投げて戻る → 完了で続き」）。
//!
//! 書式・解析は [`checksum_file`](crate::application::checksum_file)、計算・書き出し・名前の
//! 解決はジョブ（`CreateChecksumJob` / `VerifyChecksumJob`）が持つ。ここは「何を対象にするか」
//! 「どの場所なら受け付けるか」「ダイアログをどう挟むか」だけを担う。

use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::checksum_file::{ChecksumCreateOutcome, ChecksumVerifyOutcome};
use crate::application::file_hash::HashTarget;
use crate::application::job_manager::JobId;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::checksum_create_dialog::{
    ChecksumCreateChoice, ChecksumCreateRequest,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 押した時点で確定した作成の材料（[`ModalDialogKind::ChecksumCreate`] が運ぶ）。
///
/// **対象と書き出し先はここで確定させて値で運ぶ**（一覧エクスポート #1366 と同じ作法）。
/// 配送までに列挙の完了が挟まって選択が揺れても、計算するのは押したときのファイル。
pub struct ChecksumCreateModal {
    pub dialog: ChecksumCreateRequest,
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// 書き出し先（ペインの現在地の FS 境界パス）。
    pub dest_dir: PathBuf,
}

/// 実行中の作成ジョブの結果の受け皿。完了通知（`op_type = CREATE_CHECKSUM`）で引く。
pub struct PendingCreateChecksum {
    pub outcome: Arc<Mutex<Option<ChecksumCreateOutcome>>>,
}

/// 実行中の検証ジョブの結果の受け皿。完了通知（`op_type = VERIFY_CHECKSUMS`）で引き、
/// 結果ダイアログへ連れていく。
pub struct PendingVerifyChecksum {
    pub outcome: Arc<Mutex<ChecksumVerifyOutcome>>,
}

pub struct ChecksumController;

impl ChecksumController {
    /// `IDM_TOOLS_CREATE_CHECKSUM` の本体。
    ///
    /// **書けない場所ならダイアログを出す前に断る**（`can_write_to_current` の条件に加えて、
    /// 排他的な新規作成を保証できる FS——ローカル——に限る）。
    /// メニューの淡色は `needs_target` 止まりで、`[keybindings]` のキーはそこを通らない
    /// （分割・結合と同じ関係）。書庫内でダイアログまで進めてからジョブが `Unsupported` で
    /// 落ちると、何を直せばよいのかが伝わらない。
    pub fn start_create(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::create_modal(state, pane_index) {
            Ok(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// 投函する材料を組む。断るときは理由の文言。
    pub(crate) fn create_modal(
        state: &WindowState,
        pane_index: usize,
    ) -> Result<ModalDialogKind, String> {
        let Some((fs, items)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-checksum-no-files"));
        };
        if items.is_empty() {
            return Err(crate::fl!("toast-checksum-no-files"));
        }
        // ファイルのリンク（シンボリックリンク・SFTP / FTP のリンク・opaque な reparse）は断る。
        // 検証はリンクを辿らない（#2634）ので、リンク先をハッシュした行を書くと、自分で作った
        // チェックサムが自分で検証できず「場所を解決できません」になる。黙って落とすと
        // 「全部確かめたつもりで一部しか見ていない」成果物になるので、全体を名前つきで断る。
        // フォルダーのリンク（ジャンクション等）は `collect_targets` がフォルダーとして落とす。
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir()
                    && (item.file_type == crate::domain::file_system::FileType::Symlink
                        || item.is_opaque_reparse_point())
            })
        {
            return Err(crate::fl!("toast-checksum-create-link", name = link.name));
        }
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        // 作れるのは `create_file` が既存を変えないと保証できる FS だけ
        // （`WritableFileSystem::supports_exclusive_create`。FTP や書庫内などは不可）。
        // 保証が無い FS の `create_file` は既存を空にしうるので、計算中に現れた同名のファイルを壊す。
        let exclusive = fs
            .as_writable()
            .is_some_and(|w| w.supports_exclusive_create());
        if !exclusive || current.is_synthetic_view() {
            return Err(crate::fl!("toast-checksum-create-unsupported"));
        }
        let dialog = ChecksumCreateRequest {
            file_count: items.len(),
            single_name: (items.len() == 1).then(|| items[0].name.clone()),
            folder_name: folder_name_for_default(&current),
        };
        Ok(ModalDialogKind::ChecksumCreate {
            request: Box::new(ChecksumCreateModal {
                dialog,
                items,
                fs,
                dest_dir: current.fs_boundary_path(),
            }),
        })
    }

    /// オプションダイアログを出し、確定したらジョブを投入する
    /// （[`ModalDialogKind::ChecksumCreate`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して投入する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_create(window: HWND, modal: ChecksumCreateModal) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let choice = dialog_service.show_checksum_create_dialog(window, &modal.dialog, h_font);

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            // 選んだ形式で書けない名前（全形式の `/`・SFV の `;` 始まり・`\` か改行・末尾の空白）は、ジョブを
            // 投げる前に理由を添えて断る。ジョブの `InvalidFileName` は「無効なファイル名です」と
            // しか言えず、同じ名前が SHA-256 なら書けることが伝わらない（実機で確認）。
            if let Some((_, reason)) = crate::application::checksum_file::unrepresentable_name(
                choice.format,
                modal.items.iter().map(|i| i.name.as_str()),
            ) {
                Self::toast_warn(state, unrepresentable_toast(reason));
                return;
            }
            // 出力名が出力先直下の名前にならない（ファイルごとで入力名が `:` か `\` を含む・
            // まとめるで付けた名前が `/` `\` `:` を含む等）ものも、ジョブの理由なしの
            // `InvalidFileName` の前に理由を添えて断る（#2664）。
            if let Some(unplaceable) = crate::application::checksum_file::unplaceable_output(
                choice.format,
                &choice.mode,
                modal.items.iter().map(|i| i.name.as_str()),
            ) {
                Self::toast_warn(state, unplaceable_toast(unplaceable));
                return;
            }
            Self::submit_create(state, modal, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// 作成ジョブを投入し、完了で引く受け皿を控える。
    ///
    /// 履歴の文脈は登録しない——作ったファイルを消す逆操作は持たず、完了時に
    /// `is_recordable_mutation` が「記録だけ」の項目として積む（分割・結合と同じ）。
    pub(crate) fn submit_create(
        state: &mut WindowState,
        modal: ChecksumCreateModal,
        choice: ChecksumCreateChoice,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(None));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = modal.items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-checksum"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_create_checksum(
                modal.items,
                modal.fs,
                modal.dest_dir,
                choice.format,
                choice.mode,
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_create_checksum
                .insert(id, PendingCreateChecksum { outcome });
        }
        job_id
    }

    /// 作成ジョブの完了で件数を知らせる。成功のときだけ——失敗はエラー通知（汎用経路）が、
    /// キャンセルは利用者の意思が表している。
    pub fn on_create_complete(
        state: &mut WindowState,
        pending: PendingCreateChecksum,
        result: &Result<(), AppError>,
    ) {
        if result.is_err() {
            return;
        }
        let count = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |o| o.written.len());
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-checksum-created",
                count = count
            )));
        }
    }

    /// `IDM_TOOLS_VERIFY_CHECKSUM` の本体。選んだチェックサムファイルで検証するジョブを投入する。
    ///
    /// 名前の基準は**ペインの現在地**。選んだファイルはどれも現在地の直下にあるので、書かれた
    /// 相対パスをそこから解決する。現在地が実フォルダーでない一覧（検索結果・タグ・横断集約・
    /// セクション見出し）は断る——行が別々のフォルダーから来ていて基準が定まらず、しかも
    /// 疑似 FS の一覧を取り直すと検索のやり直しなどに化ける（#660 の無限再帰と同じ穴）。
    pub fn start_verify(state: &mut WindowState, pane_index: usize) {
        let Some((fs, sources)) = FileVerifyController::collect_targets(state, pane_index) else {
            return;
        };
        if sources.is_empty() {
            Self::toast_warn(state, crate::fl!("toast-checksum-no-files"));
            return;
        }
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        if !supports_verify_base(&current) {
            Self::toast_warn(state, crate::fl!("toast-checksum-verify-unsupported"));
            return;
        }
        let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-verify-checksum"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_verify_checksums(
                sources,
                fs,
                current.fs_boundary_path(),
                crate::infrastructure::preview_resolver::ansi_default(),
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_verify_checksum
                .insert(id, PendingVerifyChecksum { outcome });
        }
    }

    /// 検証ジョブの完了を受け、結果ダイアログを投函する。呼び出し側が進捗ダイアログを閉じた
    /// あとに呼ぶ。**ここでは開かず投函する**（#1942。呼び出し元は `&mut WindowState` を
    /// 握っており、モーダルループがその借用と重なる）。
    pub fn on_verify_complete(window: HWND, pending: PendingVerifyChecksum) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ChecksumVerify {
                pending: Box::new(pending),
            }),
        );
    }

    /// 検証結果を出す（[`ModalDialogKind::ChecksumVerify`] の配送先）。借用の 3 区間は
    /// [`open_create`](Self::open_create) と同じ。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_verify_result(window: HWND, pending: PendingVerifyChecksum) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 1 件も集まらなかった（投入直後に止められた等）ときは空の一覧になるので出さない。
        if outcome.rows.is_empty() && outcome.sources.is_empty() {
            return;
        }
        // 区間 1。
        let Some((h_font, dialog_service)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // 区間 2。
        dialog_service.show_checksum_verify_dialog(window, outcome, h_font);
        // 区間 3。
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            LayoutController::restore_focus(state);
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// 書けない理由ごとのトースト。どの形が書けないかを名指しする（トーストは折り返すが読み切れる
/// 長さに保つので、ほかの形式の案内は仕様書に置く。#2772 より前は約 27 文字で切れた）。
fn unrepresentable_toast(reason: crate::application::checksum_file::Unrepresentable) -> String {
    use crate::application::checksum_file::Unrepresentable;
    match reason {
        Unrepresentable::Slash => crate::fl!("toast-checksum-slash"),
        Unrepresentable::CommentMark => crate::fl!("toast-checksum-sfv-unrepresentable"),
        Unrepresentable::BackslashOrNewline => {
            crate::fl!("toast-checksum-sfv-backslash-newline")
        }
        Unrepresentable::TrailingWhitespace => crate::fl!("toast-checksum-sfv-trailing-space"),
    }
}

/// 出力名が置けない理由ごとのトースト（#2664）。名前そのものは載せない（#2772 より前は約 27 文字で切れた。今は折り返すが、読み切れる長さに保つ）。
/// ファイルごとのときに「まとめれば作れる」ことは仕様書に置く。
fn unplaceable_toast(reason: crate::application::checksum_file::UnplaceableOutput) -> String {
    use crate::application::checksum_file::UnplaceableOutput;
    match reason {
        UnplaceableOutput::PerFileSource => crate::fl!("toast-checksum-per-file-unplaceable"),
        UnplaceableOutput::CombinedName => crate::fl!("toast-checksum-combined-name-invalid"),
    }
}

/// 複数件のときの既定のファイル名に使うフォルダー名。
///
/// **場所のパス（`VirtualPath`）だけから**取る。表示名を FS に問い合わせると、クラウドでは
/// UI スレッドがネットワークを待つ。名前を持たない場所——ドライブ直下・クラウドのルート・
/// サーバールート・Seafile のライブラリ直下（区間が repo_id）・名前を持たない id 区間——では
/// `None` で、`checksums` に落ちる（[`default_output_name`]）。#2627 で作成がローカル以外にも
/// 広がったので、リモートのフォルダーも名前で既定名を作る。
///
/// [`default_output_name`]: crate::application::checksum_file::default_output_name
fn folder_name_for_default(current: &VirtualPath) -> Option<String> {
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_string());
    match current {
        VirtualPath::Physical(p) if p.is_absolute() => {
            p.file_name().map(|n| n.to_string_lossy().into_owned())
        }
        // id 区間は名前を伴うときだけ（伴わなければ `file_name` が id か固定のサービス名を返す）。
        VirtualPath::GoogleDrive { segments }
        | VirtualPath::Box { segments }
        | VirtualPath::PCloud { segments } => {
            if current.is_root_location() {
                return None;
            }
            segments.last().and_then(|(_, name)| non_empty(name))
        }
        VirtualPath::Sftp { path, .. }
        | VirtualPath::Ftp { path, .. }
        | VirtualPath::WebDav { path, .. }
        | VirtualPath::Wpd { path, .. }
        | VirtualPath::S3 { path, .. } => path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .and_then(non_empty),
        // 先頭の区間は repo_id（ライブラリ名ではない）なので、その下の階層だけ。
        VirtualPath::Seafile { path, .. } => {
            let trimmed = path.trim_matches('/');
            match trimmed.split_once('/') {
                Some((_repo, inner)) => inner.rsplit('/').next().and_then(non_empty),
                None => None,
            }
        }
        // MEGA の区間はノードハンドルで名前ではない（全階層、#2536）。表示名は FS に問い合わせる
        // ことになり UI スレッドがネットワークを待つので、既定名は `checksums` に落とす。
        VirtualPath::Mega { .. } => None,
        VirtualPath::OneDrive { .. }
        | VirtualPath::SharePoint { .. }
        | VirtualPath::Dropbox { .. } => {
            if current.is_root_location() {
                None
            } else {
                current.file_name().and_then(|n| non_empty(&n))
            }
        }
        _ => None,
    }
}

/// 現在地が、チェックサムに書かれた相対パスの基準にできる実フォルダーか。
fn supports_verify_base(current: &VirtualPath) -> bool {
    if current.is_synthetic_view() || crate::application::navigator::is_cross_fs_listing(current) {
        return false;
    }
    !matches!(current, VirtualPath::Physical(p)
        if crate::application::navigator::is_section_root(&p.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// 置けない理由ごとに、その形を名指しするトーストを選ぶ（#2664）。
    #[test]
    fn unplaceable_toast_names_the_reason() {
        use crate::application::checksum_file::UnplaceableOutput::*;
        crate::tests::i18n::init_i18n();
        assert_eq!(
            unplaceable_toast(PerFileSource),
            crate::fl!("toast-checksum-per-file-unplaceable")
        );
        assert_eq!(
            unplaceable_toast(CombinedName),
            crate::fl!("toast-checksum-combined-name-invalid")
        );
        assert_ne!(
            crate::fl!("toast-checksum-per-file-unplaceable"),
            crate::fl!("toast-checksum-combined-name-invalid")
        );
    }

    /// 理由ごとに、その形を名指しするトーストを選ぶ（腕の取り違えは入口のテストでは見えない——
    /// テストのハーネスにはトーストが無い）。
    #[test]
    fn unrepresentable_toast_names_the_reason() {
        use crate::application::checksum_file::Unrepresentable::*;
        crate::tests::i18n::init_i18n();
        assert_eq!(
            unrepresentable_toast(Slash),
            crate::fl!("toast-checksum-slash")
        );
        assert_eq!(
            unrepresentable_toast(CommentMark),
            crate::fl!("toast-checksum-sfv-unrepresentable")
        );
        assert_eq!(
            unrepresentable_toast(BackslashOrNewline),
            crate::fl!("toast-checksum-sfv-backslash-newline")
        );
        assert_eq!(
            unrepresentable_toast(TrailingWhitespace),
            crate::fl!("toast-checksum-sfv-trailing-space")
        );
    }

    #[test]
    fn folder_name_for_local_paths() {
        assert_eq!(
            folder_name_for_default(&VirtualPath::from_physical(PathBuf::from(r"C:\work\dist"))),
            Some("dist".to_string())
        );
        // ドライブルートは名前を持たない → 既定名へ落ちる。
        assert_eq!(
            folder_name_for_default(&VirtualPath::from_physical(PathBuf::from(r"C:\"))),
            None
        );
    }

    /// #2627: リモートのフォルダーも名前で既定名を作る。名前を持たない場所（ルート・id だけの
    /// 区間・Seafile のライブラリ直下）は `None` で、id やサービス名を名前にしない。
    #[test]
    fn folder_name_for_remote_paths_uses_the_folder_name_only_when_it_has_one() {
        let name = |s: &str| folder_name_for_default(&VirtualPath::from_string(s));
        assert_eq!(
            name("sftp://tester@127.0.0.1:2222/upload/dist"),
            Some("dist".into())
        );
        assert_eq!(name("sftp://tester@127.0.0.1:2222/"), None);
        assert_eq!(
            name("davs://alice@cloud.example.com:443/dav/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("s3http://key@127.0.0.1:9000/bucket/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("seafilehttp://h:8000/d0664aa4-3f97-4a7b-8164-edb48e5adc62/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("seafilehttp://h:8000/d0664aa4-3f97-4a7b-8164-edb48e5adc62"),
            None
        );
        assert_eq!(
            name("https://www.dropbox.com/home/Work"),
            Some("Work".into())
        );
        assert_eq!(name("https://www.dropbox.com/home"), None);
        assert_eq!(
            name("https://onedrive.live.com/Documents/folder"),
            Some("folder".into())
        );
        // ドライブルート（`parent()` が無い）は名前にしない。個人用のドライブルートは 0 段で、
        // `Documents` はその直下のフォルダー（#2790）。
        assert_eq!(name("https://onedrive.live.com"), None);
        assert_eq!(
            name("https://onedrive.live.com/Documents"),
            Some("Documents".into())
        );
        assert_eq!(
            name("gdrive://root:Google%20Drive/abc123:dist"),
            Some("dist".into())
        );
        assert_eq!(name("gdrive://abc123"), None);
        assert_eq!(name("gdrive://root"), None);
        assert_eq!(name("box://0"), None);
    }

    /// 実フォルダー（ローカル・書庫内・接続型）は基準にでき、検索結果・横断集約・セクション
    /// 見出しは基準にできない。
    #[test]
    fn verify_base_rejects_listings_without_a_single_folder() {
        assert!(supports_verify_base(&VirtualPath::from_physical(
            PathBuf::from(r"C:\work")
        )));
        assert!(supports_verify_base(&VirtualPath::from_archive(
            PathBuf::from(r"C:\work\dist.zip"),
            PathBuf::new(),
        )));
        assert!(supports_verify_base(&VirtualPath::from_string(
            "sftp://user@host:22/srv"
        )));
        for pseudo in ["pinned://", "drives://"] {
            assert!(
                !supports_verify_base(&VirtualPath::from_physical(Path::new(pseudo).into())),
                "{pseudo}"
            );
        }
    }
}
