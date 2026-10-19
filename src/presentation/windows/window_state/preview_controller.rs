//! プレビューペインの制御（#795 Phase B）。
//!
//! 選択ファイル → 非同期プレビュー生成（[`crate::application::preview`]）→ ホスト描画
//! （[`crate::presentation::components::preview_host::PreviewHost`]）を仲介する。選択が変わるたびに
//! 世代を進めて旧ジョブをキャンセルし、遅延到着した結果を破棄する（サムネイルの
//! `ViewportRolesUpdater` と同じ陳腐化戦略を単一ターゲット向けに簡約したもの）。
//!
//! 表示面は右ドッキングペイン。幅/ON-OFF は `WindowConfig` へ永続化し（#796）、単一ファイル選択時は
//! 内容プレビューの下に詳細情報（名前/種類/サイズ/更新日時/属性）を併記する。複数マーク・非選択は
//! ダイジェスト/フォルダー情報を表示する。
//!
//! ## 表示面は右ペインだけ（#1531）
//!
//! かつては Quick Look ポップアップ（#40）という第 2 の器があり、開いている間はそちらへ描いて右ペインを
//! 休止させていた（[`PreviewContent`] は画像の DIB ハンドルや IPreviewHandler の一時ディレクトリ
//! guard を所有していて複製できず、2 面へ同時に配れないため）。**器が 2 つあっても内容の生成元は
//! ここ 1 つだけで、差は器だけだった**ので、#1531 で右ペインへ一本化した。描画先の切り替え・休止の
//! 断り・復帰処理はまとめて無くなり、生成した内容の宛先は
//! `ui_components.preview_host` 一択になっている。
//!
//! ## 器は 2 つ、ホストは 1 つ（#1443）
//!
//! 右ドックのほかにフローティングの別窓（[`floating`]）で出せる。#40 と違い**ホストは増やさず**、
//! 同じ `preview_host` を `SetParent` で別窓へ付け替える。宛先は `preview_host` 一択のままで、
//! 内容の生成経路（[`Self::show_file`] 以下）はどちらの器へ描いているかを知らない。

mod floating;

use crate::application::preview::{
    self, DecodeOptions, MetaReason, PreviewRequest, PreviewResult, PreviewText,
    TEXT_PREVIEW_FULL_LIMIT_BYTES, TEXT_PREVIEW_LIMIT_BYTES, TextEncoding,
};
use crate::domain::FileType;
use crate::domain::config::SidePaneTab;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::preview_host::{
    ImageOp, InfoTag, InfoTagSection, InfoView, PreviewColors, PreviewContent, PreviewDetails,
    PreviewHost,
};
use crate::presentation::utils::{SelectionSummary, format_size};
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::layout_state::{
    InfoKey, InfoShape, InfoShown, PreviewShown, PreviewTextSource,
};
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use windows::Win32::Foundation::HWND;

/// 砂時計カーソルを出し、落ちるときに元へ戻す guard（#2002）。
///
/// UI スレッドを数百 ms 塞ぐ区間（全文を読み込んだ本文の `SetWindowTextW`）で使う。**塞いで
/// いる間は `WM_SETCURSOR` が処理されない**ので、その区間だけカーソルの見た目が残る——逆に
/// 言えば、塞がない区間でこれを使ってもマウスが動いた瞬間に消える。
///
/// `SetCursor(None)` はカーソルを消してしまうので、取れなかったハンドルは渡さない
/// （`menu_builder` と同じ扱い）。
struct WaitCursor {
    previous: Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR>,
}

impl WaitCursor {
    fn show() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{IDC_WAIT, LoadCursorW, SetCursor};
        // SAFETY: システムカーソルの読み込みと設定だけ。UI スレッドから呼ぶ。
        let previous = unsafe {
            LoadCursorW(None, IDC_WAIT)
                .ok()
                .map(|wait| SetCursor(Some(wait)))
                // 直前のカーソルが無い（誰も設定していない）ときは null が返る。
                .filter(|prev| !prev.is_invalid())
        };
        Self { previous }
    }
}

impl Drop for WaitCursor {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW, SetCursor};
        // SAFETY: `show` と同じ。
        unsafe {
            // 直前のカーソルが取れていなければ矢印へ戻す（砂時計のまま残さない）。
            let restore = self.previous.or_else(|| LoadCursorW(None, IDC_ARROW).ok());
            if let Some(cursor) = restore {
                SetCursor(Some(cursor));
            }
        }
    }
}

/// サイドペインを開閉するコマンド（#1507）。`F3` は [`Preview`](Self::Preview)、
/// 詳細ペインのコマンドは [`Details`](Self::Details)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidePaneCmd {
    Preview,
    Details,
}

/// サイドペインの開閉を決める純関数（#1507）。`(開いているか, 映すタブ)` から次の
/// `(開いているか, 映すタブ)` を返す。
///
/// 規則は 1 本：**コマンドのタブをいま映して開いているなら閉じる**（タブは保つ——開き直したとき
/// 同じタブで出る）。それ以外（閉じている・別のタブを映している）はコマンドのタブで開く。
pub fn side_pane_command(visible: bool, tab: SidePaneTab, cmd: SidePaneCmd) -> (bool, SidePaneTab) {
    let cmd_tab = match cmd {
        SidePaneCmd::Preview => SidePaneTab::Preview,
        SidePaneCmd::Details => SidePaneTab::Details,
    };
    if visible && tab == cmd_tab {
        (false, tab)
    } else {
        (true, cmd_tab)
    }
}

/// 詳細タブの対象（[`PreviewController::build_info`] の入力）。
enum InfoTarget<'a> {
    /// カーソル行の 1 件。`location` は所在の表示文字列。
    Item {
        item: &'a FileItem,
        location: String,
    },
    /// マーク 2 件以上（ステータスバーと同じ要約）。
    Multi(SelectionSummary),
    /// 何も選んでいない／`..`。現在のフォルダー。
    Folder { name: String, location: String },
}

pub struct PreviewController;

impl PreviewController {
    /// プレビューペインの表示/非表示をトグルする（`IDM_VIEW_PREVIEW`）。
    ///
    /// ON にすると（未生成なら）ホストを生成し、レイアウトし直して現在の選択で初回生成を投入する。
    /// OFF にすると in-flight ジョブをキャンセルし、レイアウトでホストを隠す。詳細タブを映して
    /// いるときは閉じずにプレビュータブへ切り替える（[`side_pane_command`]）。
    pub fn toggle(state: &mut WindowState, window: HWND) {
        Self::apply_side_pane_cmd(state, window, SidePaneCmd::Preview);
    }

    /// 詳細ペインの表示/非表示をトグルする（`IDM_VIEW_INFO_PANE`, #1507）。
    pub fn toggle_info_pane(state: &mut WindowState, window: HWND) {
        Self::apply_side_pane_cmd(state, window, SidePaneCmd::Details);
    }

    /// `F3` と詳細ペインのコマンドの共通の本体。開閉と映すタブは [`side_pane_command`] が決める。
    fn apply_side_pane_cmd(state: &mut WindowState, window: HWND, cmd: SidePaneCmd) {
        let (now_on, tab) = side_pane_command(
            state.ui.layout_state.preview_visible,
            state.ui.layout_state.side_pane_tab,
            cmd,
        );
        if now_on {
            Self::show(state, window, tab);
        } else {
            Self::hide(state, window);
        }
    }

    /// サイドペインを `tab` で開く（右ドックか別窓かは `preview_floating` が決める, #1443）。
    fn show(state: &mut WindowState, window: HWND, tab: SidePaneTab) {
        state.ui.layout_state.preview_visible = true;
        Self::ensure_host(state, window);
        Self::apply_tab(state, tab);
        Self::sync_window(state, window);
        Self::relayout(state, window);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// サイドペインを閉じる。別窓で出していれば別窓も閉じる（#1443）。
    fn hide(state: &mut WindowState, window: HWND) {
        state.ui.layout_state.preview_visible = false;
        // スライドショー（#2015）は**閉じたその場で**止める。次の tick に任せると、間隔が
        // 長いときに閉じて開き直しただけで元のタイマーが生きたまま勝手に再開する（右クリックの
        // チェックも走行中のまま）。閉じたのは利用者自身なので無言。
        super::SlideshowController::stop(state, super::StopReason::Silent);
        Self::cancel_in_flight(state);
        // 詳細タブのメタデータ読み取りも同様（#1507）。
        Self::cancel_info(state);
        // 生成中に閉じるとジョブは捨てられ、ホストには「読み込み中」が残ったままになる。
        // 閉じているあいだ「何を出しているか」は主張できないので同一性も落とす（#1569）。
        // 残すと、開き直したときに同じ対象として弾かれて投入し直されず、選択が動くまで
        // 「読み込み中」のまま固まる。
        state.ui.layout_state.preview_shown = None;
        // 詳細タブの同一性も落とす（開き直したとき、同じ対象として弾かれないように）。
        state.ui.layout_state.info_shown = None;
        // 派生キャッシュを手放す（検索の照合表 #2002 と、回転した画像の DIB #1488）。
        // **閉じるのは `set_content` を通らない**ので、ここで落とさないと `Esc` を押さずに
        // `F3` で閉じた場合に残り続ける（8MiB の本文なら表が 64MB、回転した画像は元画像と
        // 同じ大きさ）。次に開いて内容が入るまで解放されない。
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.release_derived_caches();
        }
        Self::sync_window(state, window);
        Self::relayout(state, window);
    }

    /// タブ帯のクリック（`AppMessage::InfoPaneAction`, #1507）。開いているときだけ、違うタブへ
    /// 切り替えて現在の選択で出し直す。
    pub fn select_tab(state: &mut WindowState, window: HWND, tab: SidePaneTab) {
        if !Self::is_active(state) || state.ui.layout_state.side_pane_tab == tab {
            return;
        }
        Self::ensure_host(state, window);
        Self::apply_tab(state, tab);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// 開いているサイドペインのタブを入れ替える（`IDM_VIEW_SWITCH_SIDE_PANE_TAB`, #2611）。
    /// 開閉はしない——閉じていれば [`select_tab`](Self::select_tab) が何もしない。
    pub fn switch_tab(state: &mut WindowState, window: HWND) {
        let other = match state.ui.layout_state.side_pane_tab {
            SidePaneTab::Details => SidePaneTab::Preview,
            SidePaneTab::Preview => SidePaneTab::Details,
        };
        Self::select_tab(state, window, other);
    }

    /// 映すタブを切り替える（状態とホストの両方）。出し直し（`update_for_selection`）は呼び出し側。
    ///
    /// - **詳細へ**: プレビューのジョブを取り消し（世代も進めて遅延結果を捨てる）、スライドショーを
    ///   止め、ホストが抱えていた内容（IPreviewHandler の holder・本文の EDIT・検索バー・画像）を
    ///   手放す——詳細に重ねて残らないように。`set_content` が旧ハンドラーを `Unload` し、検索を
    ///   閉じ、EDIT を隠す。
    /// - **プレビューへ**: 同一性を落として、同じファイルでも出し直させる（詳細の間はジョブを
    ///   投入していないので、残していると「同じ対象」として弾かれて空のまま固まる）。
    pub(crate) fn apply_tab(state: &mut WindowState, tab: SidePaneTab) {
        state.ui.layout_state.side_pane_tab = tab;
        state.ui.layout_state.preview_shown = None;
        // 詳細の組み直しを強制する（開き直し・タブの切替でホストの中身が消えているため）。
        state.ui.layout_state.info_shown = None;
        match tab {
            SidePaneTab::Details => {
                super::SlideshowController::stop(state, super::StopReason::Silent);
                Self::invalidate(state);
                // 除外で預けた要求は、詳細の間に読み込ませない。
                state.ui.layout_state.preview_deferred = None;
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.set_details(None);
                    host.set_content(PreviewContent::Message(String::new()));
                    host.release_derived_caches();
                    host.set_tab(SidePaneTab::Details);
                }
            }
            SidePaneTab::Preview => {
                // 詳細を離れるので、メタデータの読み取りを取り消し、世代を進めて遅延結果を捨てる（#1507）。
                Self::cancel_info(state);
                state.ui.layout_state.info_metadata = None;
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.set_info(None);
                    host.set_tab(SidePaneTab::Preview);
                }
                state.ui.layout_state.info_view = None;
            }
        }
    }

    /// ロケール切替（#1667）で、タブ見出しと詳細の行を載せ直す。どちらも文字列を**置いてくる**
    /// 方式なので、放っておくと旧言語が残る。
    pub fn reapply_locale(state: &mut WindowState) {
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_tab_labels(
                crate::fl!("info-tab-details"),
                crate::fl!("info-tab-preview"),
            );
        }
        Self::refresh_info(state);
    }

    /// プレビュー送り（#1408）・スライドショー（#2015）の着地点で呼ぶ。カーソル行を出し、
    /// カーソルがその行に居るあいだはマークが 2 件以上あってもダイジェストへ戻さない（#2430）。
    ///
    /// 送りは「カーソルだけを動かし、チェック集合は触らない」ので、マーク基準のダイジェストの
    /// ままだと送っても表示が変わらず、スライドショーは見えないまま末尾まで進んで終わる。
    /// 印（`preview_advanced_to`）を状態に置くのは、送りの後に遅れて届く
    /// `ILVN_COMMAND_TARGET_CHANGED` が通常の [`update_for_selection`](Self::update_for_selection)
    /// を呼んでも着地行を保つため。
    pub fn follow_cursor(state: &mut WindowState, pane_index: usize) {
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let view_id = tab.view_id;
        state.ui.layout_state.preview_advanced_to = tab
            .list_view
            .as_ref()
            .and_then(|lv| {
                lv.get_focused_item_index()
                    .and_then(|index| lv.item_at(index as usize))
            })
            .map(|it| (view_id, it.path));
        Self::update_for_selection(state, pane_index);
    }

    /// 選択・一覧が変わったときに呼ぶ。プレビュー表示中なら選択状態に応じて表示を切り替える（#796）:
    /// - 2 件以上マーク（チェック）→ 「N 個選択・合計サイズ」ダイジェスト。
    /// - マーク 0〜1 件でカーソルがファイル → 内容プレビュー（非同期）＋詳細情報（同期）。
    /// - カーソルがフォルダー/対象なし → フォルダー情報（アイコン＋名前＋項目数）。
    ///
    /// ## ダイジェストはステータスバーと同じ要約から作る（#2430）
    ///
    /// 件数と合計サイズは [`selection_summary`] をそのまま使う。ステータスバーの「N 個選択」と
    /// 同じ値（マークがあればマーク、無ければカーソル行。`..` は数えない＝操作の対象と同じ集合,
    /// #2424）なので、両者の基準が割れない。以前はハイライト選択（`get_selected_item_indices`）を
    /// 集めており、ハイライトは実質カーソル行 1 件なので、何行マークしてもダイジェストにならな
    /// かった。要約は実ビューでマークの世代ごとにキャッシュされ、カーソル移動のたびに呼んでも
    /// 一覧の総件数を走査しない。
    ///
    /// マークが 1 件のときはダイジェストにせず**カーソル行**を出す。マーク行に固定すると、1 件
    /// マークした後はカーソルを動かしてもプレビューが追随しなくなる。
    ///
    /// **モック越しのテストはハイライトとマークを区別できない**（`MockListView` の
    /// `get_selected_item_indices` はチェック集合を返す）。テストは `selection_summary` を読んだこと
    /// で集合の出どころを固定している。
    ///
    /// 例外は**プレビュー送り・スライドショーの着地行**で、カーソルがそこに居るあいだはマークが
    /// 残っていてもその行を出す（[`follow_cursor`](Self::follow_cursor)）。
    ///
    /// [`selection_summary`]: crate::presentation::components::specs::ListViewOperation::selection_summary
    ///
    /// ## 呼び出し元は 2 系統ある（#1569）
    ///
    /// 1. **選択の移動**: `ILVN_COMMAND_TARGET_CHANGED` / `ILVN_GOT_FOCUS`。
    /// 2. **一覧の差し替え**: フォルダー移動の確定点（`DirectoryListingController`）。
    ///
    /// 2 が要るのは、1 の通知が `CommandTargetSummary` の**差分**でしか飛ばず、その要約が
    /// 表示 index しか持たない＝**どの一覧を見ているかを持たない**ため。`IDM_NAV_UP` のように
    /// 移動前後でカーソル index が一致すると要約が変わらず、通知が 1 度も飛ばないまま
    /// **移動前のファイルのプレビューが残る**（#1569。実機で 2/2 回再現）。
    ///
    /// 入口が 2 つになるので、**出すものが変わったときだけ描き直す**
    /// （[`PreviewShown`] の比較）。同じ対象への再列挙（F5 / ファイル監視）でジョブを投げ直さない
    /// ため、「読み込み中」が挟まらず、文字コードの手動指定（#1361）も生き残る。
    pub fn update_for_selection(state: &mut WindowState, pane_index: usize) {
        if !Self::is_active(state) {
            return;
        }
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }
        // 詳細タブ（#1507）ではプレビューを作らない。**ジョブを投入する経路はこの先にしか無い**
        // ので、ここ 1 か所で分岐すれば全ての呼び出し元（選択移動・フォルダー移動・再列挙・
        // パスワード入力後）が詳細へ流れる。詳細は一覧が持つ値だけで組む（I/O 無し）。同じものを
        // 出しているなら `show_info` が（`InfoShown` の比較で）何もしない。
        if state.ui.layout_state.side_pane_tab == SidePaneTab::Details {
            Self::show_info(state, pane_index);
            return;
        }

        // 操作対象の要約とフォーカスを確定する（詳細タブと共通。送りの着地行の扱いもここ）。
        let (summary, focused) = Self::selection_target(state, pane_index);

        // いま出すべきものを 1 値に確定し、直前に出したものと同じなら何もしない（#1569）。
        let shown = Self::desired_content(state, pane_index, summary, focused.as_ref());
        if state.ui.layout_state.preview_shown.as_ref() == Some(&shown) {
            return;
        }
        state.ui.layout_state.preview_shown = Some(shown);
        // 出すものが変わった＝スライドショーの間隔をここから数え直す（#2015）。手動送り・矢印・
        // 越境の着地のどれもここを通る。
        super::SlideshowController::on_preview_changed(state);

        // 2 件以上マーク → ダイジェスト。旧要求は無効化して遅延結果の混入を防ぐ。
        if summary.count >= 2 {
            Self::invalidate(state);
            Self::show_multi_digest(state, summary);
            return;
        }

        // マーク 0〜1 件はフォーカス項目を対象にする。
        match focused {
            // 単一ファイル: 内容＋詳細を表示する。
            Some(item) if !item.file_type.is_dir() => {
                Self::show_file(state, pane_index, item);
            }
            // フォルダー or 対象なし → フォルダー情報。旧要求を無効化してから差し替える
            // （直前ファイルのジョブ完了で古い内容に上書きされるのを防ぐ）。
            other => {
                Self::invalidate(state);
                Self::show_folder_info(state, pane_index, other);
            }
        }
    }

    /// この選択状態で出すべき内容の同一性（#1569）。分岐は `update_for_selection` の描画側と
    /// **同じ順序**でなぞる（2 件以上マーク → 単一ファイル → フォルダー/対象なし）。
    fn desired_content(
        state: &WindowState,
        pane_index: usize,
        summary: SelectionSummary,
        focused: Option<&FileItem>,
    ) -> PreviewShown {
        if summary.count >= 2 {
            return PreviewShown::Multi {
                count: summary.count,
                total_size: summary.size,
            };
        }
        // どの一覧を見ているかも鍵に含める。項目の `path` だけでは、接続情報を持たない FS
        // （SFTP/FTP のリモート絶対パス）で別ホストの同名同サイズのファイルと衝突する。
        let pane = &state.ui.pane_manager.panes[pane_index];
        let folder_url = pane.get_current_path().to_canonical_url();
        match focused {
            Some(item) if !item.file_type.is_dir() => PreviewShown::File {
                folder_url,
                path: item.path.clone(),
                name: item.name.clone(),
                size: item.size,
                modified: item.last_modified,
                attributes: item.attributes,
            },
            Some(dir) => PreviewShown::Folder {
                folder_url,
                path: dir.path.clone(),
                name: dir.name.clone(),
                modified: dir.last_modified,
            },
            None => PreviewShown::CurrentFolder {
                url: folder_url,
                item_count: Self::current_folder_item_count(pane),
            },
        }
    }

    /// 現在フォルダーの項目数（`..` を除く）。`..` があれば必ず先頭なので、総数から先頭分だけ
    /// 差し引く（O(1)）。表示（[`show_folder_info`](Self::show_folder_info)）と同一性
    /// （[`desired_content`](Self::desired_content)）で同じ値を使うための単一ソース。
    fn current_folder_item_count(pane: &crate::presentation::components::pane::Pane) -> usize {
        pane.active_tab()
            .list_view
            .as_ref()
            .map(|lv| {
                let n = lv.get_item_count().max(0) as usize;
                let has_parent = lv
                    .item_at(0)
                    .map(|it| it.file_type == FileType::ParentDir)
                    .unwrap_or(false);
                n.saturating_sub(has_parent as usize)
            })
            .unwrap_or(0)
    }

    /// 起動時の復元（#796）。config で ON だった場合、ホストを生成してレイアウトし直し、現在の
    /// 選択で初回内容を投入する（`toggle` の ON 分岐と同手順。可視フラグは復元済み）。
    pub fn restore_after_init(state: &mut WindowState, window: HWND) {
        if !state.ui.layout_state.preview_visible {
            return;
        }
        Self::ensure_host(state, window);
        Self::sync_window(state, window);
        Self::relayout(state, window);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// 単一ファイル: 詳細情報を同期表示し、内容プレビューを非同期生成する（#795 の投入経路）。
    fn show_file(state: &mut WindowState, pane_index: usize, item: FileItem) {
        // 詳細情報は選択項目から即座に組み立てられる（UI ブロックなし）。内容とは独立に表示する。
        let details = Self::build_details(&item);
        Self::set_window_title(state, safe_title(item.name.clone()));
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(Some(details));
        }

        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let is_virtual = Self::path_is_virtual(&item.path);

        let request = PreviewRequest {
            fs,
            path: item.path.clone(),
            display_name: item.name.clone(),
            file_type: item.file_type,
            size: item.size,
            is_virtual,
            // 選択が動くたびに払う経路なので既定の上限で読む（#2002）。全文は利用者が明示的に
            // 頼んだときだけ（[`load_full_text`](Self::load_full_text)）。
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };

        // 除外パターン（#1471）に当たるなら投げずに預ける。詳細は上で出してある（一覧が持つ
        // 値だけで組むので I/O は無い）。**旧要求の無効化は投げる場合と同じく要る**——直前の
        // ファイルのジョブが後から届いて、案内文を古い本文で上書きするのを防ぐ。
        let folder = state.ui.pane_manager.panes[pane_index].get_current_path();
        if Self::holds_back(
            &state.ui.layout_state.preview_exclusion,
            folder,
            &item.path,
            &item.name,
        ) {
            Self::invalidate(state);
            state.ui.layout_state.preview_deferred = Some(request);
            Self::show_message(state, crate::fl!("preview-excluded"));
            return;
        }

        // 文字コードの手動指定（#1361）は表示対象が変わった時点で解除する——指定は「いま
        // 化けているこのファイルを読み直す」ための救済であって、以後のすべてのファイルへ
        // 効かせる設定ではない。だから初回投入は引き継ぎ無し（`None`）で投げる。
        Self::submit_preview(state, request, None);
    }

    /// `folder` に並ぶファイル（`path` / `name`）の自動読み込みを `exclusion` が止めるか（#1471）。
    ///
    /// **書庫の中は書庫ファイルの場所でも照合する。** 書庫のエントリの `path` は書庫内の相対
    /// パス（`inner/a.png`）なので、それだけだと `L:\*` のような場所のパターンに当たらない——
    /// 中のファイルを選ぶと、ドライブごと外したはずの NAS 上の書庫を開いて展開しに行く。
    /// ネストした書庫も最外の実体ファイルで照合する。
    ///
    /// **接続型 FS（SFTP / FTP / WebDAV / S3）は行の URL でも照合する（#2435）。** 行の `path` は
    /// サーバー上の絶対パス（`/home/alice/a.txt`）で接続先を含まないので、それだけだと
    /// `sftp://*@nas.local:*` のようなサーバー単位のパターンが書けない。所在はカレント（検索結果
    /// なら基点）から [`row_location_of`] で組み、照合にはアドレスバーと「パスのコピー」が見せる
    /// デコード済みの形（`address_bar_path`）を使う——正規 URL はパーセントエンコード済みで、
    /// 利用者が見たまま書いた `/写真` が当たらない。
    ///
    /// [`row_location_of`]: crate::application::navigator::row_location_of
    fn holds_back(
        exclusion: &crate::application::preview_exclusion::PreviewExclusion,
        folder: &VirtualPath,
        path: &std::path::Path,
        name: &str,
    ) -> bool {
        let base = match folder {
            VirtualPath::Search { base, .. } => base.as_ref(),
            _ => folder,
        };
        exclusion.excludes_file(path, name)
            || (folder.is_in_archive()
                && folder
                    .outermost_physical_path()
                    .is_some_and(|archive| exclusion.excludes_place(archive)))
            || (base.is_connection() && {
                let url =
                    crate::application::navigator::row_location_of(folder, path).address_bar_path();
                exclusion.excludes_place(std::path::Path::new(&url))
            })
    }

    /// 除外パターン（#1471）で止めたファイルを読み込む（`IDM_PREVIEW_LOAD_EXCLUDED`）。
    ///
    /// 預けておいた要求をそのまま投げる。止めていない（除外に当たっていない・ペインが閉じて
    /// いる）ときはトーストで返す——`Command::enabled` で塞がないのは #2002 と同じ理由で、
    /// `CommandContext` にプレビューの内部状態を持ち込まないため。
    pub fn load_excluded(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let deferred = Self::is_active(state)
            .then(|| state.ui.layout_state.preview_deferred.take())
            .flatten();
        let Some(request) = deferred else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-excluded-unavailable"
                )));
            }
            return;
        };
        Self::submit_preview(state, request, None);
    }

    /// 設定変更（`on_settings_changed`）で除外パターン（#1471）を取り込む。
    ///
    /// いま映しているファイルの判定が変わったときだけ出し直す。同一性（[`PreviewShown`]）は
    /// 除外の有無を含まないので、落とさないと「同じ対象」として弾かれ、選び直すまで古い
    /// 判定のまま（読み込まない / 読み込んだまま）残る。
    ///
    /// **判定が変わらないなら出し直さない。** 無関係なパターン（`*.iso`）を足しただけで、
    /// 文字コードの手動指定（#1361）・全文読み込み（#2002）・「このファイルを読み込む」で
    /// 開いた本文が消えるのは、利用者から見て設定と関係の無い取り消しになる。比べるのは
    /// 旧除外と新除外の**判定どうし**で、預けているかどうかではない（手で読み込んだファイルは
    /// 預けていないが、旧除外でも当たっている）。
    pub fn apply_config(state: &mut WindowState, config: &crate::domain::config::AppConfig) {
        let next = crate::application::preview_exclusion::PreviewExclusion::from_config(config);
        if next == state.ui.layout_state.preview_exclusion {
            return;
        }
        // 判定材料は**映している対象の同一性**から取る。要求（`preview_request`）は画像・PDF
        // などテキスト以外の結果が届いた時点で `forget_text_source` が消すので、それを見ると
        // 表示を終えたファイルが「ファイルを映していない」扱いになり、無関係な変更で消える。
        let layout = &state.ui.layout_state;
        let shown_file = match layout.preview_shown.as_ref() {
            Some(PreviewShown::File { path, name, .. }) => Some((path.clone(), name.clone())),
            _ => None,
        };
        let changed = match shown_file {
            Some((path, name)) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                let folder = state.ui.pane_manager.panes[pane_index].get_current_path();
                Self::holds_back(&layout.preview_exclusion, folder, &path, &name)
                    != Self::holds_back(&next, folder, &path, &name)
            }
            // ファイルを映していない（フォルダー情報・複数選択）。出し直しはジョブを投げないので
            // 判定を比べずに描き直す（フォルダーのアイコンを引くかどうかが変わりうる）。
            None => true,
        };
        state.ui.layout_state.preview_exclusion = next;
        if changed {
            state.ui.layout_state.preview_shown = None;
            Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
        }
    }

    /// プレビュー生成ジョブを投入する（#795 の投入経路の共通部）。
    ///
    /// 世代を進め、旧ジョブをキャンセルし、復号元を忘れてから投げる。**全文読み込み（#2002）も
    /// ここを通す**——選択由来の初回投入と全文の読み直しで違うのは要求が持つ上限と文字コードの
    /// 引き継ぎだけで、世代・キャンセル・「読み込み中」表示の手順は 1 つも変わらない。
    ///
    /// `pending_encoding` は結果が届いたときに戻す文字コード指定（全文読み込みだけが渡す）。
    /// **引数で受けるのは順序の事故を避けるため**——`forget_text_source` が現在の指定を捨てる
    /// ので、呼び出し側が先に預ける形にすると預けた値ごと消える。
    fn submit_preview(
        state: &mut WindowState,
        request: PreviewRequest,
        pending_encoding: Option<TextEncoding>,
    ) {
        let target = Self::bump_generation(state);
        Self::cancel_in_flight(state);
        Self::forget_text_source(state);
        // 全文読み込みで同じ要求を投げ直せるよう、投入した要求そのものを憶えておく（#2002）。
        // `forget_text_source` の**後**に置く（あちらが要求も忘れる側なので、前に置くと消える）。
        state.ui.layout_state.preview_request = Some(request.clone());
        state.ui.layout_state.preview_pending_encoding = pending_encoding;
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id =
                jm.request_preview(target, request, state.services.preview_resolver.clone());
            state.ui.layout_state.preview_in_flight = Some(job_id);
        }
        // 生成中は「読み込み中」を出す（画像/テキストの体感遅延を埋める）。詳細は保持される。
        Self::show_message(state, crate::fl!("preview-loading"));
    }

    /// 「本文をすべて読み込む」（`IDM_PREVIEW_LOAD_FULL`, #2002）。
    ///
    /// いま映しているファイルを [`TEXT_PREVIEW_FULL_LIMIT_BYTES`] で読み直す。打ち切られて
    /// いないテキストや、テキスト以外を映しているときはトーストで返す——`Command::enabled` で
    /// 塞がないのは #1361 と同じ理由で、`CommandContext` にプレビューの内部状態を持ち込まない
    /// ため（右クリックのメニューでは項目そのものを無効にしてある）。
    ///
    /// **文字コードの手動指定は引き継ぐ。** 同じファイルの読み直しなので、Shift_JIS を選んだ
    /// 直後に全文を読んだだけで自動判別へ戻るのは指定の取り消しに見える。
    pub fn load_full_text(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // 打ち切られたテキストを映しているときだけ意味がある。復号元が無い（テキスト以外 /
        // 何も映していない）か、既に全部読めている場合は何もしない。
        let truncated = Self::is_active(state)
            && state
                .ui
                .layout_state
                .preview_text_source
                .as_ref()
                .is_some_and(|s| s.truncated);
        if !truncated {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-full-unavailable"
                )));
            }
            return;
        }
        let Some(mut request) = state.ui.layout_state.preview_request.clone() else {
            return;
        };
        // 既に全文で読んだうえで打ち切られている（＝全文の上限も超えるファイル）なら、読み直しても
        // 同じところで切れる。読み直しの費用だけ払って何も変わらないので、外部ビューアーへ案内する。
        if request.text_limit >= TEXT_PREVIEW_FULL_LIMIT_BYTES {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-full-limit"
                )));
            }
            return;
        }
        request.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        let keep_encoding = state.ui.layout_state.preview_encoding_override;
        Self::submit_preview(state, request, keep_encoding);
    }

    /// 複数マークのダイジェスト（件数＋合計サイズ）を中央表示する。詳細ストリップは消す。
    /// 合計サイズはファイルのみ（フォルダーはサイズを持たない。[`SelectionSummary::size`]）。
    fn show_multi_digest(state: &mut WindowState, summary: SelectionSummary) {
        let msg = crate::fl!(
            "preview-multi",
            count = summary.count.to_string(),
            size = format_size(summary.size)
        );
        Self::set_window_title(state, msg.clone());
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Message(msg));
        }
    }

    /// フォルダー情報（対象フォルダー or 現在フォルダー）をメタ表示する。詳細ストリップは消す。
    fn show_folder_info(state: &mut WindowState, pane_index: usize, folder: Option<FileItem>) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let (title, icon_path, lines) = if let Some(dir) = folder {
            // フォーカス中のサブフォルダー: 名前＋種類＋更新日時。
            let icon_path = Self::folder_icon_path(state, &dir.path);
            let mut lines = vec![crate::fl!("file-type-dir")];
            if let Some(m) = dir.last_modified {
                let dt: chrono::DateTime<chrono::Local> = m.into();
                lines.push(dt.format("%Y/%m/%d %H:%M").to_string());
            }
            (dir.name, icon_path, lines)
        } else {
            // 対象なし → 現在フォルダー: 名前＋種類＋項目数（`..` を除く）。
            let current = pane.get_current_path().clone();
            let title = safe_title(
                current
                    .file_name()
                    .unwrap_or_else(|| current.to_string_lossy().to_string()),
            );
            let item_count = Self::current_folder_item_count(pane);
            let current_pb = std::path::PathBuf::from(current.to_string_lossy().to_string());
            let icon_path = Self::folder_icon_path(state, &current_pb);
            let lines = vec![
                crate::fl!("file-type-dir"),
                crate::fl!("preview-folder-items", count = item_count.to_string()),
            ];
            (title, icon_path, lines)
        };
        Self::set_window_title(state, safe_title(title.clone()));
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Meta {
                icon_path,
                title,
                lines,
            });
        }
    }

    /// フォルダー情報に描くシステムアイコンの取得元。仮想パスと、除外パターン（#1471）の
    /// 場所に当たるフォルダーは `None`——アイコンは描画のたびに `SHGetFileInfoW` で引くので、
    /// 低速な共有を外したつもりでもここで UI スレッドが待たされる。
    fn folder_icon_path(state: &WindowState, path: &std::path::Path) -> Option<std::path::PathBuf> {
        let skip = Self::path_is_virtual(path)
            || state.ui.layout_state.preview_exclusion.excludes_place(path);
        (!skip).then(|| path.to_path_buf())
    }

    /// 選択ファイルの詳細情報行（種類/サイズ/更新日時/属性）を i18n 済みで組み立てる（#796）。
    fn build_details(item: &FileItem) -> PreviewDetails {
        let rows = vec![
            (crate::fl!("preview-details-type"), Self::type_text(item)),
            (crate::fl!("preview-details-size"), format_size(item.size)),
            (
                crate::fl!("preview-details-modified"),
                Self::modified_text(item),
            ),
            (
                crate::fl!("preview-details-attributes"),
                Self::attributes_text(item.attributes),
            ),
        ];
        PreviewDetails {
            title: safe_title(item.name.clone()),
            rows,
        }
    }

    /// 操作対象の要約とカーソル行（`..` 除く）。プレビューと詳細タブが**同じ判定**で対象を決める
    /// ための共用口（#1507）。
    ///
    /// 送りの着地行（`preview_advanced_to`, #2430）にカーソルが居るあいだは、マークが 2 件以上
    /// 残っていても要約を空にして、カーソル行を出させる。カーソルが離れたら印を落とす。
    /// 印はウィンドウ共通なので、送り元のビューも照合する。パスだけだと、同じフォルダーを開いた
    /// 逆ペイン・別タブへフォーカスを移したとき、送っていない側でダイジェストが消える。
    fn selection_target(
        state: &mut WindowState,
        pane_index: usize,
    ) -> (SelectionSummary, Option<FileItem>) {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let view_id = tab.view_id;
        let mut summary = SelectionSummary::default();
        let mut focused: Option<FileItem> = None;
        if let Some(lv) = tab.list_view.as_ref() {
            // ステータスバーと同じ要約（マーク、無ければカーソル行。#2430）。
            summary = lv.selection_summary();
            focused = lv
                .get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
                .filter(|it| it.file_type != FileType::ParentDir);
        }
        let on_advanced_row = Self::is_advanced_row(state, view_id, focused.as_ref());
        if on_advanced_row {
            summary = SelectionSummary::default();
        } else {
            state.ui.layout_state.preview_advanced_to = None;
        }
        (summary, focused)
    }

    /// カーソル行が送りの着地行（`preview_advanced_to`, #2430）か。`view_id` は見ているビュー。
    fn is_advanced_row(
        state: &WindowState,
        view_id: crate::application::roles_updater::ViewId,
        focused: Option<&FileItem>,
    ) -> bool {
        state
            .ui
            .layout_state
            .preview_advanced_to
            .as_ref()
            .is_some_and(|(advanced_view, path)| {
                *advanced_view == view_id && focused.is_some_and(|it| &it.path == path)
            })
    }

    /// ペインのカーソルが送りの着地行に居るか（読むだけ。印は落とさない）。このあいだ詳細タブは
    /// マークが 2 件以上あっても着地行を出すので、タグの対象（`TagController::details_targets`）も
    /// これで揃える（PR#2610 レビュー P2）。
    pub(crate) fn on_advanced_row(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        let focused = tab.list_view.as_ref().and_then(|lv| {
            lv.get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
        });
        Self::is_advanced_row(state, tab.view_id, focused.as_ref())
    }

    /// 詳細タブを組み直させる（#1507）。同一性を落としてから出し直す。タグの付け外し・テーマ・
    /// ロケール・メタデータの到着のように、**選択が同じでも内容が変わる**経路の共用口。
    /// 詳細タブを映していなければ何もしない（同一性だけは落とす）。
    pub fn refresh_info(state: &mut WindowState) {
        state.ui.layout_state.info_shown = None;
        if Self::is_active(state) && state.ui.layout_state.side_pane_tab == SidePaneTab::Details {
            Self::show_info(state, state.ui.pane_manager.active_pane_index());
        }
    }

    /// 詳細タブの「場所」の基点。検索結果（`search://`）は検索の起点、それ以外は現在のパス。
    fn location_base(current: &VirtualPath) -> &VirtualPath {
        match current {
            VirtualPath::Search { base, .. } => base,
            other => other,
        }
    }

    /// 検索結果・再帰列挙の項目の「場所」: 基点の表示に、列挙側が決めた相対ディレクトリをつなぐ。
    /// 区切りは基点が URL 形（`://` を含む）なら `/`、それ以外は `\`。末尾に区切りがあれば重ねない。
    ///
    /// 絶対所在（`root` を持つ。タグ横断ビューなど起点を持たない一覧, #1772）は、それ自体が場所の
    /// 全体なので基点とはつながない。
    fn joined_location(
        base_text: &str,
        relative_dir: Option<&crate::domain::file_system::RelativeLocation>,
    ) -> String {
        match relative_dir {
            None => base_text.to_string(),
            Some(r) if r.root().is_some() => r.display().to_string(),
            Some(r) => Self::join_location_text(base_text, r.display()),
        }
    }

    /// [`joined_location`](Self::joined_location) の文字列結合の部分（純粋）。
    fn join_location_text(base_text: &str, relative: &str) -> String {
        if relative.is_empty() {
            return base_text.to_string();
        }
        let sep = if base_text.contains("://") { '/' } else { '\\' };
        if base_text.ends_with(['/', '\\']) {
            format!("{base_text}{relative}")
        } else {
            format!("{base_text}{sep}{relative}")
        }
    }

    /// 詳細タブ（#1507）の内容を組んでホストへ渡す。一覧が持つ値だけを使い、I/O はしない
    /// （`Path::exists()` 等は NAS で数十秒止まる）。
    pub(super) fn show_info(state: &mut WindowState, pane_index: usize) {
        // 出すものの同一性が前回と同じなら何もしない。比較キーは行を走査せずに作る（マークは世代で
        // 見る）ので、2 件以上マーク中にカーソルを動かしても全マーク行の走査とタグ照合は走らない。
        let (summary, focused) = Self::selection_target(state, pane_index);
        let pane = &state.ui.pane_manager.panes[pane_index];
        let mark_epoch = pane
            .active_tab()
            .list_view
            .as_ref()
            .map_or(0, |lv| lv.mark_epoch());
        let shape = if summary.count >= 2 {
            InfoShape::Multi { mark_epoch }
        } else if let Some(item) = focused.as_ref() {
            InfoShape::Item {
                path: item.path.clone(),
                size: item.size,
                modified: item.last_modified,
                attributes: item.attributes,
                created: item.created,
                mark_epoch,
            }
        } else {
            InfoShape::Folder
        };
        let shown = InfoShown {
            pane: pane_index,
            view_id: pane.active_tab().view_id,
            folder_url: pane.get_current_path().to_canonical_url(),
            shape,
        };
        if state.ui.layout_state.info_shown.as_ref() == Some(&shown) {
            return;
        }

        // メタデータを読む対象（カーソル行 1 件のローカル実ファイルだけ）。
        let info_target = if summary.count >= 2 {
            None
        } else {
            focused
                .as_ref()
                .and_then(|item| Self::info_metadata_target(pane, item))
        };
        Self::sync_info_metadata(state, info_target);

        let pane = &state.ui.pane_manager.panes[pane_index];
        let metadata = state.ui.layout_state.info_metadata.as_ref().map(|(_, m)| m);
        // 検索結果（`search://…`）は URL でなく起点の表示を基点にする。
        let base = Self::location_base(pane.get_current_path());
        let base_text = Self::current_location_text(base);
        let mut view = if summary.count >= 2 {
            Self::build_info(InfoTarget::Multi(summary), None)
        } else if let Some(item) = focused.as_ref() {
            // 所在は列挙側が決めた相対ディレクトリ（検索結果・再帰列挙）を基点につなぐ。無ければ基点。
            // `item.path.parent()` は使わない——GD/Box のフラット ID ではパスが場所を表さない。
            let location = Self::joined_location(&base_text, item.relative_dir.as_ref());
            Self::build_info(InfoTarget::Item { item, location }, metadata)
        } else {
            let name = base
                .file_name()
                .unwrap_or_else(|| base.to_string_lossy().to_string());
            Self::build_info(
                InfoTarget::Folder {
                    name,
                    location: base_text,
                },
                None,
            )
        };
        view.tags = Self::build_info_tags(state, pane_index);
        Self::set_window_title(state, view.title.clone());
        state.ui.layout_state.info_view = Some(view.clone());
        state.ui.layout_state.info_shown = Some(shown);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_info(Some(view));
        }
    }

    /// 詳細タブのタグのセクション（#1507）。対象は [`TagController::details_targets`]（詳細が出している
    /// 対象と同じ）で、空（タグ機能が使えない・フォルダー表示）ならセクションごと出さない。
    fn build_info_tags(state: &WindowState, pane_index: usize) -> Option<InfoTagSection> {
        use super::TagController;
        let targets = TagController::details_targets(state, pane_index);
        if targets.is_empty() {
            return None;
        }
        let tags = TagController::details_tags(state, &targets)
            .into_iter()
            .map(|(tag, removable)| InfoTag {
                id: tag.id.as_str().to_string(),
                name: crate::domain::suspicious_name::display_safe(&tag.name).into_owned(),
                color: state.ui.tags.color_for(tag.color),
                removable,
            })
            .collect();
        Some(InfoTagSection {
            heading: crate::fl!("info-row-tags"),
            none_label: crate::fl!("info-tags-none"),
            add_label: crate::fl!("info-tag-add"),
            tags,
        })
    }

    /// 詳細タブがメタデータを読む対象か。実ファイルだけで、ディレクトリ・仮想パス（クラウド・
    /// アーカイブ等）は対象外——列の解決（`MetadataResolver`）が除外するものと揃える。
    /// 同一性の鍵（[`InfoKey`]）と、ジョブへ渡す `RoleItem` を返す。
    fn info_metadata_target(
        pane: &crate::presentation::components::pane::Pane,
        item: &FileItem,
    ) -> Option<(InfoKey, crate::application::roles_updater::RoleItem)> {
        if item.file_type.is_dir() {
            return None;
        }
        let current = pane.get_current_path();
        let role = super::roles_controller::build_role_item(0, item, current, 0, None)?;
        if role.is_virtual {
            return None;
        }
        let key = InfoKey {
            folder_url: current.to_canonical_url(),
            path: item.path.clone(),
            size: item.size,
            modified: item.last_modified,
        };
        Some((key, role))
    }

    /// 詳細タブのメタデータの状態を対象に合わせる。**投入はここだけ**（`show_info` から来る）。
    ///
    /// 読み終えた対象・結果待ちの対象と同じなら何もしない（再描画のたびに投入し直さない）。
    /// 違う対象なら旧ジョブを取り消して世代を進め、新しく投入する。対象外なら読んだ値も捨てる。
    fn sync_info_metadata(
        state: &mut WindowState,
        target: Option<(InfoKey, crate::application::roles_updater::RoleItem)>,
    ) {
        let Some((key, role)) = target else {
            Self::cancel_info(state);
            state.ui.layout_state.info_metadata = None;
            return;
        };
        let layout = &state.ui.layout_state;
        let loaded = layout
            .info_metadata
            .as_ref()
            .is_some_and(|(k, _)| *k == key);
        if loaded || layout.info_pending.as_ref() == Some(&key) {
            return;
        }
        Self::cancel_info(state);
        let layout = &mut state.ui.layout_state;
        layout.info_metadata = None;
        layout.info_generation.0 = layout.info_generation.0.wrapping_add(1);
        layout.info_pending = Some(key);
        let generation = layout.info_generation;
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id = jm.request_info_metadata(
                generation,
                role,
                state.services.metadata_resolver.clone(),
                state.services.info_metadata_notifier.clone(),
            );
            state.ui.layout_state.info_in_flight = Some(job_id);
        }
    }

    /// 詳細タブのメタデータ読み取りを取り消す。ジョブを止め、世代を進めて遅延結果を捨てる。
    /// 何も投入していなければ何もしない。
    fn cancel_info(state: &mut WindowState) {
        let layout = &mut state.ui.layout_state;
        let in_flight = layout.info_in_flight.take();
        if in_flight.is_none() && layout.info_pending.is_none() {
            return;
        }
        layout.info_pending = None;
        layout.info_generation.0 = layout.info_generation.0.wrapping_add(1);
        if let Some(old) = in_flight
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// `AppMessage::InfoMetadataReady` 受信（#1507）。世代が一致する結果だけ採用し、詳細タブを
    /// 映していれば描き直す。描き直し（`show_info`）は鍵が一致するので再投入しない。
    pub fn handle_info_metadata_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::InfoMetadataPayload,
    ) {
        if payload.target != state.ui.layout_state.info_generation {
            return;
        }
        let layout = &mut state.ui.layout_state;
        if layout.info_in_flight == Some(payload.job_id) {
            layout.info_in_flight = None;
        }
        let Some(key) = layout.info_pending.take() else {
            return;
        };
        // 値が無かった（`None`）場合も「読み終えた」として空の値を持つ。持たないと描き直しのたびに
        // 鍵が不一致になり、再投入が続く。
        layout.info_metadata = Some((key, payload.metadata.unwrap_or_default()));
        Self::refresh_info(state);
    }

    /// 現在のフォルダーの表示用の場所。アドレスバーと同じ組み立て（#2415）だが、Shell の表示名
    /// 問い合わせ（I/O）は渡さない。
    fn current_location_text(current: &VirtualPath) -> String {
        crate::presentation::breadcrumb::address_bar_view(
            current,
            None,
            |_| None,
            crate::infrastructure::known_folder_names::localized_name,
        )
        .text
    }

    /// 詳細タブの見出しと行を i18n 済みで組み立てる（純粋。I/O 無し）。
    fn build_info(
        target: InfoTarget,
        metadata: Option<&crate::domain::item_metadata::ItemMetadata>,
    ) -> InfoView {
        match target {
            InfoTarget::Item { item, location } => {
                let mut rows = vec![
                    (crate::fl!("preview-details-type"), Self::type_text(item)),
                    (
                        crate::fl!("info-row-location"),
                        crate::domain::suspicious_name::display_safe(&location).into_owned(),
                    ),
                ];
                // フォルダーはサイズを持たない（一覧の `size` は 0）ので省く。
                if !item.file_type.is_dir() {
                    rows.push((crate::fl!("preview-details-size"), format_size(item.size)));
                }
                // 作成日時を持たない FS／項目は行ごと省く（「不明」を並べない）。
                if let Some(created) = item.created {
                    let dt: chrono::DateTime<chrono::Local> = created.into();
                    rows.push((
                        crate::fl!("info-row-created"),
                        dt.format("%Y/%m/%d %H:%M").to_string(),
                    ));
                }
                rows.push((
                    crate::fl!("preview-details-modified"),
                    Self::modified_text(item),
                ));
                rows.push((
                    crate::fl!("preview-details-attributes"),
                    Self::attributes_text(item.attributes),
                ));
                if let Some(metadata) = metadata {
                    rows.extend(Self::metadata_rows(metadata));
                }
                InfoView {
                    title: safe_title(item.name.clone()),
                    rows,
                    tags: None,
                }
            }
            InfoTarget::Multi(summary) => InfoView {
                title: crate::fl!("info-title-multi", count = summary.count.to_string()),
                rows: vec![
                    (crate::fl!("info-row-count"), summary.count.to_string()),
                    (crate::fl!("info-row-total-size"), format_size(summary.size)),
                ],
                tags: None,
            },
            InfoTarget::Folder { name, location } => InfoView {
                title: safe_title(name),
                rows: vec![(
                    crate::fl!("info-row-location"),
                    crate::domain::suspicious_name::display_safe(&location).into_owned(),
                )],
                tags: None,
            },
        }
    }

    /// メタデータの行（撮影日時・画像サイズ・タイトル等）。**値のあるフィールドだけ**を行にする
    /// （値の有無はフィールド単位。項目単位で判定すると値の無い行が並ぶ, #1385）。書式は列表示と
    /// 同じ `metadata_cell_text`、ラベルも列見出しと同じ。
    fn metadata_rows(
        metadata: &crate::domain::item_metadata::ItemMetadata,
    ) -> Vec<(String, String)> {
        use crate::domain::item_metadata::{MetadataField, MetadataSortValues};
        let values = MetadataSortValues::from(std::sync::Arc::new(metadata.clone()));
        MetadataField::ALL
            .into_iter()
            .filter(|field| values.has(*field))
            .map(|field| {
                let label_key = match field {
                    MetadataField::DateTaken => "label-col-date-taken",
                    MetadataField::Dimensions => "label-col-dimensions",
                    MetadataField::Title => "label-col-title",
                    MetadataField::Artist => "label-col-artist",
                    MetadataField::Album => "label-col-album",
                    MetadataField::PageCount => "label-col-pages",
                };
                let text = super::roles_controller::metadata_cell_text(field, Some(metadata));
                (
                    crate::infrastructure::i18n::tr(label_key),
                    // タイトル等はファイル内の文字列で、制御文字・双方向制御を含みうる。
                    crate::domain::suspicious_name::display_safe(&text).into_owned(),
                )
            })
            .collect()
    }

    /// 種類ラベル（`file_item_roles` と同じ規則）。ディレクトリ/拡張子あり/拡張子なしを出し分ける。
    fn type_text(item: &FileItem) -> String {
        if item.file_type.is_dir() {
            crate::fl!("file-type-dir")
        } else if let Some(ext) = item.path.extension() {
            crate::fl!(
                "file-type-file",
                ext = ext.to_string_lossy().to_string().to_uppercase()
            )
        } else {
            crate::fl!("file-type-file-generic")
        }
    }

    /// 更新日時ラベル（`file_item_roles` と同じ書式 `%Y/%m/%d %H:%M`）。未取得は「不明」。
    fn modified_text(item: &FileItem) -> String {
        if let Some(m) = item.last_modified {
            let dt: chrono::DateTime<chrono::Local> = m.into();
            dt.format("%Y/%m/%d %H:%M").to_string()
        } else {
            crate::fl!("file-date-unknown")
        }
    }

    /// Win32 属性ビットを読み取り専用/隠し/システムのラベルへ展開する。該当なし（クラウド/
    /// アーカイブの `0` を含む）は「—」。
    fn attributes_text(attrs: u32) -> String {
        const READONLY: u32 = 0x1;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        let mut parts = Vec::new();
        if attrs & READONLY != 0 {
            parts.push(crate::fl!("preview-attr-readonly"));
        }
        if attrs & HIDDEN != 0 {
            parts.push(crate::fl!("preview-attr-hidden"));
        }
        if attrs & SYSTEM != 0 {
            parts.push(crate::fl!("preview-attr-system"));
        }
        if parts.is_empty() {
            crate::fl!("preview-attr-none")
        } else {
            parts.join(", ")
        }
    }

    /// パスが仮想（クラウド/アーカイブ等でシステムアイコンを引けない）かの判定
    /// （`pane_controller` と同じヒューリスティック）。
    fn path_is_virtual(path: &std::path::Path) -> bool {
        let s = path.to_string_lossy();
        s.starts_with("https://")
            || s.starts_with("gdrive://")
            || (path.is_relative() && !VirtualPath::is_shell_parsing_name(&s))
    }

    /// `WM_APP` PreviewReady 受信（#795）。世代が一致する結果のみ採用してホストへ描画する。
    pub fn handle_preview_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::PreviewReadyPayload,
    ) {
        // 世代不一致（選択が既に移動）なら破棄する。
        if payload.target != state.ui.layout_state.preview_generation {
            return;
        }
        if state.ui.layout_state.preview_in_flight == Some(payload.job_id) {
            state.ui.layout_state.preview_in_flight = None;
        }
        // テキストだけは別扱いにする。復号元のバイト列を憶えておき、文字コードの指定（#1361）で
        // 読み直さずに復号し直せるようにするため。
        if let PreviewResult::Text(text) = payload.result {
            // 全文読み込み（#2002）が預けた指定。`preview_encoding_override` とは別のフィールド
            // なので、この 2 行に順序の制約は無い（`forget_text_source` が**両方**を消すのとは
            // 違う）。`take` するのは、一度使った引き継ぎを次の表示へ持ち越さないため。
            let keep = state.ui.layout_state.preview_pending_encoding.take();
            state.ui.layout_state.preview_encoding_override = None;
            state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
                raw: text.raw.clone(),
                truncated: text.truncated,
                encoding: text.encoding,
                // 届いた時点の結論がそのまま「自動判別ならこうなる」の値になる。
                detected: text.encoding,
            });
            match keep {
                // 同じファイルを読み直しただけなので、手で選んだ文字コードのまま出す（#2002）。
                // 復号し直す経路は指定のとき（#1361）と同じものを使う。
                Some(encoding) => Self::apply_encoding(state, Some(encoding)),
                None => Self::show_text(state, text),
            }
            Self::content_shown(state);
            return;
        }
        Self::forget_text_source(state);
        let content = Self::map_result(payload.result);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(content);
        }
        Self::content_shown(state);
    }

    /// 届いた内容をホストへ**載せ終えた**あとに呼ぶ（#2015）。スライドショーの間隔をここから
    /// 数え直す。
    ///
    /// `update_for_selection` の合流点で張り直した時点ではまだ「読み込み中」で、クラウドや
    /// 大きい画像では生成に間隔以上かかる。**受理した時点でもまだ早い**——全文テキストは EDIT へ
    /// 載せるだけで UI スレッドを数百 ms 使う（#2002: 約 93 ms/MiB）ので、載せる前に張ると
    /// その時間が間隔から差し引かれる。`show_text` / `set_content` の**後**に置き、載せ終えて
    /// から数え始める（描画の `WM_PAINT` は `WM_TIMER` より先に配送されるので、次の tick は
    /// 必ず映った後になる）。
    fn content_shown(state: &mut WindowState) {
        super::SlideshowController::on_preview_changed(state);
    }

    /// プレビューホストが IPreviewHandler の生成の決着を知らせてきた
    /// （`AppMessage::PreviewHandlerSettled`、#1363）。
    ///
    /// `handle_preview_ready` が `set_content` の後に呼ぶ [`Self::content_shown`] は、ハンドラー
    /// 系ではまだ「読み込み中」を映した時点でしかない（生成はワーカーで続く）。実際の内容が
    /// 映ったここから数え直さないと、スライドショーは生成にかかった時間ぶん短く映すか、
    /// 生成が間隔より長ければ映る前に次へ送ってしまう。
    pub fn on_handler_settled(state: &mut WindowState) {
        Self::content_shown(state);
    }

    /// プレビューがまだ IPreviewHandler の生成を待っているか（#1363）。スライドショーは
    /// その間は次へ送らない。
    pub fn awaiting_handler(state: &WindowState) -> bool {
        state
            .ui
            .ui_components
            .preview_host
            .as_ref()
            .is_some_and(|h| h.is_awaiting_handler())
    }

    // ─── 文字コードの手動指定（#1361）─────────────────────────────────────

    /// 「文字コードを指定して再表示」（`IDM_PREVIEW_ENCODING`）。候補のポップアップを出し、
    /// 選ばれた文字コードで**読み直さずに**復号し直す。
    ///
    /// テキストを表示していないときはトーストで返す。有効条件（`Command::enabled`）で塞がないのは
    /// #867 と同じ理由で、`CommandContext` にプレビューの内部状態を持ち込まないため。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（ポップアップのモーダルループを
    /// 回すため `WindowState` を引数に取らない, #1725。コマンドディスパッチは `&mut WindowState`
    /// を握ったまま呼ぶので、`AppMessage::ShowPopupMenu` で投函してから来る）。
    pub unsafe fn open_encoding_menu(window: HWND) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // 右ペインが非表示なら、復号元が残っていても指定のしようがない。ペインを
                    // 閉じても `preview_text_source` はそのままなので、ここを見ないと「メニューは
                    // 開くのに何も起きない」になる。
                    let source = Self::is_active(state)
                        .then(|| state.ui.layout_state.preview_text_source.clone())
                        .flatten();
                    let Some(source) = source else {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(crate::fl!(
                                "toast-preview-encoding-unavailable"
                            )));
                        }
                        return None;
                    };
                    let current = state.ui.layout_state.preview_encoding_override;
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    let builder = Self::build_encoding_menu(builder, &source, current);
                    // 開いた時点のプレビューを持ち越す（`apply_preview_menu_choice` 参照）。
                    let opened_at = state.ui.layout_state.preview_generation;
                    Some(PopupRequest::new(builder, window, anchor).with_data(opened_at))
                },
                |state, cmd, opened_at| {
                    Self::apply_preview_menu_choice(state, window, cmd, opened_at);
                    || {}
                },
            );
        }
    }

    /// プレビューのポップアップで選ばれた項目を、**開いた時点と同じプレビューに対してだけ**
    /// 実行する（PR#2008 レビュー P2）。
    ///
    /// ポップアップはモーダルループで、開いている間 `AppMessage` は普通に再入する（#1725）。
    /// つまりメニューを出してから閉じるまでの間に、ファイル監視由来の一覧差し替えや遅れて
    /// 届いた列挙結果でプレビューの対象が**別のファイルへ入れ替わりうる**。`with_state` が
    /// 閉じた後に取り直すのは「現在の」状態なので、素通しすると
    /// **A の右クリックで選んだ操作が B に効く**——「本文をすべて読み込む」なら B を 8MiB まで
    /// 読み直す I/O と UI 停止が、頼んでいないファイルに対して起きる。
    ///
    /// 同一性は [`PreviewTarget`](crate::application::preview::PreviewTarget)（プレビュー要求の
    /// 世代）で見る。表示中のファイル名ではなく世代なのは、**同じファイルの読み直しも別物**
    /// だからである（読み直しの最中は復号元が入れ替わっており、開いた時点の打ち切り位置や
    /// 文字コードの判別結果はもう当たらない）。世代は `submit_preview` と `invalidate` でしか
    /// 進まず、どちらも「いま映しているものを差し替える」意味しか持たない。
    ///
    /// 引数だけで完結する関数にしてあるのは、モーダルループを回さずに関門を測れるようにする
    /// ため（ポップアップの中に書くと、経路ごと再現しないと 1 行も実行されない）。
    fn apply_preview_menu_choice(
        state: &mut WindowState,
        window: HWND,
        cmd: usize,
        opened_at: crate::application::preview::PreviewTarget,
    ) {
        // スライドショーの開始 / 停止（#2015）は世代の関門より前。走行中は tick のたびに世代が
        // 進むので、関門の後ろに置くと右クリックから止められない。開始 / 停止は「いま映している
        // もの」に依らない。
        if cmd == menu::IDM_PREVIEW_SLIDESHOW {
            super::SlideshowController::toggle(state);
            return;
        }
        if state.ui.layout_state.preview_generation != opened_at {
            return;
        }
        if cmd == menu::IDM_PREVIEW_LOAD_FULL {
            Self::load_full_text(state);
        } else if cmd == menu::IDM_PREVIEW_LOAD_EXCLUDED {
            Self::load_excluded(state);
        } else if cmd == menu::IDM_PREVIEW_COPY_IMAGE {
            Self::copy_image(state, window);
        } else if cmd == menu::IDM_PREVIEW_COPY_TEXT {
            Self::copy_text(state, window);
        } else if let Some(op) = Self::image_op_for_command(cmd) {
            Self::image_op(state, op);
        } else if cmd == menu::IDM_PREVIEW_NEXT {
            super::preview_advance_controller::PreviewAdvanceController::advance(
                state,
                super::preview_advance_controller::AdvanceDirection::Next,
            );
        } else if cmd == menu::IDM_PREVIEW_PREV {
            super::preview_advance_controller::PreviewAdvanceController::advance(
                state,
                super::preview_advance_controller::AdvanceDirection::Prev,
            );
        } else if let Some(choice) =
            menu::encoding_cmd_index(cmd).and_then(Self::encoding_for_index)
        {
            Self::apply_encoding(state, choice);
        }
    }

    /// コマンド id を画像操作へ写す（#1488）。知らない id は `None`。
    ///
    /// **純関数にしてあるのは、この表が「押した項目と違う操作が走る」ずれの発生源だから。**
    /// 右回転のつもりが上下反転になる、という壊れ方は実機でしか気づけない（どの項目も
    /// 「何かは起きる」ので、押して初めて違うと分かる）。
    fn image_op_for_command(cmd: usize) -> Option<ImageOp> {
        Some(match cmd {
            c if c == menu::IDM_PREVIEW_ROTATE_LEFT => ImageOp::RotateLeft,
            c if c == menu::IDM_PREVIEW_ROTATE_RIGHT => ImageOp::RotateRight,
            c if c == menu::IDM_PREVIEW_FLIP_HORIZONTAL => ImageOp::FlipHorizontal,
            c if c == menu::IDM_PREVIEW_FLIP_VERTICAL => ImageOp::FlipVertical,
            c if c == menu::IDM_PREVIEW_ZOOM_ACTUAL => ImageOp::ActualSize,
            c if c == menu::IDM_PREVIEW_ZOOM_FIT => ImageOp::Fit,
            _ => return None,
        })
    }

    /// プレビュー中の画像の向き・倍率を変える（#1488）。
    ///
    /// 変えるのは**表示だけ**で、ファイルの中身は書き換えない（選択が動けば元の向きへ戻る）。
    /// 対象が無い（画像を映していない / ペインを閉じている）ときはトーストで返す——#1361・
    /// #2002 と同じ切り分けで、`CommandContext` にプレビューの内部状態を持ち込まないため
    /// コマンドの有効条件は常に真にしてある。
    pub fn image_op(state: &mut WindowState, op: ImageOp) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // 向きを変える操作は UI スレッドで画像 1 枚を 3 回走査する（元 DIB の読み出し →
        // 並べ替え → 新しい DIB への書き込み）。デコード後の上限は 4000 万画素（元 160MB）
        // なので、大きな絵では体感できる時間になる。#2002 の全文読み込みと同じ扱いで砂時計を
        // 出す。**倍率だけの操作（等倍・フィット）は状態を 1 つ書き換えるだけ**なので出さない
        // ——塞がない区間で砂時計を出しても、マウスが動いた瞬間に消えるだけで意味が無い。
        let _wait = op.rebuilds_bitmap().then(WaitCursor::show);
        let applied = Self::is_active(state)
            && state
                .ui
                .ui_components
                .preview_host
                .as_mut()
                .is_some_and(|host| host.apply_image_op(op));
        if !applied && let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-preview-image-unavailable"
            )));
        }
    }

    /// プレビュー中の画像を、**見えている向きのまま**クリップボードへコピーする（#1488）。
    ///
    /// 回転・反転した後にコピーすると回った絵が載る（元の向きではない）。プレビューで整えて
    /// から貼る、という流れがこの機能の主な使い道だからで、元の向きが要るなら回転を戻して
    /// からコピーすればよい。
    pub fn copy_image(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        // 複製と `CF_DIB` の組み立ても画像 1 枚ぶんの走査が 2 回走る（[`image_op`] と同じ理由）。
        let _wait = WaitCursor::show();
        let snapshot = Self::is_active(state)
            .then(|| {
                state
                    .ui
                    .ui_components
                    .preview_host
                    .as_ref()
                    .and_then(|host| host.image_snapshot())
            })
            .flatten();
        let Some((pixels, width, height)) = snapshot else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-image-unavailable"
                )));
            }
            return;
        };
        let ok = clipboard::set_clipboard_image(window, &pixels, width, height);
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(if ok {
                ToastOptions::info(crate::fl!("toast-preview-image-copied"))
            } else {
                ToastOptions::warning(crate::fl!("toast-preview-copy-image-failed"))
            });
        }
    }

    /// プレビュー本文の選択範囲（矩形が優先、無ければ線形）をクリップボードへコピーする
    /// （#1362/#2003）。右クリック・コマンドパレット・そして矩形があるときの `Ctrl+C`
    /// （キーのレーンが `IDM_PREVIEW_COPY_TEXT` へ変えて送る）がすべてここへ来る。
    ///
    /// `copy_image`（[`Self::copy_image`]）と違って**成功時は無言**——`Ctrl+C` で何度も
    /// 押しうる操作（EDIT の通常コピーと同じ）なので、毎回トーストが出ると手数のたびに
    /// 邪魔になる。載らなかったときだけトーストで知らせ、**文言は原因ごとに分ける**
    /// （ペインが閉じている／テキストを映していない／選択が無い／書き込みに失敗）。
    /// コマンドは `enabled: always` なので、どの状態からでもパレットから届く。
    pub fn copy_text(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::preview_host::CopyTextOutcome;
        use crate::presentation::components::toast_notification::ToastOptions;

        // `window` は `copy_image` と型を揃えるために取るが、クリップボードへの書き込みは
        // ホスト自身が持つ hwnd で行うのでここでは使わない。
        let _ = window;
        let message = if !Self::is_active(state) {
            // 閉じているペインに選択は無い。文言は送り（#1408）と同じ「先に表示して」。
            Some(crate::fl!("toast-preview-advance-unavailable"))
        } else {
            let outcome = state
                .ui
                .ui_components
                .preview_host
                .as_ref()
                .map_or(CopyTextOutcome::NotText, |host| host.copy_text_selection());
            match outcome {
                CopyTextOutcome::Copied => None,
                CopyTextOutcome::NotText => Some(crate::fl!("toast-preview-copy-text-unavailable")),
                CopyTextOutcome::NoSelection => {
                    Some(crate::fl!("toast-preview-copy-text-no-selection"))
                }
                CopyTextOutcome::Failed => Some(crate::fl!("toast-preview-copy-text-failed")),
            }
        };
        if let Some(message) = message
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// ポップアップの並び順 index を指定へ写す（#1361）。
    ///
    /// 先頭は「自動判別へ戻す」なので `Some(None)`、以降が [`TextEncoding::MENU_CANDIDATES`] の並び。
    /// 範囲外（帯は取れたが候補が無い）は `None` で、何もしない。
    ///
    /// 純関数にしてあるのは、この対応こそが「選んだのと違う文字コードで読み直す」ずれの
    /// 発生源だから（帯 → index は `menu::encoding_cmd_index` が別に見張っている）。
    fn encoding_for_index(index: usize) -> Option<Option<TextEncoding>> {
        match index {
            0 => Some(None),
            n => TextEncoding::MENU_CANDIDATES.get(n - 1).copied().map(Some),
        }
    }

    /// 画像プレビューの右クリックに並べる項目を積む（#1488）。
    ///
    /// 並びは「向きを変える 4 つ」「倍率の 2 つ」「コピー」の 3 帯。有効/無効の判定は持たない
    /// ——ここへ来た時点で画像を映しているので 7 つとも意味があり、実行できない状況（ペインが
    /// 閉じた・内容が差し替わった）は [`image_op`](Self::image_op) がトーストで返す。
    ///
    /// `WindowState` を触らないので、ポップアップの「開く前」の区間から呼べる（#1725）。
    fn build_image_menu(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        slideshow_running: bool,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        let image_ops = builder
            .add_item(
                menu::IDM_PREVIEW_ROTATE_LEFT,
                &crate::fl!("menu-preview-rotate-left"),
            )
            .add_item(
                menu::IDM_PREVIEW_ROTATE_RIGHT,
                &crate::fl!("menu-preview-rotate-right"),
            )
            .add_item(
                menu::IDM_PREVIEW_FLIP_HORIZONTAL,
                &crate::fl!("menu-preview-flip-horizontal"),
            )
            .add_item(
                menu::IDM_PREVIEW_FLIP_VERTICAL,
                &crate::fl!("menu-preview-flip-vertical"),
            )
            .add_separator()
            .add_item(
                menu::IDM_PREVIEW_ZOOM_ACTUAL,
                &crate::fl!("menu-preview-zoom-actual"),
            )
            .add_item(
                menu::IDM_PREVIEW_ZOOM_FIT,
                &crate::fl!("menu-preview-zoom-fit"),
            )
            .add_separator()
            .add_item(
                menu::IDM_PREVIEW_COPY_IMAGE,
                &crate::fl!("menu-preview-copy-image"),
            )
            // プレビューの送り（#1408）。画像を映しているときも、次/前の「ファイル」へ
            // 送れてよい（対象は画像に限らない）。
            .add_separator();
        Self::build_advance_items(image_ops, slideshow_running)
    }

    /// プレビューの送り（#1408）の 2 項目と、スライドショーの開始/停止（#2015）を積む。
    ///
    /// **3 つのメニュー（画像／テキスト／それ以外）が同じ項目を出す**ので、並びとラベルを
    /// 1 か所に持つ。片方だけ順序を変えると、同じ右クリックが映しているものによって違う並びに
    /// なる。`WindowState` を触らないので、ポップアップの「開く前」の区間から呼べる（#1725）。
    ///
    /// `slideshow_running` はチェック状態の表示専用（値そのものは開く前に `WindowState` から
    /// 読んで渡す）。
    fn build_advance_items(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        slideshow_running: bool,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        builder
            .add_item(menu::IDM_PREVIEW_PREV, &crate::fl!("menu-preview-prev"))
            .add_item(menu::IDM_PREVIEW_NEXT, &crate::fl!("menu-preview-next"))
            .add_check_item(
                menu::IDM_PREVIEW_SLIDESHOW,
                &crate::fl!("menu-preview-slideshow"),
                slideshow_running,
                true,
            )
    }

    /// 候補の項目を積む。表示位置は**描画先ホストの左上**にする（コマンドパレットやキーからも
    /// 開くので、マウスカーソル位置に出すと「別モニターのどこか」に開きうる, #867 と同じ判断。
    /// 右クリックで開いた場合もプレビューの角なので、目線からは遠くない）——そちらは
    /// [`popup_anchor`](Self::popup_anchor) が決める。
    ///
    /// `WindowState` を触らないので、ポップアップの「開く前」の区間から呼べる（#1725）。
    fn build_encoding_menu(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        source: &PreviewTextSource,
        current: Option<TextEncoding>,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        // 先頭は「自動判別へ戻す」。判別結果を併記して、戻したときに何になるかを見せる。
        let mut builder = builder.add_check_item(
            menu::ENCODING_CMD_FIRST,
            &crate::fl!(
                "preview-encoding-auto",
                encoding = source.detected.label().to_string()
            ),
            current.is_none(),
            true,
        );
        builder = builder.add_separator();
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            builder = builder.add_check_item(
                menu::ENCODING_CMD_FIRST + 1 + index,
                encoding.label(),
                current == Some(*encoding),
                true,
            );
        }
        builder
    }

    /// プレビュー本文の右クリックメニュー（#2002）。
    ///
    /// #1362 の時点では右クリックがそのまま文字コードの候補を開いていたが、本文に対する操作が
    /// 2 つになったのでいったんメニューを挟む。文字コードの候補は
    /// [`build_encoding_menu`](Self::build_encoding_menu) をサブメニューとして提げるので、
    /// **右クリックから文字コードを選ぶまでの手数は 1 つしか増えない**。
    ///
    /// 「本文をすべて読み込む」は打ち切られているときだけ有効にする。ここは押した時点の状態を
    /// 見られる唯一の場所で、コマンド（`preview-load-full`）側は `CommandContext` にプレビューの
    /// 内部状態を持ち込まないためトーストで返す（#1361 と同じ切り分け）。
    ///
    /// # Safety
    ///
    /// [`open_encoding_menu`](Self::open_encoding_menu) と同じ（UI スレッドから、投函経由で）。
    pub unsafe fn open_context_menu(window: HWND) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // スライドショーのチェック状態（#2015）。ポップアップを開く前の区間で
                    // 読む（`WindowState` を渡せるのはここまで）。
                    let slideshow_running = super::SlideshowController::is_running(state);
                    // 画像を映しているなら画像の操作を並べる（#1488）。**開く直前にホストへ
                    // 訊く**——`WM_CONTEXTMENU` から投函されるまでの間に内容が差し替わりうる
                    // ので、押した時点の種別を載せて運ぶと食い違う。
                    let shows_image = Self::is_active(state)
                        && state
                            .ui
                            .ui_components
                            .preview_host
                            .as_ref()
                            .is_some_and(|host| host.shows_image());
                    if shows_image {
                        let anchor = Self::popup_anchor(state, window);
                        let theme = &state.ui.theme_state.theme;
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_icon_style(MenuIconStyle::from_tokens(
                                theme.colors(),
                                theme.scale(16),
                            ))
                            .with_style(MenuPopupStyle::from_theme(theme));
                        let builder = Self::build_image_menu(builder, slideshow_running);
                        let opened_at = state.ui.layout_state.preview_generation;
                        return Some(
                            PopupRequest::new(builder, window, anchor).with_data(opened_at),
                        );
                    }
                    // プレビューを閉じているならメニューそのものが無意味（送りも効かない）。
                    // **文言は「先にプレビューを表示してください」。** ここは #1408 で
                    // 「テキストを映していない」から「ペインが閉じている」へ意味が変わった
                    // ので、文字コードの文言（`toast-preview-encoding-unavailable`）のままだと
                    // 閉じているのに「テキストを表示しているときだけです」と出る。
                    if !Self::is_active(state) {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(crate::fl!(
                                "toast-preview-advance-unavailable"
                            )));
                        }
                        return None;
                    }
                    let source = state.ui.layout_state.preview_text_source.clone();
                    let Some(source) = source else {
                        // テキストでも画像でもない（`IPreviewHandler` に委ねる PDF / Office、
                        // フォルダー情報、複数選択ダイジェスト、「プレビューできません」）。
                        // **文字コードと全文読み込みは出せないが、送りは出せる**——送りは映して
                        // いる内容ではなく一覧のカーソルに対する操作だから。ここで何も出さずに
                        // 帰ると、既定キーを配っていない以上 PDF を送り読みする入口が
                        // コマンドパレットだけになる（#1408）。
                        let anchor = Self::popup_anchor(state, window);
                        let theme = &state.ui.theme_state.theme;
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_icon_style(MenuIconStyle::from_tokens(
                                theme.colors(),
                                theme.scale(16),
                            ))
                            .with_style(MenuPopupStyle::from_theme(theme));
                        // 除外パターンで止めているなら「読み込む」を先頭に出す（#1471）。
                        // 止めていないときは項目ごと出さない（無効項目を常設すると、PDF や
                        // フォルダー情報のたびに意味の無い行が並ぶ）。
                        let builder = if state.ui.layout_state.preview_deferred.is_some() {
                            builder
                                .add_item(
                                    menu::IDM_PREVIEW_LOAD_EXCLUDED,
                                    &crate::fl!("menu-preview-load-excluded"),
                                )
                                .add_separator()
                        } else {
                            builder
                        };
                        let builder = Self::build_advance_items(builder, slideshow_running);
                        let opened_at = state.ui.layout_state.preview_generation;
                        return Some(
                            PopupRequest::new(builder, window, anchor).with_data(opened_at),
                        );
                    };
                    let can_load_more = source.truncated && Self::can_load_more(state);
                    let current = state.ui.layout_state.preview_encoding_override;
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let icon_style = MenuIconStyle::from_tokens(theme.colors(), theme.scale(16));
                    let style = MenuPopupStyle::from_theme(theme);
                    // サブメニューにも同じ体裁を配る（親から継がない）。
                    let encodings = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(icon_style)
                        .with_style(style);
                    let encodings = Self::build_encoding_menu(encodings, &source, current);
                    let load_full_label = crate::fl!("menu-preview-load-full");
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(icon_style)
                        .with_style(style);
                    // 選択範囲のコピー（#2003）。先頭項目。**開く直前にホストへ訊く**
                    // ——`shows_image` と同じ理由（投函までの間に内容が差し替わりうる）。
                    let has_text_selection = state
                        .ui
                        .ui_components
                        .preview_host
                        .as_ref()
                        .is_some_and(|host| host.has_text_selection());
                    let copy_text_label = crate::fl!("menu-preview-copy-text");
                    builder = if has_text_selection {
                        builder.add_item(menu::IDM_PREVIEW_COPY_TEXT, &copy_text_label)
                    } else {
                        builder.add_disabled_item(menu::IDM_PREVIEW_COPY_TEXT, &copy_text_label)
                    };
                    builder = builder.add_separator();
                    builder = if can_load_more {
                        builder.add_item(menu::IDM_PREVIEW_LOAD_FULL, &load_full_label)
                    } else {
                        builder.add_disabled_item(menu::IDM_PREVIEW_LOAD_FULL, &load_full_label)
                    };
                    builder = builder
                        .add_separator()
                        .add_submenu(encodings, &crate::fl!("menu-preview-encoding"));
                    // プレビューの送り（#1408）。画像側（`build_image_menu`）と同じ 2 項目。
                    builder = Self::build_advance_items(builder.add_separator(), slideshow_running);
                    // 開いた時点のプレビューを持ち越す（`apply_preview_menu_choice` 参照）。
                    let opened_at = state.ui.layout_state.preview_generation;
                    Some(PopupRequest::new(builder, window, anchor).with_data(opened_at))
                },
                |state, cmd, opened_at| {
                    Self::apply_preview_menu_choice(state, window, cmd, opened_at);
                    || {}
                },
            );
        }
    }

    /// ポップアップを出す画面座標（描画先ホストの左上から少し内側）。ホストがまだ無ければ
    /// ウィンドウの左上へ落とす。
    fn popup_anchor(state: &mut WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let offset = state.ui.theme_state.theme.scale(8);
        let target = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .map(|host| host.hwnd())
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or(window);

        let mut rect = RECT::default();
        // SAFETY: 有効なウィンドウハンドルと、書き込み先の RECT を渡している。
        if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
            return (0, 0);
        }
        (rect.left + offset, rect.top + offset)
    }

    /// 保持している生バイト列を指定の文字コードで復号し直して描き直す（#1361）。
    ///
    /// `forced` が `None`（自動判別へ戻す）のときは、判別をやり直さず**届いた時点の結論**
    /// （[`PreviewTextSource::detected`]）を使う。判別に必要な ANSI コードページは OS に触れる
    /// infrastructure 層でしか引けないため、ここで判別を再現しようとすると既定値がずれる。
    fn apply_encoding(state: &mut WindowState, forced: Option<TextEncoding>) {
        let Some(source) = state.ui.layout_state.preview_text_source.clone() else {
            return;
        };
        let encoding = forced.unwrap_or(source.detected);
        let decoded = preview::decode_text_from(
            source.raw.clone(),
            source.truncated,
            DecodeOptions::forced(encoding),
        );
        state.ui.layout_state.preview_encoding_override = forced;
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            encoding: decoded.encoding,
            ..source
        });
        Self::show_text(state, decoded);
    }

    /// 復号済みテキストをホストへ描き、詳細ストリップの「文字コード」行を更新する。
    fn show_text(state: &mut WindowState, text: PreviewText) {
        let encoding = text.encoding;
        let body = Self::text_body(text, Self::can_load_more(state));
        // 本文を EDIT へ載せる費用は UI スレッドで約 93 ms/MiB（#2002 の実測）。既定の 256KiB
        // なら 32 ms で気付かないが、全文読み込み後は 1 秒近く固まる。**全文読み込みのときだけ**
        // 砂時計を出す（毎回出すと選択を動かすたびにカーソルが点滅する）。
        //
        // 判断の材料は**投入した要求の上限**で、本文の長さではない。長さで測ると、注記のぶんと
        // 復号でバイト数が膨らむぶん（Shift_JIS は UTF-8 で 1.5 倍前後）で既定の上限を
        // 普通に超え、避けたかった「選択のたびの点滅」がそのまま起きる。
        let full_load = state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .is_some_and(|r| r.text_limit > TEXT_PREVIEW_LIMIT_BYTES);
        let _wait = full_load.then(WaitCursor::show);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Text(body));
            host.upsert_detail_row(
                crate::fl!("preview-details-encoding"),
                encoding.label().to_string(),
            );
        }
    }

    /// テキストの復号元と手動指定を捨てる（#1361）。表示対象が変わった / テキスト以外を表示した
    /// ときに呼ぶ。これが `None` であること自体が「文字コードを指定できない状態」を意味する。
    fn forget_text_source(state: &mut WindowState) {
        state.ui.layout_state.preview_text_source = None;
        state.ui.layout_state.preview_encoding_override = None;
        // 全文読み込み（#2002）の材料も一緒に捨てる。**要求だけ残すと、対象が変わった後の
        // 「本文をすべて読み込む」が前のファイルを読みに行く。**
        state.ui.layout_state.preview_request = None;
        state.ui.layout_state.preview_pending_encoding = None;
        // 除外で預けた要求（#1471）も同じ。残すと、対象が変わった後の「読み込む」が前の
        // ファイルを読みに行く。
        state.ui.layout_state.preview_deferred = None;
    }

    /// プレビュー内容の生成が要るか。右ペインが可視のときだけ（#1531 で一本化）。
    ///
    /// もとは外部からの呼び出し元が無く私有だった（#1568）が、#1408 のプレビュー送り
    /// （[`super::preview_advance_controller::PreviewAdvanceController`]）が「プレビューが
    /// 動いているか」の判定にこれと同じ条件を要るため `pub(crate)` へ広げた。判定の複製は
    /// 作らない。
    pub(crate) fn is_active(state: &WindowState) -> bool {
        state.ui.layout_state.preview_visible
    }

    // ─── 内部ヘルパ ───────────────────────────────────────────────────────

    /// プレビュー要求の世代を進めて新しいターゲットを返す。以後、旧世代の結果は
    /// `handle_preview_ready` の世代比較で破棄される。
    fn bump_generation(state: &mut WindowState) -> crate::application::preview::PreviewTarget {
        let g = &mut state.ui.layout_state.preview_generation;
        g.0 = g.0.wrapping_add(1);
        *g
    }

    /// 現在の要求を無効化する（世代を進め、in-flight ジョブをキャンセルする）。対象なしへの
    /// 遷移で、キュー済み・実行中の旧ジョブ結果が採用されないようにする。
    ///
    /// `pub` だったのは `QuickLookController` が閉じるときに呼んでいたためで、#1531 でその
    /// 呼び出し元ごと無くなったので私有へ戻した。
    fn invalidate(state: &mut WindowState) {
        Self::bump_generation(state);
        Self::cancel_in_flight(state);
        // 表示していたテキストはもう対象ではないので、文字コードの指定も一緒に捨てる（#1361）。
        Self::forget_text_source(state);
    }

    /// ホスト未生成なら生成する。配色は生成時点のテーマから導出して渡す（#1109）。以降のテーマ
    /// 変更は `LayoutController::apply_theme_all` が `PreviewHost::apply_theme` で配る。
    fn ensure_host(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.preview_host.is_none() {
            let colors = PreviewColors::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.is_dark(),
            );
            if let Ok(mut host) = PreviewHost::create(window, colors) {
                // 見出しの文言と映すタブ（起動時の復元で詳細タブが保存されていた場合を含む）。
                host.set_tab_labels(
                    crate::fl!("info-tab-details"),
                    crate::fl!("info-tab-preview"),
                );
                host.set_tab(state.ui.layout_state.side_pane_tab);
                state.ui.ui_components.preview_host = Some(host);
            }
        }
    }

    /// in-flight プレビュージョブがあればキャンセルする。
    fn cancel_in_flight(state: &mut WindowState) {
        if let Some(old) = state.ui.layout_state.preview_in_flight.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// ホストへメッセージ（淡色中央）を表示する。
    fn show_message(state: &mut WindowState, message: String) {
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Message(message));
        }
    }

    /// クライアント全体でレイアウトし直す（ホストの配置/表示はレイアウトが担う）。
    fn relayout(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window_layout::MainWindowLayout;
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// 解決結果を描画内容へ変換する（i18n はここで済ませ、コンポーネントは i18n 非依存に保つ）。
    fn map_result(result: PreviewResult) -> PreviewContent {
        match result {
            PreviewResult::Image(bmp) => PreviewContent::Image(bmp),
            // 通常はここへ来ない（テキストは `handle_preview_ready` が復号元ごと憶えるため
            // 手前で分岐する）。到達しても同じ本文になるよう、整形は `text_body` に一本化する。
            // ここは `WindowState` を持たないので、注記は「まだ読める」側で出す（#2002）——
            // 全文の上限まで読んだ結果がこの経路へ来ることは無い。
            PreviewResult::Text(t) => PreviewContent::Text(Self::text_body(t, true)),
            // OS の IPreviewHandler でホストする（PDF 等、#849）。実ホスティングは PreviewHost が
            // ワーカースレッドに行わせ（#1363）、失敗時・無応答時は同梱のフォールバック
            // （メタ表示）へ落とす。
            PreviewResult::Handler(h) => {
                let unresponsive = crate::application::preview::PreviewMeta {
                    reason: MetaReason::HandlerUnresponsive,
                    ..h.fallback_meta.clone()
                };
                PreviewContent::Handler {
                    clsid: h.clsid,
                    file_path: h.file_path,
                    tempdir: h._tempdir,
                    loading: crate::fl!("preview-loading"),
                    fallback: Box::new(Self::meta_content_unlogged(h.fallback_meta)),
                    unresponsive_fallback: Box::new(Self::meta_content_unlogged(unresponsive)),
                }
            }
            PreviewResult::Meta(m) => Self::meta_content(m),
        }
    }

    /// 表示する本文（末尾の「…（以下省略）」注記まで）。初回表示と文字コード指定後の再表示
    /// （#1361）で同じ整形を通す。
    ///
    /// `can_load_more` は「本文をすべて読み込む」でまだ先が読めるか（#2002）。**注記の文言を
    /// 分けるのは、行き止まりに「全部読めます」と書かないため**——全文の上限でも切れている
    /// ファイルは、何度読み直しても同じところで止まる。
    fn text_body(text: PreviewText, can_load_more: bool) -> String {
        let mut body = text.text;
        if text.truncated {
            body.push_str("\n\n");
            body.push_str(&if can_load_more {
                crate::fl!("preview-truncated")
            } else {
                crate::fl!("preview-truncated-full")
            });
        }
        body
    }

    /// 「本文をすべて読み込む」でまだ先が読めるか（#2002）。
    ///
    /// 判断の材料は**いま投入してある要求の上限**で、打ち切りの有無ではない。全文の上限で
    /// 読んだうえで切れているなら、読み直しても同じ位置で止まる。要求を憶えていない
    /// （テキストを映していない）ときは、注記も出ないので値は使われない。
    fn can_load_more(state: &WindowState) -> bool {
        state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .is_some_and(|r| r.text_limit < TEXT_PREVIEW_FULL_LIMIT_BYTES)
    }

    /// メタ情報を描画内容（`PreviewContent::Meta`）へ変換する（i18n 済み）。フォールバック表示と
    /// 通常のメタ表示で共有する。
    fn meta_content(m: crate::application::preview::PreviewMeta) -> PreviewContent {
        // 実機検証の観測点（`RUST_LOG=debug`）。メタ表示の文言は自前描画で、外からは読めない。
        log::debug!(
            "preview: meta fallback reason={:?} path={}",
            m.reason,
            m.path.display()
        );
        Self::meta_content_unlogged(m)
    }

    /// [`Self::meta_content`] のうち、ログを出さない本体。ハンドラーへ**預けるだけ**の
    /// フォールバック（#1363。出すかどうかはホストが決め、出したときにホストがログを出す）は
    /// こちらで組む——組んだ時点でログを出すと、映していないメタ表示を観測点が報告する。
    fn meta_content_unlogged(m: crate::application::preview::PreviewMeta) -> PreviewContent {
        let reason = match m.reason {
            MetaReason::Unsupported => crate::fl!("preview-meta-unsupported"),
            MetaReason::TooLarge => crate::fl!("preview-meta-too-large"),
            MetaReason::DecodeFailed => crate::fl!("preview-meta-failed"),
            MetaReason::HandlerUnresponsive => crate::fl!("preview-meta-handler-unresponsive"),
            MetaReason::ArchivePasswordRequired { archive } => {
                crate::fl!(
                    "preview-meta-archive-password-required",
                    name = archive.as_str()
                )
            }
            MetaReason::ArchivePasswordIncorrect { archive } => {
                crate::fl!(
                    "preview-meta-archive-password-incorrect",
                    name = archive.as_str()
                )
            }
        };
        let lines = vec![reason, format_size(m.size)];
        // 実ファイル（非仮想）のみシステムアイコンを引ける。
        let icon_path = (!m.is_virtual).then(|| m.path.clone());
        PreviewContent::Meta {
            icon_path,
            title: safe_title(m.display_name),
            lines,
        }
    }
}

/// プレビューの**見出し**に出す名前を無害化する（#1987）。
///
/// 効かせるのは見出しだけで、[`PreviewContent::Text`] の本文には通さない。あちらはファイルの
/// 中身で、正当な右横書きの文書が双方向制御文字を持っている——本文まで開くと `<U+202B>` が
/// 散らばった読めない塊になる。`text_draw::draw_text` へ一律に仕込めない理由がここにある。
///
/// 呼ばれるのは選択が変わったときだけなので、確保の有無は測るまでもない。
fn safe_title(name: String) -> String {
    crate::domain::suspicious_name::display_safe(&name).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;

    /// #1987: 詳細ストリップの見出し（ファイル名）で双方向制御文字を開く。
    ///
    /// 本文（[`PreviewContent::Text`]）には通さない。あちらはファイルの中身で、正当な
    /// 右横書きの文書が双方向制御文字を持っている——見出しと本文を同じ関数で塗ると、
    /// アラビア語やヘブライ語の文書が `<U+202B>` の散らばった塊になる。
    #[test]
    fn the_preview_heading_opens_bidi_controls() {
        let details = PreviewController::build_details(&crate::domain::file_system::FileItem::new(
            "photo\u{202E}gnp.exe".to_string(),
            std::path::PathBuf::from("photo\u{202E}gnp.exe"),
            crate::domain::file_system::FileType::File,
            1,
            None,
            0,
        ));
        assert_eq!(details.title, "photo<U+202E>gnp.exe");
    }
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item, push_second_pane,
    };

    /// ポップアップの並びと index → 指定の対応が一致していること（#1361）。
    ///
    /// ずれると「選んだのと違う文字コードで読み直す」形で現れ、しかも化けたまま表示されるので
    /// 気付きにくい。`show_encoding_menu` が項目を積む式（先頭に自動判別、以降
    /// [`TextEncoding::MENU_CANDIDATES`] の順）と同じ形でなぞる。
    #[test]
    fn encoding_index_matches_the_popup_order() {
        assert_eq!(PreviewController::encoding_for_index(0), Some(None));
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            assert_eq!(
                PreviewController::encoding_for_index(index + 1),
                Some(Some(*encoding)),
                "index {} は {} を指すこと",
                index + 1,
                encoding.label()
            );
        }
    }

    /// 候補の末尾より後ろの index は何も指さないこと。帯（16 枠）は候補より広いので、
    /// 帯の中でも候補の無い index が届きうる。
    #[test]
    fn index_beyond_the_candidates_selects_nothing() {
        assert_eq!(
            PreviewController::encoding_for_index(TextEncoding::MENU_CANDIDATES.len() + 1),
            None
        );
        assert_eq!(
            PreviewController::encoding_for_index(menu::ENCODING_CMD_CAPACITY - 1),
            None
        );
    }

    /// ポップアップに積む id が帯へ収まること（#1361）。溢れると末尾の候補の id が隣の帯へ
    /// はみ出し、`command_bands_are_mutually_disjoint` が守る境界の外で誤発火する。
    #[test]
    fn every_popup_item_stays_inside_the_band() {
        let last_id = menu::ENCODING_CMD_FIRST + TextEncoding::MENU_CANDIDATES.len();
        assert!(
            last_id <= menu::ENCODING_CMD_LAST,
            "候補 {} 件（＋自動判別）が帯（{:#x}..={:#x}）へ収まらない",
            TextEncoding::MENU_CANDIDATES.len(),
            menu::ENCODING_CMD_FIRST,
            menu::ENCODING_CMD_LAST
        );
        assert_eq!(
            menu::encoding_cmd_index(last_id),
            Some(TextEncoding::MENU_CANDIDATES.len())
        );
    }

    // ─── フォルダー移動への追随（#1569）───────────────────────────────────

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// プレビューを開いた状態を作る。ホストは生成しない（描画先が無くても、何を出す対象に
    /// したかは `preview_shown` に出る）。
    fn state_with_preview_open() -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state
    }

    // ─── 本文の全文読み込み（#2002）─────────────────────────────────────

    /// 「打ち切られたテキストを映している」状態を組む。`limit` はその本文を読んだときの上限。
    fn state_showing_truncated_text(limit: usize) -> WindowState {
        let mut state = state_with_preview_open();
        let fs = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_fs();
        state.ui.layout_state.preview_request = Some(PreviewRequest {
            fs,
            path: std::path::PathBuf::from("C:\\big.log"),
            display_name: "big.log".to_string(),
            file_type: FileType::File,
            size: 99_999_999,
            is_virtual: false,
            text_limit: limit,
        });
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            raw: std::sync::Arc::from(&b"abc"[..]),
            truncated: true,
            encoding: TextEncoding::Utf8,
            detected: TextEncoding::Utf8,
        });
        state
    }

    fn request_limit(state: &WindowState) -> Option<usize> {
        state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .map(|r| r.text_limit)
    }

    /// 全文読み込みは**同じ要求を大きい上限で投げ直す**。
    ///
    /// 上限を積み替えていないと、読み直しても同じ 256KiB が返る。しかも `truncated` は正しく
    /// 立ち続けるので、注記の見た目だけでは「押しても何も起きない」に見えない。
    #[test]
    fn loading_the_whole_text_reissues_the_request_with_the_larger_limit() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));
        assert_ne!(
            state.ui.layout_state.preview_generation, before,
            "投げ直したなら世代が進んでいること（進めないと遅延到着の旧結果を採ってしまう）"
        );
    }

    /// 打ち切られていない本文では投げ直さない（読み直しても 1 文字も増えない）。
    #[test]
    fn a_body_that_is_not_truncated_is_not_reissued() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        if let Some(source) = state.ui.layout_state.preview_text_source.as_mut() {
            source.truncated = false;
        }
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_LIMIT_BYTES));
        assert_eq!(state.ui.layout_state.preview_generation, before);
    }

    /// **既に全文の上限で読んだうえで切れている本文も投げ直さない。**
    ///
    /// ここを塞がないと、押すたびに同じ 8MiB を読み直して同じ位置で切れる——押した費用
    /// （読み取り＋復号＋UI スレッドでの流し込み）だけを払って表示は 1 文字も変わらない。
    #[test]
    fn a_body_already_read_at_the_full_limit_is_not_reissued() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_FULL_LIMIT_BYTES);
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(state.ui.layout_state.preview_generation, before);
    }

    /// 手で選んだ文字コード（#1361）は全文読み込みを跨いで残る。
    ///
    /// 同じファイルの読み直しなので、Shift_JIS を選んだ直後に全文を読んだだけで自動判別へ
    /// 戻るのは指定の取り消しに見える。**預けるのは投入時、戻すのは結果の到着時**なので
    /// 両端を続けてなぞる。
    #[test]
    fn a_manual_encoding_survives_loading_the_whole_text() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        PreviewController::load_full_text(&mut state);
        assert_eq!(
            state.ui.layout_state.preview_pending_encoding,
            Some(TextEncoding::ShiftJis),
            "投入時に預けること（`forget_text_source` が現在の指定を捨てるので、預けないと消える）"
        );

        // 全文の結果が届いた体で受ける。世代は投げ直しで進んでいるので、いまの値を使う。
        let payload = crate::application::job_manager::PreviewReadyPayload {
            job_id: crate::application::job_manager::JobId::from_raw(1),
            target: state.ui.layout_state.preview_generation,
            result: PreviewResult::Text(preview::decode_text_prefix(
                b"abc",
                false,
                DecodeOptions::default(),
            )),
        };
        PreviewController::handle_preview_ready(&mut state, payload);

        assert_eq!(
            state.ui.layout_state.preview_encoding_override,
            Some(TextEncoding::ShiftJis),
            "届いた側で戻すこと"
        );
        assert_eq!(
            state.ui.layout_state.preview_pending_encoding, None,
            "一度使った引き継ぎは持ち越さない（次の選択の表示に効いてしまう）"
        );
    }

    // ─── 画像プレビューの操作（#1488）───────────────────────────────────────

    /// **6 つの id が 6 つの操作へ 1 対 1 で写る。**
    ///
    /// 2 つの id が同じ操作を指していても（右回転の行に左回転を書いても）コンパイルは通り、
    /// メニューも普通に開く。押して初めて「右のつもりが左へ回る」と分かる種類の間違いなので、
    /// ここで全単射を固定する。
    #[test]
    fn each_image_menu_id_maps_to_its_own_operation() {
        let pairs = [
            (menu::IDM_PREVIEW_ROTATE_LEFT, ImageOp::RotateLeft),
            (menu::IDM_PREVIEW_ROTATE_RIGHT, ImageOp::RotateRight),
            (menu::IDM_PREVIEW_FLIP_HORIZONTAL, ImageOp::FlipHorizontal),
            (menu::IDM_PREVIEW_FLIP_VERTICAL, ImageOp::FlipVertical),
            (menu::IDM_PREVIEW_ZOOM_ACTUAL, ImageOp::ActualSize),
            (menu::IDM_PREVIEW_ZOOM_FIT, ImageOp::Fit),
        ];
        for (id, expected) in pairs {
            assert_eq!(
                PreviewController::image_op_for_command(id),
                Some(expected),
                "id={id}"
            );
        }
        // 写る先が重なっていない（＝2 つの項目が同じ操作になっていない）。
        let mut ops: Vec<ImageOp> = pairs.iter().map(|(_, op)| *op).collect();
        let before = ops.len();
        ops.dedup();
        assert_eq!(ops.len(), before, "同じ操作を指す id がある");
    }

    /// **画像以外のプレビュー項目は画像操作へ落ちない。**
    ///
    /// とくに「画像をコピー」は別の枝（[`PreviewController::copy_image`]）が拾う。ここへ
    /// 混ざると、コピーのつもりで押した項目が絵を回すだけになる。
    #[test]
    fn the_other_preview_commands_are_not_image_operations() {
        for id in [
            menu::IDM_PREVIEW_COPY_IMAGE,
            menu::IDM_PREVIEW_LOAD_FULL,
            menu::IDM_PREVIEW_ENCODING,
            menu::ENCODING_CMD_FIRST,
            menu::ENCODING_CMD_FIRST + 1,
            menu::IDM_PREVIEW_SLIDESHOW,
        ] {
            assert_eq!(
                PreviewController::image_op_for_command(id),
                None,
                "id={id} は画像操作ではない"
            );
        }
    }

    // ─── プレビューの送り（#1408）─────────────────────────────────────────

    /// プレビューの右クリックメニューから選んだ送りコマンドが、`apply_preview_menu_choice`
    /// を経由して実際にカーソルを動かすところまで届くこと。
    ///
    /// このメニューは `popup_host` が選ばれた `cmd` を直接返す作りで `WM_COMMAND` を通らない
    /// （`command_handler/view.rs` の腕とはディスパッチ経路が別）ため、
    /// `apply_preview_menu_choice` 側の分岐が落ちていると、右クリックから選んでも何も起きない。
    #[test]
    fn the_context_menu_ids_reach_the_advance() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        selection_changed(&mut state);
        let opened_at = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_NEXT,
            opened_at,
        );

        assert_eq!(
            focused_index(&state),
            Some(1),
            "IDM_PREVIEW_NEXT がカーソルを次のファイルへ送ること"
        );
    }

    // ─── スライドショーの開始/停止（#2015）─────────────────────────────────

    /// スライドショーの開始/停止は世代の関門より前にあるので、開いている間に世代が
    /// 進んでいても選択が効くこと。
    ///
    /// **`apply_preview_menu_choice` の世代チェックの後ろへ置くと落ちる**——走行中は tick の
    /// たびに世代が進むので、後ろに置くと右クリックから二度と止められなくなる。
    #[test]
    fn the_slideshow_menu_choice_survives_a_generation_change() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("first.txt")], "first.txt");
        selection_changed(&mut state);
        let opened_at = state.ui.layout_state.preview_generation;
        // 開いている間に世代が進んだ、を作る。
        PreviewController::bump_generation(&mut state);
        assert_ne!(
            state.ui.layout_state.preview_generation, opened_at,
            "前提: 世代が進んでいる"
        );

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_SLIDESHOW,
            opened_at,
        );

        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "世代が変わっていても開始/停止は効くこと"
        );
    }

    // ─── ポップアップを開いてから閉じるまでの入れ替わり（PR#2008 レビュー P2）─────

    /// メニューを開いた時点のプレビューに対してなら、選んだ操作が効く。
    #[test]
    fn a_menu_choice_applies_to_the_preview_it_was_opened_for() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_LOAD_FULL,
            opened_at,
        );

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));
    }

    /// **開いている間にプレビューが入れ替わったら、選んだ操作は捨てる。**
    ///
    /// ポップアップはモーダルループで、開いている間 `AppMessage` は再入する（#1725）。
    /// ファイル監視の一覧差し替えなどで対象が B へ移った後に A のメニューの選択を通すと、
    /// 頼んでいない B を 8MiB まで読み直す I/O と UI 停止が起きる。
    #[test]
    fn a_menu_choice_is_dropped_when_the_preview_changed_while_it_was_open() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;
        // メニューを開いている間に別のプレビューへ入れ替わった、を作る（世代が進む）。
        PreviewController::bump_generation(&mut state);
        let after_swap = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_LOAD_FULL,
            opened_at,
        );

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "入れ替わった後のプレビューを全文で読み直してはならない"
        );
        assert_eq!(
            state.ui.layout_state.preview_generation, after_swap,
            "投げ直していないので世代も動かないこと"
        );
    }

    /// 文字コードの指定（#1361）も同じ関門を通る。A で選んだ文字コードが B に効かない。
    #[test]
    fn an_encoding_choice_is_dropped_when_the_preview_changed_while_it_was_open() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;
        PreviewController::bump_generation(&mut state);

        // 並びの先頭（自動判別）ではなく具体的な文字コードを選んだことにする。
        let cmd = menu::ENCODING_CMD_FIRST + 1;
        assert_eq!(
            menu::encoding_cmd_index(cmd).and_then(PreviewController::encoding_for_index),
            Some(Some(TextEncoding::MENU_CANDIDATES[0])),
            "テストが叩く id が文字コードの選択であること"
        );

        PreviewController::apply_preview_menu_choice(&mut state, HWND::default(), cmd, opened_at);

        assert_eq!(
            state.ui.layout_state.preview_encoding_override, None,
            "入れ替わった後のプレビューへ、前の対象で選んだ文字コードを効かせてはならない"
        );
    }

    /// 対象が変わったら要求も忘れる。
    ///
    /// **要求だけ残すと「本文をすべて読み込む」が前のファイルを読みに行く**——復号元
    /// （`preview_text_source`）の有無で入口は塞がるが、そこを通れる組み合わせを作らない。
    #[test]
    fn forgetting_the_text_source_also_forgets_the_request() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_pending_encoding = Some(TextEncoding::ShiftJis);

        PreviewController::forget_text_source(&mut state);

        assert!(state.ui.layout_state.preview_request.is_none());
        assert!(state.ui.layout_state.preview_pending_encoding.is_none());
    }

    /// 打ち切りの注記は**続きが読めるかどうかで文言が変わる**。
    ///
    /// 行き止まり（全文の上限でも切れている）に「すべて読み込む」と書くと、押しても何も
    /// 変わらない操作へ誘導することになる。
    #[test]
    fn the_truncation_notice_tells_whether_there_is_more_to_load() {
        crate::tests::i18n::init_i18n();
        let text = || preview::decode_text_prefix(b"abc", true, DecodeOptions::default());
        let more = PreviewController::text_body(text(), true);
        let stop = PreviewController::text_body(text(), false);

        assert!(more.ends_with(&crate::fl!("preview-truncated")));
        assert!(stop.ends_with(&crate::fl!("preview-truncated-full")));
        assert_ne!(more, stop, "行き止まりと続きありで同じ注記を出さないこと");
    }

    /// 打ち切っていない本文には注記を足さない。
    #[test]
    fn a_complete_body_carries_no_notice() {
        let text = preview::decode_text_prefix(b"abc", false, DecodeOptions::default());
        assert_eq!(PreviewController::text_body(text, true), "abc");
    }

    /// `can_load_more` が見るのは**いま投入してある要求の上限**で、打ち切りの有無ではない。
    #[test]
    fn can_load_more_reads_the_limit_of_the_request_in_flight() {
        let state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        assert!(PreviewController::can_load_more(&state));

        let state = state_showing_truncated_text(TEXT_PREVIEW_FULL_LIMIT_BYTES);
        assert!(!PreviewController::can_load_more(&state));

        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_request = None;
        assert!(
            !PreviewController::can_load_more(&state),
            "要求を憶えていなければ「まだ読める」とは言えない"
        );
    }

    /// フォルダー移動 1 回ぶん: 一覧を差し替え、`target` の行へカーソルを置く。
    fn navigate(state: &mut WindowState, items: Vec<FileItem>, target: &str) {
        DirectoryListingController::apply_items_to_pane(state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
    }

    /// 実機で**カーソルを動かしたとき**に飛ぶ通知（`ILVN_COMMAND_TARGET_CHANGED` →
    /// `listview_notify_handler`）の受け口を模す。この経路が生きていることが #1569 の前提
    /// （生きていても一覧の差し替えでは飛ばない）なので、テストでも同じ順序でなぞる。
    fn selection_changed(state: &mut WindowState) {
        PreviewController::update_for_selection(state, 0);
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    fn shown(state: &WindowState) -> &PreviewShown {
        state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("プレビュー表示中なら対象が決まっているはず")
    }

    /// 移動前後でカーソルの表示 index が一致しても、プレビューが移動先の対象へ変わること
    /// （#1569 の再現。実機では `IDM_NAV_UP` で 2/2 回再現した）。
    ///
    /// 選択経路の通知（`ILVN_COMMAND_TARGET_CHANGED`）は `CommandTargetSummary` の差分でしか
    /// 飛ばず、要約は表示 index しか持たない。**index が一致する移動では 1 度も飛ばない**ので、
    /// 一覧の差し替え側で追随できていないと移動前のファイルが残る。
    #[test]
    fn preview_follows_the_new_listing_even_when_the_cursor_index_is_unchanged() {
        let mut state = state_with_preview_open();

        // 子フォルダー `zsub`: 表示 index 1 の inner.txt にカーソル。
        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        // 実機では `↓` でカーソルを載せた時点で通知が飛び、ここが inner.txt になる。
        selection_changed(&mut state);
        assert_eq!(focused_index(&state), Some(1));
        assert!(
            matches!(shown(&state), PreviewShown::File { name, .. } if name == "inner.txt"),
            "移動前は inner.txt を出しているはず: {:?}",
            shown(&state)
        );

        // 親フォルダーへ戻る: 表示 index 1 は zsub（フォルダー）。
        navigate(&mut state, vec![mk_item("a.txt"), dir_item("zsub")], "zsub");
        assert_eq!(
            focused_index(&state),
            Some(1),
            "再現条件: 移動前後でカーソルの表示 index が一致すること"
        );
        assert!(
            matches!(shown(&state), PreviewShown::Folder { name, .. } if name == "zsub"),
            "移動先の zsub のフォルダー情報へ変わるべき（移動前の inner.txt が残ってはいけない）: {:?}",
            shown(&state)
        );
    }

    /// 同じ対象のままの再列挙（F5 / ファイル監視）ではプレビューを作り直さないこと。
    ///
    /// 作り直すと「読み込み中」が毎回挟まるうえ、文字コードの手動指定（#1361）が解除される。
    /// 世代（`preview_generation`）は生成・無効化のどちらでも進むので、進んでいないことが
    /// 「ジョブを投げ直していない」の観測点になる。
    #[test]
    fn re_listing_the_same_folder_does_not_regenerate_the_preview() {
        let mut state = state_with_preview_open();
        let items = || vec![mk_item("x.txt"), mk_item("inner.txt")];

        navigate(&mut state, items(), "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        // 手動指定を張った状態（表示中のテキストに対する #1361 の救済）を作る。
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(&mut state, items(), "inner.txt");

        assert_eq!(
            state.ui.layout_state.preview_generation, generation,
            "同じ対象なのでプレビュー要求を投げ直さないこと"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override,
            Some(TextEncoding::ShiftJis),
            "同じファイルを見続けているあいだは文字コードの手動指定（#1361）が残ること"
        );
    }

    /// 対象が変われば（同じフォルダー内でカーソルが動いた等）作り直すこと。
    /// 上のテストだけだと「常に何もしない」実装でも緑になる。
    #[test]
    fn moving_to_another_file_regenerates_the_preview() {
        let mut state = state_with_preview_open();

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        let generation = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "x.txt",
        );

        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "別のファイルへ移ったのでプレビューを出し直すこと"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override, None,
            "表示対象が変わったら文字コードの手動指定は解除されること（#1361）"
        );
    }

    /// **選択由来の投入は既定の上限で読む**（#2002）。
    ///
    /// ここがこの機能の存在理由そのものである。本文を EDIT へ載せる費用は UI スレッドで
    /// 約 93 ms/MiB（実測）あり、この経路は**選択を 1 つ動かすたびに**通る——`show_file` が
    /// 積む上限を全文側へ書き換えると、一覧を矢印で流すだけで毎回 0.7 秒止まる。定数を
    /// 差し替えても他のテストは 1 つも赤くならないので、ここで名指しで固定する。
    #[test]
    fn a_selection_driven_preview_reads_only_the_default_limit() {
        let mut state = state_with_preview_open();

        navigate(&mut state, vec![mk_item("x.txt")], "x.txt");

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "選択で投入する要求は既定の上限で読むこと"
        );
    }

    // ─── 自動読み込みの除外（#1471）───────────────────────────────────────

    fn exclude(state: &mut WindowState, patterns: &[&str]) {
        state.ui.layout_state.preview_exclusion =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(patterns);
    }

    fn deferred_name(state: &WindowState) -> Option<&str> {
        state
            .ui
            .layout_state
            .preview_deferred
            .as_ref()
            .map(|r| r.display_name.as_str())
    }

    /// 除外に当たるファイルを選んでも生成要求を投げず、預けるだけにする（#1471 の本体）。
    ///
    /// `preview_request` は `submit_preview` だけが入れるので、`None` のままであることが
    /// 「読み込みを始めていない」の観測点になる。
    #[test]
    fn an_excluded_file_submits_no_preview_job() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);

        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");

        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "除外したファイルの要求を投げてはいけない"
        );
        assert_eq!(
            deferred_name(&state),
            Some("a.pdf"),
            "読み込む操作のために預けておく"
        );
        assert!(
            matches!(shown(&state), PreviewShown::File { name, .. } if name == "a.pdf"),
            "対象の同一性は除外の有無によらずそのファイル: {:?}",
            shown(&state)
        );
    }

    /// 除外に当たらないファイルは従来どおり投げる。上のテストだけだと「常に投げない」
    /// 実装でも緑になる。
    #[test]
    fn a_file_outside_the_exclusion_is_still_submitted() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);

        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");

        assert!(state.ui.layout_state.preview_request.is_some());
        assert_eq!(deferred_name(&state), None);
    }

    /// 「読み込む」は預けた要求をそのまま投げる。
    #[test]
    fn loading_an_excluded_file_submits_the_deferred_request() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");

        PreviewController::load_excluded(&mut state);

        let request = state.ui.layout_state.preview_request.as_ref();
        assert_eq!(
            request.map(|r| r.display_name.as_str()),
            Some("a.pdf"),
            "預けた要求が投げられること"
        );
        assert_eq!(
            request.map(|r| r.text_limit),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "読み込みは選択由来と同じ既定の上限で読む（全文ではない）"
        );
        assert_eq!(deferred_name(&state), None, "投げたら預かりは空になる");
    }

    /// 除外したファイルから別のファイルへ移ったら預かりを捨てる。残すと、後から押した
    /// 「読み込む」が前のファイルを読みに行く。
    #[test]
    fn moving_off_an_excluded_file_forgets_the_deferred_request() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        let items = || vec![mk_item("a.pdf"), dir_item("sub")];
        navigate(&mut state, items(), "a.pdf");
        assert_eq!(deferred_name(&state), Some("a.pdf"));

        navigate(&mut state, items(), "sub");

        assert_eq!(deferred_name(&state), None);
    }

    /// 設定変更で除外を外したら、選び直さなくても同じファイルを読み込む。同一性
    /// （`preview_shown`）は除外の有無を含まないので、落とさないと「同じ対象」で弾かれる。
    #[test]
    fn removing_the_exclusion_loads_the_file_without_reselecting_it() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        assert!(state.ui.layout_state.preview_request.is_none());

        PreviewController::apply_config(&mut state, &crate::domain::config::AppConfig::default());

        assert!(
            state.ui.layout_state.preview_request.is_some(),
            "除外を外したら読み込まれること"
        );
    }

    /// 設定変更が除外を変えないなら出し直さない（世代が進まない）。テーマ変更などの
    /// 無関係な OK のたびに「読み込み中」が挟まるのを防ぐ。
    #[test]
    fn an_unrelated_settings_change_does_not_regenerate_the_preview() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        let generation = state.ui.layout_state.preview_generation;

        PreviewController::apply_config(&mut state, &crate::domain::config::AppConfig::default());

        assert_eq!(state.ui.layout_state.preview_generation, generation);
    }

    /// 除外した場所のフォルダーはアイコンを引かない（描画時の `SHGetFileInfoW` が低速な
    /// 共有で UI スレッドを止める）。名前のパターンはフォルダーに効かない。
    #[test]
    fn a_folder_in_an_excluded_place_draws_no_icon() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &[r"\\*", "*.pdf"]);

        let unc = std::path::Path::new(r"\\nas\share\photos");
        assert_eq!(PreviewController::folder_icon_path(&state, unc), None);
        let local = std::path::Path::new(r"C:\old.pdf");
        assert_eq!(
            PreviewController::folder_icon_path(&state, local),
            Some(local.to_path_buf())
        );
    }

    /// 書庫の中のファイルは、書庫ファイルの場所でも照合する。エントリの `path` は書庫内の
    /// 相対パスなので、それだけだと `L:\*` に当たらず、外したはずのドライブの書庫を展開しに行く。
    #[test]
    fn a_file_inside_an_archive_in_an_excluded_place_is_held_back() {
        let exclusion =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[r"L:\*"]);
        let entry = std::path::Path::new("inner/a.png");
        let on_nas = VirtualPath::from_archive(
            std::path::PathBuf::from(r"L:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(PreviewController::holds_back(
            &exclusion, &on_nas, entry, "a.png"
        ));
        // ネストした書庫も最外の実体で照合する。
        let nested =
            VirtualPath::enter_archive(&on_nas, std::path::PathBuf::from("inner/deep.zip"));
        assert!(nested.is_in_archive());
        assert!(PreviewController::holds_back(
            &exclusion, &nested, entry, "a.png"
        ));

        let local = VirtualPath::from_archive(
            std::path::PathBuf::from(r"C:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(!PreviewController::holds_back(
            &exclusion, &local, entry, "a.png"
        ));
    }

    /// 接続型 FS の行は、接続先を含む URL でも照合する（#2435）。行の `path` はサーバー上の
    /// 絶対パスでホストを持たないので、`holds_back` が URL を組まないとサーバー単位の
    /// パターンが全接続先で外れる。別の接続先には当たらないこと。
    #[test]
    fn a_file_on_an_excluded_connection_host_is_held_back() {
        let cases = [
            (
                "sftp://*@nas.local:*",
                "sftp://alice@nas.local:22/home/alice",
                "sftp://alice@other.local:22/home/alice",
                "/home/alice/a.txt",
            ),
            (
                "ftp://nas.local:*",
                "ftp://nas.local:21/pub",
                "ftp://other.local:21/pub",
                "/pub/a.txt",
            ),
            (
                "davs://*@nas.local:*",
                "davs://alice@nas.local:443/dav",
                "davs://alice@other.local:443/dav",
                "/dav/a.txt",
            ),
            (
                "s3://*@s3.nas.local:*",
                "s3://AKIA@s3.nas.local:443/bucket",
                "s3://AKIA@s3.other.local:443/bucket",
                "/bucket/a.txt",
            ),
        ];
        for (pattern, excluded, other, row) in cases {
            let exclusion =
                crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[pattern]);
            let excluded = VirtualPath::from_string(excluded);
            let other = VirtualPath::from_string(other);
            assert!(excluded.is_connection(), "{excluded:?}");
            assert!(other.is_connection(), "{other:?}");
            let row = std::path::Path::new(row);
            assert!(
                PreviewController::holds_back(&exclusion, &excluded, row, "a.txt"),
                "{pattern} は {excluded:?} に当たるべき"
            );
            assert!(
                !PreviewController::holds_back(&exclusion, &other, row, "a.txt"),
                "{pattern} は {other:?} に当たってはならない"
            );
        }
    }

    /// 接続先を指すパターンは祖先として配下に当たり、デコード済みの名前（アドレスバーの形）で
    /// 書いても当たる。正規 URL（パーセントエンコード済み）に照合すると `写真` が外れる。
    #[test]
    fn a_connection_folder_pattern_covers_its_subtree_in_the_displayed_form() {
        let exclusion = crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[
            "sftp://alice@NAS.local:22/home/alice/写真",
        ]);
        let folder = VirtualPath::from_string("sftp://alice@nas.local:22/home/alice/写真/2024");
        assert!(PreviewController::holds_back(
            &exclusion,
            &folder,
            std::path::Path::new("/home/alice/写真/2024/a.png"),
            "a.png"
        ));
        let sibling = VirtualPath::from_string("sftp://alice@nas.local:22/home/alice/写真2");
        assert!(!PreviewController::holds_back(
            &exclusion,
            &sibling,
            std::path::Path::new("/home/alice/写真2/a.png"),
            "a.png"
        ));
    }

    /// 接続型 FS を基点にした検索結果の行も、基点から所在を組んで照合する。カレントは
    /// `search://` なので、基点を見ないと接続先が分からない。
    #[test]
    fn a_search_row_on_an_excluded_connection_host_is_held_back() {
        let exclusion = crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[
            "sftp://*@nas.local:*",
        ]);
        let search = |base: &str| VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(base)),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        };
        let row = std::path::Path::new("/home/alice/sub/a.txt");
        assert!(PreviewController::holds_back(
            &exclusion,
            &search("sftp://alice@nas.local:22/home/alice"),
            row,
            "a.txt"
        ));
        assert!(!PreviewController::holds_back(
            &exclusion,
            &search("sftp://alice@other.local:22/home/alice"),
            row,
            "a.txt"
        ));
    }

    /// URL 形のパターンはローカル・UNC・書庫に当たらず、従来のパスだけのパターン（`/home/*`）は
    /// 従来どおりどの接続先の同名パスにも当たる。
    #[test]
    fn connection_url_patterns_leave_other_places_as_they_were() {
        let url_only =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&["sftp://*"]);
        let local = VirtualPath::from_string(r"C:\work");
        assert!(!PreviewController::holds_back(
            &url_only,
            &local,
            std::path::Path::new(r"C:\work\a.txt"),
            "a.txt"
        ));
        let unc = VirtualPath::from_string(r"\\nas\share");
        assert!(!PreviewController::holds_back(
            &url_only,
            &unc,
            std::path::Path::new(r"\\nas\share\a.txt"),
            "a.txt"
        ));
        let archive = VirtualPath::from_archive(
            std::path::PathBuf::from(r"C:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(!PreviewController::holds_back(
            &url_only,
            &archive,
            std::path::Path::new("inner/a.png"),
            "a.png"
        ));

        let path_only =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&["/home/*"]);
        for host in ["nas.local", "other.local"] {
            let folder = VirtualPath::from_string(&format!("sftp://alice@{host}:22/home/alice"));
            assert!(PreviewController::holds_back(
                &path_only,
                &folder,
                std::path::Path::new("/home/alice/a.txt"),
                "a.txt"
            ));
        }
    }

    /// 除外の変更が、いま映しているファイルの判定を変えないなら出し直さない。手で読み込んだ
    /// ファイル（旧除外でも当たる）に無関係なパターンを足しても、案内文へ戻さない。
    #[test]
    fn an_unrelated_exclusion_change_keeps_a_manually_loaded_file() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        PreviewController::load_excluded(&mut state);
        // 画像・PDF などテキスト以外の結果が届いた後の状態（`handle_preview_ready` は
        // 非テキストで `forget_text_source` を呼び、要求を忘れる）。要求を判定材料にすると
        // ここで「ファイルを映していない」扱いになり出し直してしまう（PR#2432 レビュー P2）。
        PreviewController::forget_text_source(&mut state);
        assert!(state.ui.layout_state.preview_request.is_none());
        let generation = state.ui.layout_state.preview_generation;

        let config = crate::domain::config::AppConfig {
            preview: Some(crate::domain::config::PreviewConfig {
                excludes: Some(vec!["*.pdf".to_string(), "*.iso".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        PreviewController::apply_config(&mut state, &config);

        assert_eq!(
            state.ui.layout_state.preview_generation, generation,
            "判定が変わらないので出し直さない"
        );
        assert_eq!(deferred_name(&state), None, "案内文（預かり）へ戻さない");
    }

    /// 預けた要求が無いとき・ペインを閉じているときの「読み込む」は何も投げない。
    #[test]
    fn loading_without_a_held_back_file_submits_nothing() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![dir_item("sub")], "sub");
        PreviewController::load_excluded(&mut state);
        assert!(state.ui.layout_state.preview_request.is_none());

        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        state.ui.layout_state.preview_visible = false;
        PreviewController::load_excluded(&mut state);
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "閉じたペインへは投げない"
        );
    }

    /// 全文を読み込んだあと別のファイルへ移ると、既定の上限へ戻る（#2002）。
    ///
    /// 戻らないと「一度でも全文を読んだら、以後どのファイルも全文で読む」になり、上を
    /// 固定した意味が無くなる。
    #[test]
    fn moving_on_after_a_full_load_goes_back_to_the_default_limit() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("big.log")],
            "big.log",
        );
        // 全文読み込みの前提（打ち切られたテキストを映している）を作る。
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            raw: std::sync::Arc::from(&b"abc"[..]),
            truncated: true,
            encoding: TextEncoding::Utf8,
            detected: TextEncoding::Utf8,
        });
        PreviewController::load_full_text(&mut state);
        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("big.log")],
            "x.txt",
        );

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "次のファイルは既定の上限に戻ること"
        );
    }

    /// 背景ペインの再列挙にプレビューを奪わせないこと。プレビューはアクティブペインの選択で
    /// 決まる（`ILVN_GOT_FOCUS` でペインを切り替えたときに初めて相手側を出す）。
    #[test]
    fn a_background_pane_listing_does_not_steal_the_preview() {
        let mut state = state_with_preview_open();
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::MockListView::new()));

        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        selection_changed(&mut state);
        let before = shown(&state).clone();

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            1,
            vec![mk_item("other.txt")],
            Some("other.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");

        assert_eq!(
            shown(&state),
            &before,
            "アクティブペイン（0）の対象を出したままであること"
        );
    }

    /// 生成中に閉じて開き直したら、捨てた対象を投入し直すこと（PR#1582 レビュー P2）。
    ///
    /// 閉じるときの `cancel_in_flight` はジョブを捨てるだけで、ホストには「読み込み中」が
    /// 残る。同一性を持ち越すと開き直しが重複排除で弾かれ、選択が動くまでそのまま固まる。
    #[test]
    fn reopening_the_pane_resubmits_the_target_whose_job_was_cancelled() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        let null_window = HWND(std::ptr::null_mut());

        PreviewController::toggle(&mut state, null_window); // OFF: 生成中のジョブを捨てる
        assert!(!state.ui.layout_state.preview_visible);
        PreviewController::toggle(&mut state, null_window); // ON: 開き直す

        assert!(state.ui.layout_state.preview_visible);
        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "捨てた対象は開き直しで投入し直すこと（「読み込み中」のまま固まらない）"
        );
    }

    /// 同じパス・同じサイズ・同じ更新日時でも、**見ているフォルダーが違えば別物**として出し直す
    /// こと。項目の `path` は FS によって接続情報を含まない（SFTP/FTP はリモート絶対パスその
    /// もの）ため、パスだけを鍵にすると別ホストの同名ファイルでプレビューが前の接続先のまま残る。
    #[test]
    fn the_same_path_in_another_folder_is_a_different_target() {
        let mut state = state_with_preview_open();

        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");
        let first = shown(&state).clone();

        // 現在フォルダーだけを差し替える（項目は同じ path/size/更新日時のまま）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");

        assert_ne!(
            shown(&state),
            &first,
            "別のフォルダー（別 FS）の同名ファイルは同一視しないこと"
        );
    }

    /// 複数選択のダイジェストは件数と合計サイズだけで決まること（描画がその 2 値しか使わない）。
    /// 件数が変われば出し直し、内訳だけが入れ替わって合計が同じなら出し直さない。
    #[test]
    fn the_multi_selection_digest_is_keyed_by_count_and_total_size() {
        let summary = |count, size| SelectionSummary {
            count,
            size,
            has_file: true,
        };
        let digest = |s| {
            PreviewController::desired_content(
                &state_with_preview_open(),
                0,
                s,
                Some(&mk_item("cursor.txt")),
            )
        };
        let two = digest(summary(2, 10));
        let three = digest(summary(3, 10));
        let two_larger = digest(summary(2, 11));

        assert!(matches!(
            two,
            PreviewShown::Multi {
                count: 2,
                total_size: 10
            }
        ));
        assert_eq!(
            two,
            digest(summary(2, 10)),
            "件数も合計サイズも同じなら同じダイジェスト＝出し直さない"
        );
        assert_ne!(two, three, "件数が変われば出し直すこと");
        assert_ne!(two, two_larger, "合計サイズが変われば出し直すこと");
    }

    // ─── ダイジェストはマーク基準（#2430）─────────────────────────────────

    fn sized(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// `MockListView` のマーク・カーソル・呼び出し記録・モデルを覗く Arc。
    struct MarkObserver {
        checked_indices: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
        selected_index: std::sync::Arc<std::sync::Mutex<Option<i32>>>,
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        model_items: std::sync::Arc<std::sync::Mutex<Vec<FileItem>>>,
    }

    /// 観測用の Arc を握った `MockListView` をペイン 0 に差し込み、`items` を列挙する。
    fn state_with_marks(items: Vec<FileItem>) -> (WindowState, MarkObserver) {
        let mut state = create_test_state();
        let mock = crate::tests::mocks::MockListView::new();
        let observer = MarkObserver {
            checked_indices: mock.checked_indices.clone(),
            selected_index: mock.selected_index.clone(),
            calls: mock.calls.clone(),
            model_items: mock.model_items.clone(),
        };
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        state.ui.layout_state.preview_visible = true;
        let first = items[0].name.clone();
        navigate(&mut state, items, &first);
        (state, observer)
    }

    fn mark(observer: &MarkObserver, marks: &[i32], cursor: i32) {
        *observer.checked_indices.lock().unwrap() = marks.to_vec();
        *observer.selected_index.lock().unwrap() = Some(cursor);
    }

    /// 2 件以上マークするとカーソルがどこにあってもダイジェストになり、件数とサイズは
    /// ステータスバーと同じ要約（`selection_summary`）の値であること。
    ///
    /// モックの `get_selected_item_indices` はチェック集合を返すので、ハイライトを集める旧実装も
    /// 件数だけなら通ってしまう。**要約を読んだこと**を呼び出し記録で固定する（実ビューの要約が
    /// ハイライトでなくマークを数えることは `selection_ops::tests` が守る）。
    #[test]
    fn marks_drive_the_digest_even_when_the_cursor_is_elsewhere() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
            sized("d.txt", 4000),
        ]);
        mark(&observer, &[0, 1, 2], 3);
        observer.calls.lock().unwrap().clear();

        selection_changed(&mut state);
        let read_summary = observer
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "selection_summary");

        assert_eq!(
            shown(&state),
            &PreviewShown::Multi {
                count: 3,
                total_size: 321
            },
            "カーソル行（d.txt）ではなくマーク 3 件のダイジェストを出すこと"
        );
        let status_bar = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .selection_summary();
        assert_eq!(
            (status_bar.count, status_bar.size),
            (3, 321),
            "ステータスバーと同じ値"
        );
        assert!(
            read_summary,
            "ダイジェストはステータスバーと同じ要約から作ること"
        );
    }

    /// マークが 1 件だけならダイジェストにせず、カーソル行を出すこと（マーク行に固定しない）。
    #[test]
    fn a_single_mark_still_previews_the_cursor_row() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
        ]);
        mark(&observer, &[0], 2);

        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "c.txt", "カーソル行を出すこと"),
            other => panic!("単一ファイルのプレビューになること: {other:?}"),
        }
    }

    /// `..` とファイル 1 件のマークはダイジェストにしないこと。`..` は操作の対象にもステータス
    /// バーの件数にも入らない（1 件）ので、ダイジェストの「2 件以上」もそれに揃える。
    #[test]
    fn a_mark_on_the_parent_dir_does_not_count_toward_the_digest() {
        let parent = FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let (mut state, observer) =
            state_with_marks(vec![parent, sized("a.txt", 1), sized("b.txt", 20)]);
        assert_eq!(
            observer
                .model_items
                .lock()
                .unwrap()
                .first()
                .map(|it| it.file_type),
            Some(FileType::ParentDir),
            "前提: 先頭が `..` の一覧になっていること"
        );
        mark(&observer, &[0, 1], 2);

        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "b.txt", "カーソル行を出すこと"),
            other => panic!("`..` を数えてダイジェストにしないこと: {other:?}"),
        }
    }

    /// マークを外して 0 件に戻すと、ダイジェストからカーソル行の単一プレビューへ戻ること。
    #[test]
    fn clearing_the_marks_goes_back_to_the_cursor_row() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
        ]);
        mark(&observer, &[0, 1], 2);
        selection_changed(&mut state);
        assert!(matches!(
            shown(&state),
            PreviewShown::Multi { count: 2, .. }
        ));

        mark(&observer, &[], 2);
        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "c.txt"),
            other => panic!("単一ファイルのプレビューへ戻ること: {other:?}"),
        }
    }

    /// 対象なし（空フォルダー）では現在フォルダーの情報を出し、フォルダーが変われば追随すること。
    /// 空フォルダー同士の移動はカーソルが両方 `None` で、選択経路の通知が最も飛びにくい形。
    #[test]
    fn an_empty_folder_shows_the_current_folder_and_follows_navigation() {
        let mut state = state_with_preview_open();

        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");
        selection_changed(&mut state);
        let first = shown(&state).clone();
        assert!(
            matches!(first, PreviewShown::CurrentFolder { item_count: 0, .. }),
            "空フォルダーでは現在フォルダーの情報を出すこと: {first:?}"
        );

        // 別の空フォルダーへ移動する（現在パスだけが変わる）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");

        assert_ne!(
            shown(&state),
            &first,
            "移動先のフォルダー情報へ変わること（現在パスが対象の同一性に入っている）"
        );
    }

    // ─── 詳細タブ（#1507）────────────────────────────────────────────────

    /// 開閉とタブの全遷移（2 状態 × 2 タブ × 2 コマンド）。規則は「コマンドのタブを映して開いて
    /// いるなら閉じる（タブは保つ）、それ以外はコマンドのタブで開く」の 1 本。
    #[test]
    fn side_pane_command_table() {
        use SidePaneCmd::{Details as CmdD, Preview as CmdP};
        use SidePaneTab::{Details as D, Preview as P};
        let table = [
            // (開いている, タブ, コマンド) -> (開く, タブ)
            ((false, P, CmdP), (true, P)),
            ((false, P, CmdD), (true, D)),
            ((false, D, CmdP), (true, P)),
            ((false, D, CmdD), (true, D)),
            ((true, P, CmdP), (false, P)),
            ((true, P, CmdD), (true, D)),
            ((true, D, CmdP), (true, P)),
            ((true, D, CmdD), (false, D)),
        ];
        for ((visible, tab, cmd), expected) in table {
            assert_eq!(
                side_pane_command(visible, tab, cmd),
                expected,
                "visible={visible} tab={tab:?} cmd={cmd:?}"
            );
        }
    }

    /// 詳細タブを映している間は、選択が動いてもプレビューのジョブを投入しない（世代も進めない）。
    #[test]
    fn details_tab_does_not_submit_preview_job() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("a.txt"), mk_item("b.txt")],
            "a.txt",
        );
        assert!(state.ui.layout_state.preview_request.is_some());

        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        let generation = state.ui.layout_state.preview_generation;
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "詳細へ切り替えたら進行中の要求は捨てる"
        );

        // 選択の移動・一覧の差し替え・再選択のどれでも投入しない。
        navigate(
            &mut state,
            vec![mk_item("b.txt"), mk_item("c.txt")],
            "b.txt",
        );
        selection_changed(&mut state);
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "詳細タブでプレビューのジョブを投入してはいけない"
        );
        assert_eq!(state.ui.layout_state.preview_generation, generation);
        assert!(state.ui.layout_state.preview_shown.is_none());
    }

    /// 詳細からプレビューへ戻したら、同じファイルでも出し直す（詳細の間は何も投入していないので、
    /// 同一性を残すと「同じ対象」として弾かれて空のまま固まる）。
    #[test]
    fn select_preview_tab_resubmits() {
        let mut state = state_with_preview_open();
        let null_window = HWND(std::ptr::null_mut());
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");

        PreviewController::select_tab(&mut state, null_window, SidePaneTab::Details);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
        assert!(state.ui.layout_state.preview_request.is_none());
        let generation = state.ui.layout_state.preview_generation;

        PreviewController::select_tab(&mut state, null_window, SidePaneTab::Preview);

        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);
        let request = state.ui.layout_state.preview_request.as_ref();
        assert!(
            request.is_some_and(|r| r.display_name == "a.txt"),
            "同じファイルでもプレビューへ戻したら投入し直すこと: {request:?}"
        );
        assert_ne!(state.ui.layout_state.preview_generation, generation);
    }

    /// `switch-side-pane-tab`（#2611）は開いているときだけタブを入れ替え、**開閉はしない**。
    /// 閉じているときに開いてしまう、または開いているときに閉じてしまう変更はここで落ちる。
    #[test]
    fn switch_tab_flips_only_while_open() {
        let mut state = state_with_preview_open();
        let null_window = HWND(std::ptr::null_mut());
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);

        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
        assert!(state.ui.layout_state.preview_visible, "切り替えで閉じない");

        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);
        assert!(state.ui.layout_state.preview_visible, "切り替えで閉じない");

        state.ui.layout_state.preview_visible = false;
        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(
            state.ui.layout_state.side_pane_tab,
            SidePaneTab::Preview,
            "閉じているときはタブも変えない"
        );
        assert!(
            !state.ui.layout_state.preview_visible,
            "閉じているときに開かない"
        );
    }

    /// 作成日時を持たない項目（S3・SFTP・書庫など）では、行ごと省く。
    #[test]
    fn info_rows_omit_missing_created() {
        crate::tests::i18n::init_i18n();
        let created_label = crate::fl!("info-row-created");
        let labels = |item: &FileItem| -> Vec<String> {
            PreviewController::build_info(
                InfoTarget::Item {
                    item,
                    location: "C:/work".to_string(),
                },
                None,
            )
            .rows
            .into_iter()
            .map(|(label, _)| label)
            .collect()
        };

        let mut item = mk_item("a.txt");
        item.created = None;
        assert!(
            !labels(&item).contains(&created_label),
            "created が None なのに作成日時の行が出ている"
        );

        item.created =
            Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(86_400));
        assert!(
            labels(&item).contains(&created_label),
            "created があるのに作成日時の行が出ていない"
        );
    }

    /// 場所の行は、列挙側が決めた所在（`relative_dir`）が無ければ現在のフォルダーの表示名になる。
    /// 単一・複数・未選択の三形態が、それぞれ想定した行を持つ。
    #[test]
    fn info_view_shapes_follow_the_target() {
        crate::tests::i18n::init_i18n();
        let item = mk_item("a.txt");
        let single = PreviewController::build_info(
            InfoTarget::Item {
                item: &item,
                location: "C:/work".to_string(),
            },
            None,
        );
        assert_eq!(single.title, "a.txt");
        assert!(
            single
                .rows
                .iter()
                .any(|(l, v)| *l == crate::fl!("info-row-location") && v == "C:/work")
        );

        let multi = PreviewController::build_info(
            InfoTarget::Multi(SelectionSummary {
                count: 3,
                size: 2048,
                has_file: true,
            }),
            None,
        );
        assert_eq!(multi.rows.len(), 2);
        assert_eq!(multi.rows[0].1, "3");

        let folder = PreviewController::build_info(
            InfoTarget::Folder {
                name: "work".to_string(),
                location: "C:/work".to_string(),
            },
            None,
        );
        assert_eq!(folder.title, "work");
        assert_eq!(folder.rows.len(), 1);
    }

    // ─── 詳細タブのメタデータ（#1507 M2）─────────────────────────────────

    /// 詳細タブを開いた状態（モック一覧＋実 `JobManager`）。投入は `info_pending` と `info_in_flight`、
    /// 世代（`info_generation`）で観測する。
    fn state_with_details_open() -> WindowState {
        let mut state = state_with_preview_open();
        crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs(
            &mut state,
        );
        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        state
    }

    fn mk_dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 詳細タブで実ファイルを選ぶとメタデータ読み取りを投入する。ディレクトリと仮想パスは投入しない。
    #[test]
    fn details_tab_submits_info_metadata_for_local_file() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        assert!(
            state.ui.layout_state.info_pending.is_some(),
            "実ファイルのカーソル行ではメタデータ読み取りを投入すること"
        );
        assert!(state.ui.layout_state.info_in_flight.is_some());

        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_dir("dir")], "dir");
        assert!(
            state.ui.layout_state.info_pending.is_none(),
            "ディレクトリは投入しない"
        );

        let mut state = state_with_details_open();
        let mut remote = mk_item("a.jpg");
        remote.path = std::path::PathBuf::from("https://example.com/a.jpg");
        navigate(&mut state, vec![remote], "a.jpg");
        assert!(
            state.ui.layout_state.info_pending.is_none(),
            "仮想パスは投入しない"
        );
    }

    /// 同じ項目で `show_info` を繰り返しても、世代は進まず再投入もしない（読み込み中・読み終えた後の
    /// どちらでも）。
    #[test]
    fn same_item_does_not_resubmit_info_metadata() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        let generation = state.ui.layout_state.info_generation;
        let job = state.ui.layout_state.info_in_flight;

        PreviewController::show_info(&mut state, 0);
        assert_eq!(state.ui.layout_state.info_generation, generation);
        assert_eq!(state.ui.layout_state.info_in_flight, job);

        // 読み終えた後に描き直しても同じ。
        let payload = crate::application::job_manager::InfoMetadataPayload {
            job_id: job.expect("job"),
            target: generation,
            metadata: None,
        };
        PreviewController::handle_info_metadata_ready(&mut state, payload);
        assert!(state.ui.layout_state.info_metadata.is_some());
        PreviewController::show_info(&mut state, 0);
        assert_eq!(state.ui.layout_state.info_generation, generation);
        assert!(state.ui.layout_state.info_pending.is_none());
        assert!(state.ui.layout_state.info_in_flight.is_none());
    }

    /// 世代が一致しない結果（項目が移った後に届いたもの）は採用しない。
    #[test]
    fn stale_info_metadata_is_discarded() {
        let mut state = state_with_details_open();
        navigate(
            &mut state,
            vec![mk_item("a.jpg"), mk_item("b.jpg")],
            "a.jpg",
        );
        let stale = state.ui.layout_state.info_generation;
        let job = state.ui.layout_state.info_in_flight.expect("job");
        navigate(
            &mut state,
            vec![mk_item("a.jpg"), mk_item("b.jpg")],
            "b.jpg",
        );
        assert_ne!(state.ui.layout_state.info_generation, stale);

        PreviewController::handle_info_metadata_ready(
            &mut state,
            crate::application::job_manager::InfoMetadataPayload {
                job_id: job,
                target: stale,
                metadata: Some(crate::domain::item_metadata::ItemMetadata {
                    title: Some("old".to_string()),
                    ..Default::default()
                }),
            },
        );

        assert!(
            state.ui.layout_state.info_metadata.is_none(),
            "古い世代の結果を採用してはいけない"
        );
        assert!(state.ui.layout_state.info_pending.is_some());
    }

    /// プレビュータブへ切り替えると、読み取りを取り消して世代を進め、読んだ値も捨てる。
    #[test]
    fn leaving_details_cancels_info_metadata() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        let generation = state.ui.layout_state.info_generation;

        PreviewController::apply_tab(&mut state, SidePaneTab::Preview);

        assert!(state.ui.layout_state.info_in_flight.is_none());
        assert!(state.ui.layout_state.info_pending.is_none());
        assert_ne!(state.ui.layout_state.info_generation, generation);
    }

    /// 行は値のあるフィールドだけ。タイトルだけなら 1 行、撮影日時と画像サイズなら 2 行。
    #[test]
    fn info_rows_skip_missing_fields() {
        use crate::domain::item_metadata::ItemMetadata;
        use crate::infrastructure::i18n;
        crate::tests::i18n::init_i18n();
        let item = mk_item("a.jpg");
        let build = |m: Option<&ItemMetadata>| {
            PreviewController::build_info(
                InfoTarget::Item {
                    item: &item,
                    location: "C:/".to_string(),
                },
                m,
            )
            .rows
        };
        let base = build(None).len();
        let labels = |m: &ItemMetadata| -> Vec<String> {
            build(Some(m))
                .into_iter()
                .skip(base)
                .map(|(l, _)| l)
                .collect()
        };

        let title_only = ItemMetadata {
            title: Some("T".to_string()),
            ..Default::default()
        };
        assert_eq!(labels(&title_only), vec![i18n::tr("label-col-title")]);

        let photo = ItemMetadata {
            date_taken: Some(std::time::SystemTime::UNIX_EPOCH),
            width: Some(640),
            height: Some(480),
            ..Default::default()
        };
        let photo_labels = vec![
            i18n::tr("label-col-date-taken"),
            i18n::tr("label-col-dimensions"),
        ];
        assert_eq!(labels(&photo), photo_labels);
        assert!(labels(&ItemMetadata::default()).is_empty());
    }

    // ─── 詳細タブのタグ（#1507 M3）───────────────────────────────────────

    use crate::application::tag_manager::TagManager;
    use crate::domain::tag::{TagColor, TagStore};
    use crate::presentation::itemviews::tag_badges::TagState;
    use crate::presentation::windows::window_state::TagController;

    /// 詳細タブを開き、タグ機能を配線した状態。`items` の先頭がカーソル行。
    fn state_with_tags(items: Vec<FileItem>) -> (WindowState, MarkObserver, Arc<TagManager>) {
        use crate::domain::config::AppConfig;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let (mut state, observer) = state_with_marks(items);
        let store = Arc::new(TagManager::new());
        state.ui.tags = TagState::new(store.clone());
        state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        PreviewController::show_info(&mut state, 0);
        (state, observer, store)
    }

    use std::sync::Arc;

    fn key_of(state: &WindowState, name: &str) -> String {
        let current = state.ui.pane_manager.panes[0].get_current_path();
        crate::application::navigator::item_identity_key(current, &sized(name, 0))
            .expect("導出できる")
    }

    /// ホストへ渡した詳細のタグ（名前, 「×」を出すか）。セクションが無ければ失敗。
    fn shown_tags(state: &WindowState) -> Vec<(String, bool)> {
        state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .and_then(|view| view.tags.as_ref())
            .expect("タグのセクションが出ているはず")
            .tags
            .iter()
            .map(|t| (t.name.clone(), t.removable))
            .collect()
    }

    /// 2 件マークして片方にしか無いタグがチップに出たら落ちる（共通タグだけを出す）。
    #[test]
    fn multi_selection_shows_common_tags_only() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        let blue = store.create("blue", TagColor::Blue).id;
        store.assign(&key_of(&state, "a.txt"), &red);
        store.assign(&key_of(&state, "a.txt"), &blue);
        store.assign(&key_of(&state, "b.txt"), &red);

        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);

        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "全対象に付いている red だけ。a にしか無い blue は出さない"
        );
    }

    /// ルールだけが配るタグの「×」は出さない（押しても見た目が変わらず手動付与だけが消える,
    /// #1455）。手動付与のタグには出す。
    #[test]
    fn rule_only_tag_has_no_remove_button() {
        use crate::application::tag_rule::TagRule;
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        let manual = store.create("manual", TagColor::Red).id;
        let by_rule = store.create("by-rule", TagColor::Blue).id;
        store.assign(&key_of(&state, "a.txt"), &manual);
        store.set_rules(vec![TagRule::new(by_rule, "*.txt", "", true)]);

        // ストアを直接書き換えたので、選択が同じでも組み直させる（本番の付け外しは
        // `refresh_tag_views` が同じことをする）。
        PreviewController::refresh_info(&mut state);

        let tags = shown_tags(&state);
        assert!(
            tags.contains(&("manual".to_string(), true)),
            "手動付与には × を出す: {tags:?}"
        );
        assert!(
            tags.contains(&("by-rule".to_string(), false)),
            "ルール由来のみのタグに × を出してはいけない: {tags:?}"
        );
    }

    /// 詳細タブを映している間に付け外しすると、ホストへ渡した内容のタグが更新される
    /// （`persist_and_refresh` の出口で詳細を描き直す）。
    #[test]
    fn tag_change_refreshes_info_pane() {
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        store.create("red", TagColor::Red);
        assert!(shown_tags(&state).is_empty(), "最初は付いていない");

        TagController::handle_toggle_tag(&mut state, 0);
        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "付与が詳細へ届く"
        );

        let red = TagController::tags(&state).remove(0).id;
        TagController::handle_unassign_tag(&mut state, &red);
        assert!(shown_tags(&state).is_empty(), "解除も詳細へ届く");
    }

    /// 複数対象で「×」を押すと、全対象から手動付与が外れる。
    #[test]
    fn remove_tag_unassigns_from_all_targets() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        for name in ["a.txt", "b.txt", "c.txt"] {
            store.assign(&key_of(&state, name), &red);
        }
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);

        TagController::handle_unassign_tag(&mut state, &red);

        for name in ["a.txt", "b.txt"] {
            assert!(
                store.assigned_ids(&key_of(&state, name)).is_empty(),
                "{name} から外れていない"
            );
        }
        assert_eq!(
            store.assigned_ids(&key_of(&state, "c.txt")),
            vec![red],
            "マークしていない行には触れない"
        );
    }

    /// マーク 2 件以上のまま送りで別の行へ着地したら、詳細は着地行を出すので、マークの共通タグは
    /// 出さず、「×」もマークの行から外さない（PR#2610 レビュー P2）。
    #[test]
    fn advance_landing_does_not_show_or_touch_the_marks_tags() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        for name in ["a.txt", "b.txt"] {
            store.assign(&key_of(&state, name), &red);
        }
        mark(&observer, &[0, 1], 2);
        PreviewController::follow_cursor(&mut state, 0);
        let view = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .expect("詳細を出す");
        assert_eq!(view.title, "c.txt");
        assert!(
            view.tags.is_none(),
            "着地行を出しているあいだマークのタグを出してはいけない"
        );
        assert!(TagController::details_targets(&state, 0).is_empty());

        TagController::handle_unassign_tag(&mut state, &red);
        for name in ["a.txt", "b.txt"] {
            assert_eq!(
                store.assigned_ids(&key_of(&state, name)),
                vec![red.clone()],
                "{name} のタグを外してはいけない"
            );
        }

        // 着地行から離れてダイジェストへ戻れば共通タグを出す。
        mark(&observer, &[0, 1], 0);
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(shown_tags(&state), vec![("red".to_string(), true)]);
    }

    /// マーク 1 件＋カーソルが別の行のときは、詳細が出す行と「＋」の対象（マークの行）が食い違うので
    /// タグのセクションごと出さない。
    #[test]
    fn single_mark_away_from_the_cursor_hides_the_tag_section() {
        let (mut state, observer, _store) =
            state_with_tags(vec![sized("a.txt", 1), sized("b.txt", 1)]);
        mark(&observer, &[1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .is_some_and(|v| v.tags.is_none())
        );
    }

    /// `OpenTag` 相当（`TagController::open_tag`）で `tag://{id}` へ移動する。ロック中のタブは
    /// 新規タブへ迂回するので、そのタブの現在地で観測する。
    #[test]
    fn open_tag_navigates_to_tag_query() {
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        let red = store.create("red", TagColor::Red).id;
        // `tag://` を解決する提供元は、起動時に配線される付与表を要る。
        state.services.cloud_fs.set_tag_manager(store.clone());
        state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

        TagController::open_tag(&mut state, HWND(std::ptr::null_mut()), &red);

        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::TagQuery {
                id: red.as_str().to_string()
            },
            "アクティブペインの現在地が tag://{{id}} になる"
        );
    }

    // ─── 詳細タブの場所・重複排除・送りの着地（#1507 レビュー修正）────────────

    /// 検索結果の「場所」は URL（`search://…`）でなく起点の表示になり、`sub` 配下はその下へつながる。
    /// 起点が URL 形なら `/` で、そうでなければ `\` でつなぐ。`search://` が出たら落ちる。
    #[test]
    fn search_result_location_joins_base_and_relative_dir() {
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        let base = VirtualPath::from_physical(std::path::PathBuf::from("C:\\work"));
        let search = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::default()),
        };
        let base_text =
            PreviewController::current_location_text(PreviewController::location_base(&search));
        assert!(!base_text.contains("search://"), "起点の表示: {base_text}");
        assert_eq!(
            base_text,
            PreviewController::current_location_text(&base),
            "検索結果の基点は起点そのもの"
        );

        // 起点直下（相対所在なし）→ 起点の表示。
        assert_eq!(
            PreviewController::joined_location(&base_text, None),
            base_text
        );
        // `sub` 配下 → 起点の下。
        let sub = RelativeLocation::new(vec![std::sync::Arc::from("sub")], '\\');
        assert_eq!(
            PreviewController::joined_location(&base_text, sub.as_ref()),
            format!("{base_text}\\sub")
        );
        // 末尾に区切りがあれば重ねない。
        assert_eq!(
            PreviewController::join_location_text("C:\\work\\", "sub"),
            "C:\\work\\sub"
        );
        // URL 形の起点は `/` でつなぐ。
        assert_eq!(
            PreviewController::join_location_text("sftp://host/dir", "sub"),
            "sftp://host/dir/sub"
        );
        // 絶対所在（起点を持たない一覧）は基点とつながない。
        let absolute = RelativeLocation::absolute("D:\\", vec![std::sync::Arc::from("x")], '\\');
        assert_eq!(
            PreviewController::joined_location("tag://t1", absolute.as_ref()),
            "D:\\x"
        );
        // 検索でない現在パスはそのもの。
        assert_eq!(
            PreviewController::current_location_text(PreviewController::location_base(&base)),
            PreviewController::current_location_text(&base)
        );
    }

    /// 検索結果の一覧で組んだ詳細の「場所」行に `search://` が出ない（実際の組み立てまで通す）。
    #[test]
    fn search_result_details_show_the_base_not_the_search_url() {
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        crate::tests::i18n::init_i18n();
        let (mut state, observer, _store) = state_with_tags(vec![sized("a.txt", 1)]);
        let base = VirtualPath::from_physical(std::path::PathBuf::from("C:\\work"));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(base.clone()),
                query: Box::new(SearchQuery::default()),
            });
        observer.model_items.lock().unwrap()[0].relative_dir =
            RelativeLocation::new(vec![std::sync::Arc::from("sub")], '\\');

        PreviewController::refresh_info(&mut state);

        let rows = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .expect("詳細")
            .rows
            .clone();
        let location = rows
            .iter()
            .find(|(label, _)| *label == crate::fl!("info-row-location"))
            .map(|(_, v)| v.clone())
            .expect("場所の行");
        assert!(!location.contains("search://"), "{location}");
        assert_eq!(
            location,
            format!("{}\\sub", PreviewController::current_location_text(&base))
        );
    }

    /// 同じ対象のまま `show_info` を呼んでも組み直さない。マーク 2 件のままカーソルだけ動かしても
    /// 同じ（全マーク行の走査とタグ照合を回さない）。`info_view` を空にしてから呼んで、作り直されない
    /// ことで観測する。強制する経路（`refresh_info`）は組み直す。
    #[test]
    fn info_pane_skips_rebuild_when_nothing_changed() {
        let (mut state, observer, _store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(state.ui.layout_state.info_view.is_some());
        let shown = state.ui.layout_state.info_shown.clone();
        assert!(shown.is_some());

        // 同じマーク集合でカーソルだけ動かす。
        state.ui.layout_state.info_view = None;
        observer.calls.lock().unwrap().clear();
        mark(&observer, &[0, 1], 2);
        PreviewController::show_info(&mut state, 0);
        assert!(
            state.ui.layout_state.info_view.is_none(),
            "マーク集合が同じなら組み直さない"
        );
        assert_eq!(state.ui.layout_state.info_shown, shown);

        // マーク集合が変われば組み直す。
        mark(&observer, &[0, 1, 2], 2);
        PreviewController::show_info(&mut state, 0);
        assert!(state.ui.layout_state.info_view.is_some());

        // 強制する経路は同一性を落として組み直す。
        state.ui.layout_state.info_view = None;
        PreviewController::refresh_info(&mut state);
        assert!(state.ui.layout_state.info_view.is_some());
    }

    /// 重複排除があっても、タグの付け外し（マーク 2 件のまま集合も同じ）は詳細へ届く。
    #[test]
    fn tag_change_still_refreshes_info_pane() {
        let (mut state, observer, store) =
            state_with_tags(vec![sized("a.txt", 1), sized("b.txt", 1)]);
        store.create("red", TagColor::Red);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(shown_tags(&state).is_empty());

        TagController::handle_toggle_tag(&mut state, 0);
        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "マーク集合が同じでも付与は詳細へ届く"
        );
    }

    /// 詳細タブもプレビュー送りの着地（#2430）に従う: 2 件以上マーク中でも、着地した行の上に
    /// カーソルが居るあいだはその行を出し、離れたらダイジェストへ戻る。
    #[test]
    fn details_tab_follows_advance_landing() {
        crate::tests::i18n::init_i18n();
        let (mut state, observer, _store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        let multi = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .map(|v| v.title.clone());
        assert_eq!(
            multi,
            Some(crate::fl!("info-title-multi", count = "2".to_string())),
            "最初はダイジェスト"
        );

        // 送りでカーソルが c.txt へ着地する（マークは残る）。
        mark(&observer, &[0, 1], 2);
        PreviewController::follow_cursor(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.as_str()),
            Some("c.txt"),
            "着地した行を出す"
        );

        // 後から届く通常の選択通知でもダイジェストへ戻らない。
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.as_str()),
            Some("c.txt")
        );

        // カーソルが離れたらダイジェストへ戻る。
        mark(&observer, &[0, 1], 0);
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.clone()),
            multi
        );
    }
}
