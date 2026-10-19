//! パス編集（Omnibar の `Edit` モード）のサブフォルダー補完（#1377）。
//!
//! 打ちかけの末尾セグメントの**親**を非同期に列挙し、子フォルダー名を照合して COMBOBOX の
//! ドロップダウンへ候補として流す。規則（入力の分け方・補完してよい親・並び順）は
//! [`path_completion`] が持ち、ここは状態と I/O と COMBOBOX の出し入れだけを受け持つ。
//!
//! - 入口は `CBN_EDITCHANGE` の 1 本（[`on_edit_query_changed`](OmnibarController::on_edit_query_changed)）。
//!   プログラムの書き換え（履歴・登録フォルダーの循環、`Esc` の復元）は
//!   `edit_changed_by_user` で弾く。
//! - 列挙はパンくずのフライアウト（#825）と同じジョブ・レーン・通知経路に相乗りし、宛先だけを
//!   [`ExpansionTarget::PathCompletion`] で分ける。UI スレッドは I/O を待たない。
//! - 候補を出している間だけ `↑` / `↓`（候補の選択）・`Tab`（確定して次の階層へ）・`Esc`（候補を
//!   閉じる）の意味が変わる。閉じていれば従来どおり（履歴・登録フォルダーの循環、フォーカス巡回）。
//! - `Edit` モードを抜けると [`set_mode`](OmnibarController::set_mode) が
//!   [`cancel_path_completion`](OmnibarController::cancel_path_completion) を呼んで畳む。
//! - 区切りの無い入力（空欄・`s`・`sftp:`）には、子フォルダーの代わりに手で打てるリモート
//!   スキームを説明付きで並べる（#1493、規則は [`scheme_completion`]）。表から同期で絞るだけで
//!   列挙は無い。候補の器・キーの意味・後始末はサブフォルダー補完と共有する。
//!
//! [`path_completion`]: crate::presentation::components::path_completion
//! [`scheme_completion`]: crate::presentation::components::scheme_completion

use super::ui_components::{CompletionRow, PathCompletionState, PathListing};
use super::{DirectoryListingController, OmnibarController, WindowState};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::path_completion::{
    CANDIDATE_LIMIT, accept_text, candidate_text, folder_names, parent_location, rank,
    resolve_parent, split_input,
};
use crate::presentation::components::scheme_completion::{self, scheme_candidates};

/// 親の綴り `parent_text` の子フォルダーの列挙を投げる。補完しない親・解決できない親なら `None`。
///
/// アドレスバー（#1377）と移動先・宛先ダイアログ（#2317）が共有する。違うのは完了の宛先
/// `target` だけで、どの親を補完するか・FS をどう解決するか・隠しフォルダーをどう扱うかは
/// 入力欄によらず同じでなければならない。
///
/// 例外はフォルダーエイリアス（#1461）で、`location_aliases` が真のときだけエイリアスの親
/// （`/proj\`・`~\`）を展開した先を列挙する。真にするのは**確定でもエイリアスを展開する入口**
/// （アドレスバー・移動先ダイアログ・宛先ダイアログ、#2706）だけ——確定で展開しない入口で
/// 補完だけ展開すると、候補の場所と確定で開く場所が食い違う。
pub(super) fn request_completion_listing(
    state: &mut WindowState,
    parent_text: &str,
    target: ExpansionTarget,
    location_aliases: bool,
) -> Option<JobId> {
    let location = if location_aliases {
        let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
            state.services.registered_folder_manager.get(),
        );
        resolve_parent(parent_text, &sources)?
    } else {
        parent_location(parent_text)?
    };
    // FS の解決はフライアウトと同じくアクティブペインの `Navigator` に委ねる。失敗（未ログインの
    // クラウド・未接続の接続先）は黙って補完しない——打鍵のたびにログイン確認やエラーを
    // 出すわけにはいかない。
    let active_idx = state.ui.pane_manager.active_pane_index();
    let fs = state.ui.pane_manager.panes[active_idx]
        .active_tab_mut()
        .navigator
        .resolve_fs(&location)
        .ok()?;
    // 隠しフォルダーの扱いは一覧・ツリー・フライアウトと同じ解決（#835 / #1457）。
    let visibility = DirectoryListingController::resolve_visibility(state, &location);
    state.services.job_manager.as_ref()?.request_tree_expansion(
        fs,
        location.to_fs_path(),
        target,
        visibility,
    )
}

impl OmnibarController {
    /// パス編集中に入力が変わったとき（`CBN_EDITCHANGE`）。
    pub fn on_edit_query_changed(state: &mut WindowState) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return;
        }
        let Some(text) = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .filter(|ab| ab.edit_changed_by_user())
            .map(|ab| ab.get_path())
        else {
            return;
        };
        Self::update_path_completion(state, &text);
    }

    /// 入力 `text` に合わせて候補を出し直す。親が変わったときだけ列挙を投げ直す。
    ///
    /// スキームの打ちかけ（#1493）を先に見る。`sftp:/` は `split_input` では `/` で分かれて
    /// しまい、子フォルダーの親として扱われる（補完しない親なので何も出ない）ため。
    fn update_path_completion(state: &mut WindowState, text: &str) {
        if Self::show_scheme_candidates(state, text) {
            return;
        }
        let Some((parent_text, partial)) = split_input(text) else {
            Self::cancel_path_completion(state);
            return;
        };
        if let Some(completion) = state.ui.ui_components.path_completion.as_ref()
            && !matches!(completion.listing, PathListing::Schemes)
            && completion.parent_text == parent_text
        {
            // 同じ親への打鍵。取得済みなら絞り直すだけ、取得中なら到着時に今の入力で絞る。
            if matches!(completion.listing, PathListing::Ready(_)) {
                Self::show_path_candidates(state, partial);
            }
            return;
        }
        Self::cancel_path_completion(state);
        let Some(job_id) =
            request_completion_listing(state, parent_text, ExpansionTarget::PathCompletion, true)
        else {
            return;
        };
        state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: parent_text.to_string(),
            listing: PathListing::Pending(job_id),
            shown: Vec::new(),
        });
    }

    /// 親の列挙が終わったとき（`ExpansionTarget::PathCompletion` 宛の完了通知）。
    ///
    /// 投入した要求か（`job_id`）・まだパス編集中か・今の入力の親が同じ綴りか、を確かめてから
    /// 候補を出す。取得中に打ち進めた分は、届いた時点の入力で絞る。
    pub fn on_path_completion_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        if !matches!(completion.listing, PathListing::Pending(id) if id == job_id) {
            return;
        }
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            Self::cancel_path_completion(state);
            return;
        }
        completion.listing = PathListing::Ready(folder_names(result));
        let parent_text = completion.parent_text.clone();
        let text = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        match split_input(&text) {
            Some((parent, partial)) if parent == parent_text => {
                Self::show_path_candidates(state, partial);
            }
            _ => Self::cancel_path_completion(state),
        }
    }

    /// 取得済みの子を `partial` で絞ってドロップダウンへ並べる。0 件なら候補を閉じる。
    fn show_path_candidates(state: &mut WindowState, partial: &str) {
        let Some(completion) = state.ui.ui_components.path_completion.as_ref() else {
            return;
        };
        let PathListing::Ready(names) = &completion.listing else {
            return;
        };
        let parent_text = &completion.parent_text;
        let rows = rank(names, partial, CANDIDATE_LIMIT)
            .iter()
            .map(|name| CompletionRow {
                row: candidate_text(parent_text, name),
                accept: accept_text(parent_text, name),
            })
            .collect();
        Self::present_rows(state, rows);
    }

    /// 入力がスキームの打ちかけなら、合うスキームを説明付きで並べて `true`（#1493）。
    /// 対象でない入力なら何もせず `false`（呼び出し側がサブフォルダー補完へ進む）。
    fn show_scheme_candidates(state: &mut WindowState, text: &str) -> bool {
        let schemes = scheme_candidates(text);
        if schemes.is_empty() {
            return false;
        }
        let already = state
            .ui
            .ui_components
            .path_completion
            .as_ref()
            .is_some_and(|c| matches!(c.listing, PathListing::Schemes));
        if !already {
            // 取得中のサブフォルダーの列挙があれば取り消してから差し替える。
            Self::cancel_path_completion(state);
            state.ui.ui_components.path_completion = Some(PathCompletionState {
                parent_text: String::new(),
                listing: PathListing::Schemes,
                shown: Vec::new(),
            });
        }
        let rows = schemes
            .into_iter()
            .map(|scheme| CompletionRow {
                row: scheme_completion::row_label(scheme),
                accept: scheme_completion::accept_text(scheme),
            })
            .collect();
        Self::present_rows(state, rows);
        true
    }

    /// 候補 `rows` をドロップダウンへ並べて開く。0 件なら候補を閉じる。
    fn present_rows(state: &mut WindowState, rows: Vec<CompletionRow>) {
        if rows.is_empty() {
            Self::hide_path_candidates(state);
            return;
        }
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        completion.shown = rows;
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.clear_items();
        for row in &completion.shown {
            ab.add_plain_item(&row.row);
        }
        ab.show_dropdown_keeping_text();
    }

    /// 候補を閉じ、ドロップダウンの中身を履歴・登録フォルダーへ戻す。取得済みの一覧は残す
    /// （続けて打てばまた絞って出す）。
    fn hide_path_candidates(state: &mut WindowState) {
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        if completion.shown.is_empty() {
            return;
        }
        // 状態を先に畳んでから COMBOBOX を触る。閉じる操作が通知を同期に返してきても、
        // 受け側は「候補なし」を見る。
        completion.shown.clear();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.close_dropdown();
        }
        Self::rebuild_history_items(state);
    }

    /// 補完を丸ごと捨てる（取得中の列挙も取り消す）。`Edit` を抜けるとき・親が変わったとき。
    pub(super) fn cancel_path_completion(state: &mut WindowState) {
        Self::hide_path_candidates(state);
        if let Some(PathCompletionState {
            listing: PathListing::Pending(job_id),
            ..
        }) = state.ui.ui_components.path_completion.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(job_id);
        }
    }

    /// ドロップダウンに補完の候補が並んでいるか（開閉は問わない）。
    pub fn path_candidates_shown(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Edit
            && state
                .ui
                .ui_components
                .path_completion
                .as_ref()
                .is_some_and(|completion| !completion.shown.is_empty())
    }

    /// 補完の候補が**開いて見えている**か。`↑` / `↓` / `Tab` / `Esc` の意味が変わる条件。
    ///
    /// 候補が並んでいても、利用者が `F4` 等で閉じていれば従来のキーの意味に戻す。
    pub fn path_completion_open(state: &WindowState) -> bool {
        Self::path_candidates_shown(state)
            && state
                .ui
                .ui_components
                .address_bar
                .as_ref()
                .is_some_and(|ab| ab.is_dropdown_open())
    }

    /// 候補を確定する（`Tab`・候補のクリック）。矢印で選んだ候補、無ければ先頭を採る。
    /// フォルダーなら末尾へ区切りを足して次の階層の補完へ続け、スキームなら `sftp://` を書いて
    /// ホスト名の入力へ移る。確定するものが無ければ `false`。
    ///
    /// 「選んだ候補」は **EDIT の文字列がその行と一致しているとき**だけ採る。COMBOBOX は開いた
    /// 拍子に前方一致の行を勝手に選ぶので、選択行だけを見ると打っていない候補で確定する。
    pub fn accept_path_completion(state: &mut WindowState) -> bool {
        if !Self::path_candidates_shown(state) {
            return false;
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return false;
        };
        let Some(completion) = state.ui.ui_components.path_completion.as_ref() else {
            return false;
        };
        let text = ab.get_path();
        let chosen = ab
            .get_cur_sel()
            .and_then(|i| completion.shown.get(i))
            .filter(|row| row.row == text)
            .or_else(|| completion.shown.first());
        let Some(next) = chosen.map(|row| row.accept.clone()) else {
            return false;
        };
        Self::commit_completion(state, next);
        true
    }

    /// パス編集の `Enter` で、EDIT に写った**スキームの行**を確定する（#1493）。確定したら `true`
    /// （呼び出し側はナビゲートしない）。
    ///
    /// スキームの行は EDIT へ写ると `sftp://  —  説明` で、そのまま開けば必ず失敗する。判定は
    /// **EDIT の文字列だけ**で行い、候補が今並んでいるかは見ない——矢印で選んでから `Esc` で
    /// 候補だけを閉じても、COMBOBOX は写った行を EDIT に残すため。行と一致しない入力（`c` と
    /// 打っただけ等）は従来どおりナビゲートへ流す——`c` が `C:\` へ行くドライブレター補完を
    /// 候補が奪わない。フォルダーの行は写った文字列がそのまま開けるパスなので扱わない。
    pub fn accept_scheme_on_enter(state: &mut WindowState) -> bool {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return false;
        }
        let Some(next) = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| scheme_completion::accept_for_row(&ab.get_path()))
        else {
            return false;
        };
        Self::commit_completion(state, next);
        true
    }

    /// 確定した文字列 `next` を EDIT へ書き、続きの補完を始める。
    fn commit_completion(state: &mut WindowState, next: String) {
        Self::hide_path_candidates(state);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path(&next);
            ab.set_caret_to_end();
        }
        // `set_path` は打鍵として扱われないので、次の階層の補完はここから直に始める。
        Self::update_path_completion(state, &next);
    }

    /// 候補が開いていれば閉じる（`Esc`）。閉じたら `true`（パス編集は続ける）。
    pub fn dismiss_path_completion_popup(state: &mut WindowState) -> bool {
        if !Self::path_completion_open(state) {
            return false;
        }
        Self::hide_path_candidates(state);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockAddressBar;
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn edit_state() -> (WindowState, MockAddressBar) {
        let mut state = create_test_state();
        let ab = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(ab.clone()));
        state.ui.ui_components.omnibar_mode = OmnibarMode::Edit;
        // 列挙ジョブの投入先。完了通知は既定の no-op へ行くので、テストは
        // `on_path_completion_ready` を自分で呼んで到着を模す。
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, ab)
    }

    fn pending_job(state: &WindowState) -> Option<JobId> {
        match state.ui.ui_components.path_completion.as_ref()?.listing {
            PathListing::Pending(id) => Some(id),
            PathListing::Ready(_) | PathListing::Schemes => None,
        }
    }

    /// 打鍵を模す：EDIT を書き換えて `CBN_EDITCHANGE` を届ける。
    fn type_text(state: &mut WindowState, ab: &MockAddressBar, text: &str) {
        ab.type_text(text);
        OmnibarController::on_edit_query_changed(state);
    }

    /// 取得中の列挙を `names` で完了させる。
    fn complete(state: &mut WindowState, names: &[&str]) {
        let job = pending_job(state).expect("列挙中のはず");
        OmnibarController::on_path_completion_ready(
            state,
            job,
            Ok(names.iter().map(|n| dir(n)).collect()),
        );
    }

    #[test]
    fn typing_a_segment_requests_children_of_the_parent_once() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let first = pending_job(&state).expect("親 C:\\ を列挙するはず");
        // 同じ親への 2 打目は列挙し直さない。
        type_text(&mut state, &ab, r"C:\Wi");
        assert_eq!(pending_job(&state), Some(first));

        complete(&mut state, &["Windows", "Users", "Program Files"]);
        assert_eq!(ab.items(), vec![r"C:\Windows".to_string()]);
        assert!(ab.dropdown_open());
        assert_eq!(*ab.keeping_text_shows.lock().unwrap(), 1);

        // 取得済みの親への打鍵は一覧を絞り直すだけ。
        type_text(&mut state, &ab, r"C:\U");
        assert_eq!(ab.items(), vec![r"C:\Users".to_string()]);
    }

    /// 列挙に混ざる `..` / `.` は候補にしない（実機で `C:\Windows\..` が並んだ）。
    #[test]
    fn dot_entries_are_not_candidates() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Windows\");
        complete(&mut state, &["..", ".", "System32"]);
        assert_eq!(ab.items(), vec![r"C:\Windows\System32".to_string()]);
    }

    #[test]
    fn a_stale_completion_is_dropped() {
        // 1) 親が変わった後に古い親の結果が届く。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let old = pending_job(&state).unwrap();
        type_text(&mut state, &ab, r"D:\x");
        OmnibarController::on_path_completion_ready(&mut state, old, Ok(vec![dir("Windows")]));
        assert!(ab.items().is_empty(), "古い親の候補を出さない");
        assert!(pending_job(&state).is_some(), "新しい親の要求は生きている");

        // 2) 届く前にパス編集を抜けた。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let job = pending_job(&state).unwrap();
        OmnibarController::deactivate_edit(&mut state, HWND::default());
        OmnibarController::on_path_completion_ready(&mut state, job, Ok(vec![dir("Windows")]));
        assert!(state.ui.ui_components.path_completion.is_none());
        assert!(!ab.dropdown_open());
    }

    #[test]
    fn programmatic_set_path_does_not_start_completion() {
        let (mut state, ab) = edit_state();
        // 履歴・登録フォルダーの循環は `set_path` で書く。
        if let Some(bar) = state.ui.ui_components.address_bar.as_ref() {
            bar.set_path(r"C:\Users\");
        }
        OmnibarController::on_edit_query_changed(&mut state);
        assert!(state.ui.ui_components.path_completion.is_none());
        let _ = ab;
    }

    #[test]
    fn leaving_edit_restores_history_items_and_cancels_the_job() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        assert_eq!(ab.items(), vec![r"C:\Windows".to_string()]);

        OmnibarController::deactivate_edit(&mut state, HWND::default());
        assert!(state.ui.ui_components.path_completion.is_none());
        assert!(!ab.dropdown_open());
        assert!(
            !ab.items().contains(&r"C:\Windows".to_string()),
            "候補を残さず履歴へ戻す"
        );
    }

    #[test]
    fn tab_accepts_the_selected_else_first_candidate_and_continues() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["Program Files", "ProgramData"]);
        assert_eq!(ab.items().len(), 2);

        // 矢印で 2 行目を選んでいれば、それを採る。
        ab.select_item(1);
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), r"C:\ProgramData\");
        // 次の階層（C:\ProgramData\）の列挙へ続く。
        assert_eq!(
            state
                .ui
                .ui_components
                .path_completion
                .as_ref()
                .map(|c| c.parent_text.as_str()),
            Some(r"C:\ProgramData\")
        );
        assert!(pending_job(&state).is_some());

        // 選択行と EDIT が食い違う（開いた拍子の自動選択）なら先頭を採る。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["Program Files", "ProgramData"]);
        ab.select_item(1);
        ab.type_text(r"C:\Pro");
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), r"C:\Program Files\");
    }

    #[test]
    fn a_failed_listing_shows_nothing_and_is_not_retried_per_keystroke() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let job = pending_job(&state).unwrap();
        OmnibarController::on_path_completion_ready(
            &mut state,
            job,
            Err(AppError::PermissionDenied("x".into())),
        );
        assert!(ab.items().is_empty());
        assert!(!ab.dropdown_open());
        type_text(&mut state, &ab, r"C:\Wi");
        assert!(pending_job(&state).is_none(), "同じ親を列挙し直さない");
    }

    #[test]
    fn esc_closes_only_the_candidates() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        assert!(OmnibarController::path_completion_open(&state));

        assert!(OmnibarController::dismiss_path_completion_popup(&mut state));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);
        assert!(!ab.dropdown_open());
        // もう開いていないので 2 回目は素通し（従来の Esc へ）。
        assert!(!OmnibarController::dismiss_path_completion_popup(
            &mut state
        ));
    }

    #[test]
    fn uncompletable_parents_request_nothing() {
        let (mut state, ab) = edit_state();
        for text in ["foo", r"rel\x", r"\\server\", "gdrive://root/x"] {
            type_text(&mut state, &ab, text);
            assert!(state.ui.ui_components.path_completion.is_none(), "{text}");
        }
    }

    /// 確定（`set_path`）の後、打鍵で**確定直後と同じ文字列へ戻った**ときも打鍵として追従する。
    /// 控えを残し続ける照合だと、`C:\ProgramData\` → `zz`（一致なしで候補が閉じる）→ Backspace
    /// の戻りを書き換えと誤認して、候補が閉じたまま戻らない。
    #[test]
    fn typing_back_to_the_accepted_text_is_still_a_user_edit() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["ProgramData"]);
        assert!(OmnibarController::accept_path_completion(&mut state));
        complete(&mut state, &["Microsoft", "Package Cache"]);
        assert_eq!(ab.items().len(), 2);

        // 一致なしで候補が閉じる（開き直さないので、確定時の控えが上書きされずに残る経路）。
        type_text(&mut state, &ab, r"C:\ProgramData\zz");
        assert!(!ab.dropdown_open());
        type_text(&mut state, &ab, r"C:\ProgramData\");
        assert_eq!(ab.items().len(), 2, "Backspace で戻れば全件に戻る");
    }

    /// 候補が開いている間の `Esc` は、モードを畳む（`fold_current_mode`）より**先に**候補だけを
    /// 閉じる。順序が逆だと 1 回目の `Esc` でパス編集ごと終わる。
    #[test]
    fn esc_is_routed_to_the_candidates_before_the_mode() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);
        assert!(!ab.dropdown_open());

        // 対照: 候補が閉じていれば同じ `Esc` でパンくずへ戻る。
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
    }

    /// 候補が開いている間の `Tab` は確定、`Shift+Tab` は確定しない（従来の逆回り巡回）。
    #[test]
    fn tab_accepts_but_shift_tab_does_not() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_TAB.0, true);
        assert_eq!(ab.path(), r"C:\W", "Shift+Tab は候補を確定しない");

        type_text(&mut state, &ab, r"C:\Wi");
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_TAB.0, false);
        assert_eq!(ab.path(), r"C:\Windows\");
    }

    // ===== スキームの入力補助（#1493）=====

    fn scheme_rows(ab: &MockAddressBar) -> Vec<String> {
        ab.items()
            .iter()
            .map(|row| row.split("://").next().unwrap_or_default().to_string())
            .collect()
    }

    #[test]
    fn typing_a_scheme_prefix_shows_scheme_rows_without_listing() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        assert_eq!(
            scheme_rows(&ab),
            ["sftp", "s3", "s3http", "seafile", "seafilehttp"]
        );
        assert!(ab.dropdown_open());
        assert!(pending_job(&state).is_none(), "表から出すので列挙しない");
        assert!(
            ab.items().iter().all(|row| row.contains("  —  ")),
            "説明付きの行: {:?}",
            ab.items()
        );

        // 空欄は全スキーム。
        type_text(&mut state, &ab, "");
        assert_eq!(
            scheme_rows(&ab).len(),
            crate::domain::virtual_path::REMOTE_SCHEMES.len()
        );

        // 合わなくなれば閉じて履歴へ戻す。
        type_text(&mut state, &ab, "sx");
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
    }

    /// `Tab`（とクリック）はスキームの行でも確定で、EDIT には説明の付かない `sftp://` を書く。
    #[test]
    fn tab_inserts_the_scheme_prefix_and_keeps_editing() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.select_item(1);
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), "ftps://");
        assert_eq!(
            ab.selection(),
            (7, 7),
            "キャレットは末尾（続けてホスト名を打つ）"
        );
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);

        // 何も選んでいなければ先頭。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "web");
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), "webdav://");
    }

    /// 矢印で選んだスキームの行（EDIT が `ftps://  —  説明` になっている）の `Enter` は
    /// 移動せず確定する。打っただけの文字列の `Enter` は従来どおり移動へ流す。
    #[test]
    fn enter_accepts_only_a_selected_scheme_row() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.select_item(1);
        assert!(OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), "ftps://");

        // 対照: 打った `f` のまま（行と一致しない）は確定しない＝ナビゲートへ流れる。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        assert!(ab.dropdown_open());
        assert!(!OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), "f");
    }

    /// キー経路（`handle_navigation`）を通した `Enter`。矢印で選んだ行は `Esc` で候補を閉じても
    /// EDIT に写ったまま残る（本物の COMBOBOX は戻さない）ので、その `Enter` でも移動しない。
    #[test]
    fn enter_after_esc_on_a_selected_scheme_row_does_not_navigate() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};

        let in_flight = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        };

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        ab.select_item(0);
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert!(!ab.dropdown_open(), "Esc で候補だけ閉じる");
        assert!(ab.path().starts_with("sftp://  —  "), "{}", ab.path());

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_RETURN.0, false);
        assert_eq!(ab.path(), "sftp://");
        assert!(!in_flight(&state), "写った行へナビゲートしてはいけない");
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);

        // 対照: スキームの候補が並んでいても、EDIT が行でなければ従来どおり移動する
        // （上の assert が空振りしていない）。
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.type_text(r"C:\Windows");
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_RETURN.0, false);
        assert!(in_flight(&state));
    }

    /// フォルダーの行は写った文字列がそのまま開けるパスなので、`Enter` を横取りしない。
    #[test]
    fn enter_does_not_hijack_folder_rows() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        ab.select_item(0);
        assert!(!OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), r"C:\Windows");
    }

    /// スキームの候補とサブフォルダー補完は互いに入れ替わる。取得中の列挙は取り消す。
    #[test]
    fn scheme_and_folder_completion_switch_cleanly() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        type_text(&mut state, &ab, r"C:\W");
        assert!(pending_job(&state).is_some(), "フォルダーの列挙へ移る");
        assert!(!ab.dropdown_open(), "スキームの行を残さない");

        type_text(&mut state, &ab, "d");
        assert!(pending_job(&state).is_none(), "列挙を捨ててスキームへ");
        assert_eq!(scheme_rows(&ab), ["davs"]);

        // `d:`（ドライブレターの打ちかけ）では出さない。
        type_text(&mut state, &ab, "d:");
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
    }

    /// 候補を並べている間のリスト選択（`CBN_SELCHANGE`）は候補を選んだだけで、履歴の移動へ
    /// 落とさない。
    #[test]
    fn selecting_a_candidate_does_not_navigate() {
        use crate::presentation::command_handler::control::ControlEventHandler;
        use windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE;

        let (mut state, ab) = edit_state();
        // 抑止が外れたときに実際に動く先を用意する（無いと「移動しない」を測れない）。
        ab.select_history(r"C:\other_dir");
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        let selchange = |state: &mut WindowState| {
            ControlEventHandler::handle(
                HWND::default(),
                state,
                crate::presentation::constants::id::ADDRESS_BAR as u32,
                CBN_SELCHANGE,
            );
        };
        selchange(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "候補の選択で移動してはいけない"
        );

        // 対照: 候補を閉じれば同じ通知で履歴へ移動する（上の assert が空振りしていない）。
        OmnibarController::dismiss_path_completion_popup(&mut state);
        selchange(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }
}
